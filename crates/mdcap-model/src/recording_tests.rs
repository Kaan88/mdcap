use super::*;

const SESSION: SessionToken = SessionToken(42);
const ATTEMPT: AttemptId = AttemptId(7);
const INITIAL: Selection = Selection {
    attempt: ATTEMPT,
    generation: 1,
};
const ID: CaptureId = CaptureId::new(5, 6);
const FLUSHED: DurableProgress = DurableProgress {
    end_100ns: 2_500_000,
    bytes: 2000,
    fragments: 1,
};

#[test]
fn recoverable_device_warning_keeps_history_when_the_meter_returns() {
    let mut f = Fixture::new();
    f.running();
    f.recorder.options.as_mut().unwrap().sound = Sound::System;
    let warning = "The system sound device changed. Some audio may be missing.";
    f.worker(WorkerEvent::SoundWarning(warning.into())).unwrap();
    assert_eq!(f.status().sound_level, None);
    f.worker(WorkerEvent::SoundLevel(Some(74))).unwrap();
    assert_eq!(f.status().sound_level, Some(74));
    f.worker(WorkerEvent::SoundLevel(None)).unwrap();
    assert_eq!(f.status().sound_level, None);
    assert_eq!(f.status().sound_warning.as_deref(), Some(warning));
}

fn reason() -> Reason {
    Reason::Diagnostic {
        operation: "write".into(),
        detail: "disk full".into(),
        code: Some(-1),
    }
}

fn request(sequence: u64, command: Command) -> Request {
    Request {
        session: Some(SESSION),
        id: RequestId {
            client: 4,
            session_nonce: 51,
            sequence,
        },
        command,
    }
}

fn accept(selection: Selection) -> Command {
    Command::Accept {
        selection,
        options: Options::default(),
    }
}

fn desire(desired: DesiredState) -> Command {
    Command::SetDesired {
        selection: INITIAL,
        desired,
    }
}

struct Fixture {
    recorder: Recorder,
    sequence: u64,
}

impl Fixture {
    fn new() -> Self {
        Self {
            recorder: Recorder::new(SESSION),
            sequence: 0,
        }
    }

    fn status(&self) -> &Status {
        self.recorder.status()
    }

    fn send(&mut self, command: Command) -> Result<Option<Effect>, ControlError> {
        self.sequence += 1;
        let (reply, effect) = self.recorder.request(request(self.sequence, command));
        assert_eq!(&reply.status, self.status());
        assert_eq!(reply.request.sequence, self.sequence);
        reply.result.map(|()| effect)
    }

    fn worker(&mut self, event: WorkerEvent) -> Result<Option<Effect>, ControlError> {
        self.recorder.worker(INITIAL, event)
    }

    fn arm(&mut self) {
        assert_eq!(
            self.send(Command::Arm {
                attempt: ATTEMPT,
                monitor: 9
            }),
            Ok(Some(Effect::PrepareTarget(Target::Display(9))))
        );
    }

    fn accept(&mut self) {
        assert_eq!(
            self.send(accept(INITIAL)),
            Ok(Some(Effect::Reserve {
                target: Target::Display(9),
                options: Options::default()
            }))
        );
    }

    fn running(&mut self) {
        self.arm();
        assert_eq!(self.worker(WorkerEvent::TargetReady), Ok(None));
        self.accept();
        assert_eq!(
            self.worker(WorkerEvent::Reserved(ID)),
            Ok(Some(Effect::PrepareMedia(Options::default())))
        );
        assert_eq!(
            self.worker(WorkerEvent::StartReady),
            Ok(Some(Effect::StartAdmission))
        );
    }
}

#[test]
fn startup_waits_for_both_target_and_durable_reservation() {
    for target_first in [true, false] {
        let mut take = Fixture::new();
        assert_eq!(take.status().phase, Phase::Idle);
        take.arm();
        assert_eq!(take.status().phase, Phase::Arming);
        assert_eq!(take.status().capture_id, None);
        let target = WorkerEvent::TargetReady;
        let disk = WorkerEvent::Reserved(ID);
        let (first, second) = if target_first {
            (target, disk)
        } else {
            (disk, target)
        };
        take.accept();
        assert_eq!(take.status().phase, Phase::Starting);
        assert_eq!(
            take.worker(WorkerEvent::StartReady),
            Err(ControlError::IllegalTransition)
        );
        assert_eq!(take.worker(first), Ok(None));
        assert_eq!(
            take.worker(WorkerEvent::StartReady),
            Err(ControlError::IllegalTransition)
        );
        assert_eq!(
            take.worker(second),
            Ok(Some(Effect::PrepareMedia(Options::default())))
        );
        assert_eq!(take.worker(WorkerEvent::TargetReady), Ok(None));
        assert_eq!(
            take.worker(WorkerEvent::StartReady),
            Ok(Some(Effect::StartAdmission))
        );
        assert_eq!(take.status().phase, Phase::Running);
        assert_eq!(take.status().capture_id, Some(ID));
        assert_eq!(
            take.worker(WorkerEvent::StartReady),
            Err(ControlError::IllegalTransition)
        );
    }
}

#[test]
fn codec_and_hdr_warnings_survive_the_hdr_mode_stop() {
    let mut take = Fixture::new();
    take.running();
    for warning in [
        "HDR metadata unavailable · SDR",
        "AV1 unavailable · H.264",
        "AV1 unavailable · H.264",
    ] {
        take.worker(WorkerEvent::VideoWarning(warning.into()))
            .unwrap();
    }
    assert_eq!(
        take.worker(WorkerEvent::HdrModeChanged),
        Ok(Some(Effect::Stop))
    );
    assert_eq!(take.status().phase, Phase::Stopping);
    assert_eq!(take.status().reason, Some(Reason::HdrModeChanged));
    assert_eq!(
        take.status().video_warning.as_deref(),
        Some("HDR metadata unavailable · SDR | AV1 unavailable · H.264")
    );
}

#[test]
fn retarget_rejects_stale_commands_and_worker_replies() {
    let mut take = Fixture::new();
    take.arm();
    assert_eq!(take.worker(WorkerEvent::TargetReady), Ok(None));
    assert_eq!(take.status().phase, Phase::Armed);
    let selection = Selection {
        generation: 2,
        ..INITIAL
    };
    let target = Target::Region {
        display: 12,
        rect: Rect::new(5, 3, 101, 201),
    };
    let retarget = Command::Retarget { selection, target };
    assert_eq!(
        take.send(retarget.clone()),
        Ok(Some(Effect::PrepareTarget(target)))
    );
    assert_eq!(take.status().phase, Phase::Arming);
    assert_eq!(take.status().selection, Some(selection));
    let before = take.status().clone();
    assert_eq!(take.send(retarget), Ok(None));
    assert_eq!(
        take.worker(WorkerEvent::TargetReady),
        Err(ControlError::StaleSelection)
    );
    assert_eq!(
        take.worker(WorkerEvent::Failed(reason())),
        Err(ControlError::StaleSelection)
    );
    assert_eq!(
        take.send(accept(INITIAL)),
        Err(ControlError::StaleSelection)
    );
    assert_eq!(
        take.send(Command::Retarget {
            selection: INITIAL,
            target
        }),
        Err(ControlError::StaleSelection)
    );
    assert_eq!(
        take.send(Command::Retarget {
            selection,
            target: Target::Display(12)
        }),
        Err(ControlError::IllegalTransition)
    );
    assert_eq!(take.status(), &before);
    assert_eq!(
        take.recorder.worker(selection, WorkerEvent::TargetReady),
        Ok(None)
    );
    assert_eq!(
        take.send(accept(selection)),
        Ok(Some(Effect::Reserve {
            target,
            options: Options::default()
        }))
    );
    assert_eq!(
        take.send(Command::Retarget {
            selection: Selection {
                generation: 3,
                ..INITIAL
            },
            target
        }),
        Err(ControlError::IllegalTransition)
    );
}

#[test]
fn stop_while_armed_checks_generation_at_the_recorder() {
    let mut take = Fixture::new();
    take.arm();
    take.worker(WorkerEvent::TargetReady).unwrap();
    let current = Selection {
        generation: 2,
        ..INITIAL
    };
    take.send(Command::Retarget {
        selection: current,
        target: Target::Display(10),
    })
    .unwrap();
    assert_eq!(
        take.send(Command::StopSelection { selection: INITIAL }),
        Err(ControlError::StaleSelection)
    );
    assert_eq!(
        take.send(Command::StopSelection { selection: current }),
        Ok(Some(Effect::CancelTarget))
    );
    assert_eq!(take.status().phase, Phase::Cancelled);
}

#[test]
fn a_selection_stop_crossing_accept_stops_without_discarding() {
    let mut take = Fixture::new();
    take.arm();
    take.accept();
    assert_eq!(
        take.send(Command::StopSelection { selection: INITIAL }),
        Ok(Some(Effect::Stop))
    );
    assert_eq!(take.status().phase, Phase::Stopping);
}

#[test]
fn cancel_and_picker_exit_release_an_unaccepted_target() {
    let cancel = Command::Cancel { attempt: ATTEMPT };
    for use_cancel in [true, false] {
        for ready in [true, false] {
            let mut take = Fixture::new();
            take.arm();
            if ready {
                take.worker(WorkerEvent::TargetReady).unwrap();
            }
            assert_eq!(take.recorder.client_lost(Client::Tray), None);
            assert_eq!(
                take.recorder.client_lost(Client::Picker(AttemptId(8))),
                None
            );
            if use_cancel {
                assert_eq!(take.send(cancel.clone()), Ok(Some(Effect::CancelTarget)));
            } else {
                assert_eq!(
                    take.recorder.client_lost(Client::Picker(ATTEMPT)),
                    Some(Effect::CancelTarget)
                );
            }
            assert_eq!(take.status().phase, Phase::Cancelled);
            assert_eq!(take.status().capture_id, None);
            assert_eq!(take.send(cancel.clone()), Ok(None));
            assert_eq!(
                take.send(accept(INITIAL)),
                Err(ControlError::IllegalTransition)
            );
            assert_eq!(
                take.worker(WorkerEvent::Reserved(ID)),
                Err(ControlError::IllegalTransition)
            );
        }
    }
}

#[test]
fn duplicate_start_and_stop_dispatch_once_across_reconnects() {
    let mut take = Fixture::new();
    take.arm();
    let arm_sequence = take.status().sequence;
    assert_eq!(
        take.send(Command::Arm {
            attempt: ATTEMPT,
            monitor: 9
        }),
        Ok(None)
    );
    assert_eq!(take.status().sequence, arm_sequence);
    take.accept();
    let original_accept = request(take.sequence, accept(INITIAL));
    let (reply, effect) = take.recorder.request(original_accept.clone());
    assert_eq!((reply.result, effect), (Ok(()), None));
    let (reply, effect) = take.recorder.request(Request {
        command: desire(DesiredState::Stopped),
        ..original_accept
    });
    assert_eq!(
        (reply.result, effect),
        (Err(ControlError::ConflictingRequest), None)
    );
    assert_eq!(take.send(accept(INITIAL)), Ok(None));
    let altered = Options {
        cursor: false,
        ..Options::default()
    };
    assert_eq!(
        take.send(Command::Accept {
            selection: INITIAL,
            options: altered
        }),
        Err(ControlError::IllegalTransition)
    );

    assert_eq!(
        take.send(desire(DesiredState::Stopped)),
        Ok(Some(Effect::Stop))
    );
    let stopped = take.status().clone();
    let (reply, effect) = take
        .recorder
        .request(request(take.sequence, desire(DesiredState::Stopped)));
    assert_eq!((reply.result, effect), (Ok(()), None));
    assert_eq!(take.send(desire(DesiredState::Stopped)), Ok(None));
    assert_eq!(take.status(), &stopped);
}

#[test]
fn admission_distinguishes_first_start_from_resume() {
    for resume_early in [true, false] {
        let mut take = Fixture::new();
        take.arm();
        take.accept();
        assert_eq!(take.send(desire(DesiredState::Paused)), Ok(None));
        assert_eq!(take.status().phase, Phase::Starting);
        assert_eq!(take.status().desired, Some(DesiredState::Paused));
        assert_eq!(take.worker(WorkerEvent::TargetReady), Ok(None));
        assert_eq!(
            take.worker(WorkerEvent::Reserved(ID)),
            Ok(Some(Effect::PrepareMedia(Options::default())))
        );
        if resume_early {
            assert_eq!(take.send(desire(DesiredState::Running)), Ok(None));
            assert_eq!(
                take.worker(WorkerEvent::StartReady),
                Ok(Some(Effect::StartAdmission))
            );
        } else {
            assert_eq!(take.worker(WorkerEvent::StartReady), Ok(None));
            assert_eq!(take.status().phase, Phase::Paused);
            assert_eq!(take.send(desire(DesiredState::Paused)), Ok(None));
            assert_eq!(
                take.send(desire(DesiredState::Running)),
                Ok(Some(Effect::StartAdmission))
            );
        }
        assert_eq!(take.status().phase, Phase::Running);
        assert_eq!(take.send(desire(DesiredState::Running)), Ok(None));
        assert_eq!(
            take.send(desire(DesiredState::Paused)),
            Ok(Some(Effect::CloseAdmission))
        );
        assert_eq!(
            take.send(desire(DesiredState::Running)),
            Ok(Some(Effect::ResumeAdmission))
        );
    }
}

#[test]
fn stop_drains_then_publishes_from_running_or_paused() {
    for pause_first in [true, false] {
        let mut take = Fixture::new();
        take.running();
        if pause_first {
            assert_eq!(
                take.send(desire(DesiredState::Paused)),
                Ok(Some(Effect::CloseAdmission))
            );
        }
        assert_eq!(
            take.send(desire(DesiredState::Stopped)),
            Ok(Some(Effect::Stop))
        );
        assert_eq!(take.status().phase, Phase::Stopping);
        assert_eq!(
            take.send(desire(DesiredState::Running)),
            Err(ControlError::IllegalTransition)
        );
        assert_eq!(
            take.worker(WorkerEvent::Published),
            Err(ControlError::IllegalTransition)
        );
        assert_eq!(take.worker(WorkerEvent::Flushed(FLUSHED)), Ok(None));
        assert_eq!(
            take.worker(WorkerEvent::Drained),
            Ok(Some(Effect::Finalize))
        );
        assert_eq!(take.status().phase, Phase::Finalizing);
        assert_eq!(take.send(desire(DesiredState::Stopped)), Ok(None));
        assert_eq!(
            take.worker(WorkerEvent::Drained),
            Err(ControlError::IllegalTransition)
        );
        assert_eq!(take.worker(WorkerEvent::Published), Ok(None));
        assert_eq!(take.status().phase, Phase::Finished);
        assert_eq!(take.status().durable, FLUSHED);
        assert_eq!(take.send(desire(DesiredState::Stopped)), Ok(None));
        assert_eq!(
            take.worker(WorkerEvent::Published),
            Err(ControlError::IllegalTransition)
        );
    }
}

#[test]
fn stale_retries_and_status_cannot_undo_resume_after_reconnect() {
    let mut take = Fixture::new();
    take.running();
    take.send(desire(DesiredState::Paused)).unwrap();
    let paused = take.status().clone();
    let retry = request(take.sequence, desire(DesiredState::Paused));
    take.send(desire(DesiredState::Running)).unwrap();
    take.worker(WorkerEvent::Progress {
        elapsed_100ns: 3_000_000,
        dropped_frames: 2,
    })
    .unwrap();
    take.worker(WorkerEvent::Flushed(FLUSHED)).unwrap();
    assert_eq!(take.recorder.client_lost(Client::Tray), None);
    let query = Request {
        session: None,
        id: RequestId {
            client: 99,
            session_nonce: 81,
            sequence: u64::MAX,
        },
        command: Command::Snapshot,
    };
    let query_id = query.id;
    let (reply, effect) = take.recorder.request(query);
    assert_eq!(
        (reply.request, reply.result, effect),
        (query_id, Ok(()), None)
    );
    let current = reply.status;
    assert_eq!(current.phase, Phase::Running);
    assert_eq!(current.selection, Some(INITIAL));
    assert_eq!(current.dropped_frames, 2);
    assert_eq!(current.elapsed_100ns, 3_000_000);
    assert_eq!(current.durable, FLUSHED);
    assert!(current.is_newer_than(&paused));
    assert!(!paused.is_newer_than(&current));
    assert!(!current.is_newer_than(&current));
    assert!(
        !Status {
            session: SessionToken(43),
            sequence: u64::MAX,
            ..current.clone()
        }
        .is_newer_than(&current)
    );
    let (reply, effect) = take.recorder.request(retry);
    assert_eq!(
        (reply.result, effect),
        (Err(ControlError::StaleRequest), None)
    );
    assert_eq!(reply.status, current);

    let stop = Request {
        session: Some(SESSION),
        id: RequestId {
            client: 99,
            session_nonce: 81,
            sequence: 1,
        },
        command: desire(DesiredState::Stopped),
    };
    for session in [None, Some(SessionToken(43))] {
        let (reply, effect) = take.recorder.request(Request {
            session,
            ..stop.clone()
        });
        assert_eq!(
            (reply.result, effect),
            (Err(ControlError::WrongSession), None)
        );
    }
    let (reply, effect) = take.recorder.request(stop);
    assert_eq!((reply.result, effect), (Ok(()), Some(Effect::Stop)));
}

#[test]
fn finalization_can_discard_a_take_found_empty_on_disk() {
    let mut take = Fixture::new();
    take.running();
    assert_eq!(
        take.send(desire(DesiredState::Stopped)),
        Ok(Some(Effect::Stop))
    );
    assert_eq!(
        take.worker(WorkerEvent::Drained),
        Ok(Some(Effect::Finalize))
    );
    assert_eq!(take.status().phase, Phase::Finalizing);
    assert_eq!(
        take.send(Command::RequestDiscard { selection: INITIAL }),
        Ok(None)
    );
    let confirmation = take.status().discard_confirmation.unwrap();
    assert_eq!(take.worker(WorkerEvent::Discarded), Ok(None));
    assert_eq!(
        take.send(Command::AnswerDiscard {
            selection: INITIAL,
            confirmation,
            confirm: true
        }),
        Err(ControlError::ConfirmationMismatch)
    );
    assert_eq!(take.status().phase, Phase::Discarded);
}

#[test]
fn discard_confirmation_blocks_pause_and_resume_but_not_stop() {
    for initially_paused in [false, true] {
        let mut take = Fixture::new();
        take.running();
        if initially_paused {
            take.send(desire(DesiredState::Paused)).unwrap();
        }
        take.send(Command::RequestDiscard { selection: INITIAL })
            .unwrap();
        let direction = if initially_paused {
            DesiredState::Running
        } else {
            DesiredState::Paused
        };
        assert_eq!(
            take.send(desire(direction)),
            Err(ControlError::IllegalTransition)
        );
        assert_eq!(
            take.send(desire(DesiredState::Stopped)),
            Ok(Some(Effect::Stop))
        );
    }
}

#[test]
fn discard_requires_a_live_confirmation_and_settles_pending_creation() {
    let mut take = Fixture::new();
    let ask = Command::RequestDiscard { selection: INITIAL };
    let answer = |confirmation, confirm| Command::AnswerDiscard {
        selection: INITIAL,
        confirmation,
        confirm,
    };
    take.arm();
    assert_eq!(take.send(ask.clone()), Err(ControlError::IllegalTransition));
    take.accept();
    assert_eq!(
        take.send(answer(0, true)),
        Err(ControlError::ConfirmationMismatch)
    );
    assert_eq!(take.send(ask.clone()), Ok(None));
    let declined = take.status().discard_confirmation.unwrap();
    assert_eq!(take.send(ask.clone()), Ok(None));
    assert_eq!(take.status().discard_confirmation, Some(declined));
    assert_eq!(take.send(answer(declined, false)), Ok(None));
    assert_eq!(take.status().phase, Phase::Starting);
    assert_eq!(take.send(ask), Ok(None));
    let confirmed = take.status().discard_confirmation.unwrap();
    assert_ne!(declined, confirmed);
    assert_eq!(
        take.send(answer(declined, true)),
        Err(ControlError::ConfirmationMismatch)
    );
    assert_eq!(
        take.send(answer(confirmed, true)),
        Ok(Some(Effect::Discard))
    );
    let (reply, effect) = take
        .recorder
        .request(request(take.sequence, answer(confirmed, true)));
    assert_eq!((reply.result, effect), (Ok(()), None));
    assert_eq!(take.status().phase, Phase::Discarding);
    assert_eq!(take.worker(WorkerEvent::Reserved(ID)), Ok(None));
    assert_eq!(take.worker(WorkerEvent::Discarded), Ok(None));
    assert_eq!(take.status().phase, Phase::Discarded);
    assert_eq!(
        take.worker(WorkerEvent::Discarded),
        Err(ControlError::IllegalTransition)
    );
}

#[test]
fn malformed_discard_answer_keeps_the_live_confirmation() {
    let mut take = Fixture::new();
    take.running();
    take.send(Command::RequestDiscard { selection: INITIAL })
        .unwrap();
    let before = take.status().clone();
    let malformed = request(take.sequence + 1, Command::Malformed);
    let id = malformed.id;
    let (reply, effect) = take.recorder.request(malformed);
    assert_eq!(reply.request, id);
    assert_eq!(reply.result, Err(ControlError::MalformedRequest));
    assert_eq!(effect, None);
    assert_eq!(reply.status, before);
    assert_eq!(take.status(), &before);

    let answer = Command::AnswerDiscard {
        selection: INITIAL,
        confirmation: before.discard_confirmation.unwrap(),
        confirm: true,
    };
    assert_eq!(take.send(answer), Ok(Some(Effect::Discard)));
}

#[test]
fn unknown_desired_state_cannot_change_a_starting_recording() {
    let mut take = Fixture::new();
    take.arm();
    take.accept();
    let before = take.status().clone();
    assert_eq!(
        take.send(desire(DesiredState::Unknown("checkpointing".into()))),
        Err(ControlError::Unsupported)
    );
    assert_eq!(take.status(), &before);
}

#[test]
fn rejected_commands_check_session_before_sequence_and_sequence_before_payload() {
    let mut take = Fixture::new();
    take.running();
    let before = take.status().clone();
    for (command, fresh_result) in [
        (Command::Unsupported, ControlError::Unsupported),
        (Command::Malformed, ControlError::MalformedRequest),
    ] {
        for (session, sequence, error) in [
            (Some(SessionToken(43)), 1, ControlError::WrongSession),
            (Some(SESSION), 1, ControlError::StaleRequest),
            (Some(SESSION), take.sequence + 1, fresh_result),
        ] {
            let request = Request {
                session,
                ..request(sequence, command.clone())
            };
            let id = request.id;
            let (reply, effect) = take.recorder.request(request);
            assert_eq!(
                (reply.request, reply.result, effect),
                (id, Err(error), None)
            );
            assert_eq!(reply.status, before);
        }
    }
    assert_eq!(take.status(), &before);
}

#[test]
fn reconnecting_tray_snapshot_ignores_mutation_sequence_without_advancing_it() {
    let mut take = Fixture::new();
    take.running();
    take.send(desire(DesiredState::Paused)).unwrap();
    take.send(desire(DesiredState::Running)).unwrap();
    assert_eq!(take.recorder.client_lost(Client::Tray), None);
    let before = take.status().clone();
    for (session, sequence) in [(None, 1), (Some(SESSION), 1), (None, u64::MAX)] {
        let query = Request {
            session,
            ..request(sequence, Command::Snapshot)
        };
        let id = query.id;
        let (reply, effect) = take.recorder.request(query);
        assert_eq!((reply.request, reply.result, effect), (id, Ok(()), None));
        assert_eq!(reply.status, before);
    }
    assert_eq!(
        take.send(desire(DesiredState::Paused)),
        Ok(Some(Effect::CloseAdmission))
    );
}

#[test]
fn sessionless_unsupported_probes_bypass_mutation_ordering() {
    let mut take = Fixture::new();
    take.running();
    let before = take.status().clone();
    for (command, sequence, error) in [
        (Command::Unsupported, 1, ControlError::Unsupported),
        (Command::Unsupported, u64::MAX, ControlError::Unsupported),
        (Command::Malformed, 1, ControlError::WrongSession),
    ] {
        let probe = Request {
            session: None,
            ..request(sequence, command)
        };
        let id = probe.id;
        let (reply, effect) = take.recorder.request(probe);
        assert_eq!(
            (reply.request, reply.result, effect),
            (id, Err(error), None)
        );
        assert_eq!(reply.status, before);
    }
    assert_eq!(
        take.send(desire(DesiredState::Paused)),
        Ok(Some(Effect::CloseAdmission))
    );
}

#[test]
fn durable_progress_is_monotonic_and_failure_preserves_the_prefix() {
    let mut take = Fixture::new();
    take.running();
    let init = DurableProgress {
        bytes: 500,
        ..DurableProgress::default()
    };
    assert_eq!(take.worker(WorkerEvent::Flushed(init)), Ok(None));
    assert_eq!(take.status().durable.end_100ns, 0);
    assert_eq!(take.worker(WorkerEvent::Flushed(FLUSHED)), Ok(None));
    assert_eq!(take.status().elapsed_100ns, FLUSHED.end_100ns);
    let before = take.status().clone();
    assert_eq!(take.worker(WorkerEvent::Flushed(FLUSHED)), Ok(None));
    for progress in [
        init,
        DurableProgress {
            bytes: 1999,
            ..FLUSHED
        },
        DurableProgress {
            fragments: 2,
            ..FLUSHED
        },
        DurableProgress {
            end_100ns: 3_000_000,
            ..FLUSHED
        },
    ] {
        assert_eq!(
            take.worker(WorkerEvent::Flushed(progress)),
            Err(ControlError::InvalidProgress)
        );
    }
    assert_eq!(
        take.worker(WorkerEvent::Progress {
            elapsed_100ns: 0,
            dropped_frames: 0
        }),
        Ok(None)
    );
    assert_eq!(take.status(), &before);
    assert_eq!(take.worker(WorkerEvent::Warning(Some(reason()))), Ok(None));
    assert_eq!(take.status().reason, Some(reason()));
    assert_eq!(take.worker(WorkerEvent::Warning(None)), Ok(None));
    assert_eq!(take.status().reason, None);
    assert_eq!(
        take.worker(WorkerEvent::Failed(reason())),
        Ok(Some(Effect::Quiesce))
    );
    assert_eq!(take.status().phase, Phase::Failed);
    assert_eq!(take.status().capture_id, Some(ID));
    assert_eq!(take.status().reason, Some(reason()));
    assert_eq!(take.status().durable, FLUSHED);
    assert_eq!(
        take.send(Command::RequestDiscard { selection: INITIAL }),
        Ok(None)
    );
}

#[test]
fn reservation_failure_and_late_durable_creation_remain_visible() {
    let mut take = Fixture::new();
    take.arm();
    take.accept();
    assert_eq!(
        take.worker(WorkerEvent::ReservationFailed(reason())),
        Ok(Some(Effect::Quiesce))
    );
    assert_eq!(take.status().phase, Phase::Failed);
    assert_eq!(take.status().reason, Some(reason()));
    assert_eq!(take.status().capture_id, None);
    assert_eq!(
        take.worker(WorkerEvent::Reserved(ID)),
        Err(ControlError::IllegalTransition)
    );

    let mut take = Fixture::new();
    take.arm();
    take.accept();
    assert_eq!(
        take.worker(WorkerEvent::Failed(reason())),
        Ok(Some(Effect::Quiesce))
    );
    assert_eq!(take.worker(WorkerEvent::Reserved(ID)), Ok(None));
    assert_eq!(take.status().capture_id, Some(ID));
    assert_eq!(take.status().phase, Phase::Failed);
}

#[test]
fn invalid_inputs_and_illegal_transitions_leave_the_snapshot_unchanged() {
    let mut take = Fixture::new();
    assert_eq!(
        take.send(Command::Arm {
            attempt: ATTEMPT,
            monitor: 0
        }),
        Err(ControlError::InvalidTarget)
    );
    take.arm();
    let before = take.status().clone();
    let other = AttemptId(8);
    for command in [
        desire(DesiredState::Paused),
        desire(DesiredState::Running),
        desire(DesiredState::Stopped),
        Command::Arm {
            attempt: other,
            monitor: 9,
        },
    ] {
        assert_eq!(take.send(command), Err(ControlError::IllegalTransition));
    }
    assert_eq!(
        take.send(Command::Cancel { attempt: other }),
        Err(ControlError::StaleSelection)
    );
    for event in [
        WorkerEvent::Reserved(ID),
        WorkerEvent::StartReady,
        WorkerEvent::Flushed(FLUSHED),
        WorkerEvent::Drained,
        WorkerEvent::Published,
        WorkerEvent::Discarded,
    ] {
        assert_eq!(take.worker(event), Err(ControlError::IllegalTransition));
    }
    for target in [
        Target::Display(0),
        Target::Region {
            display: 9,
            rect: Rect::default(),
        },
        Target::Window {
            handle: 0,
            process: ProcessIdentity {
                pid: 1,
                created_at: 2,
            },
        },
    ] {
        assert_eq!(
            take.send(Command::Retarget {
                selection: Selection {
                    generation: 2,
                    ..INITIAL
                },
                target
            }),
            Err(ControlError::InvalidTarget)
        );
    }
    for options in [
        Options {
            codec: Codec::H264,
            keep_hdr: true,
            ..Options::default()
        },
        Options {
            sound: Sound::Application(ProcessIdentity {
                pid: 0,
                created_at: 0,
            }),
            ..Options::default()
        },
    ] {
        let error = if options.keep_hdr {
            ControlError::HdrNeedsCodec
        } else {
            ControlError::InvalidOptions
        };
        assert_eq!(
            take.send(Command::Accept {
                selection: INITIAL,
                options
            }),
            Err(error)
        );
    }
    assert_eq!(take.status(), &before);
}

#[test]
fn discard_and_publish_race_retires_the_losing_operation() {
    for confirmation_wins in [false, true] {
        let mut take = Fixture::new();
        take.running();
        take.send(desire(DesiredState::Paused)).unwrap();
        take.send(Command::RequestDiscard { selection: INITIAL })
            .unwrap();
        let confirmation = take.status().discard_confirmation.unwrap();
        let confirm = Command::AnswerDiscard {
            selection: INITIAL,
            confirmation,
            confirm: true,
        };
        take.worker(WorkerEvent::Flushed(FLUSHED)).unwrap();
        take.send(desire(DesiredState::Stopped)).unwrap();
        assert_eq!(
            take.worker(WorkerEvent::Drained),
            Ok(Some(Effect::Finalize))
        );
        if confirmation_wins {
            assert_eq!(take.send(confirm), Ok(Some(Effect::Discard)));
            assert_eq!(
                take.worker(WorkerEvent::Published),
                Err(ControlError::IllegalTransition)
            );
            assert_eq!(take.worker(WorkerEvent::Failed(reason())), Ok(None));
            assert_eq!(take.status().phase, Phase::Discarding);
            assert_eq!(take.status().reason, Some(reason()));
            assert_eq!(take.status().durable, FLUSHED);
            assert_eq!(take.worker(WorkerEvent::Discarded), Ok(None));
            assert_eq!(take.status().phase, Phase::Discarded);
        } else {
            assert_eq!(take.worker(WorkerEvent::Published), Ok(None));
            assert_eq!(take.send(confirm), Err(ControlError::ConfirmationMismatch));
            assert_eq!(take.status().phase, Phase::Finished);
        }
    }
}

#[test]
fn kept_duration_requires_publication_and_clears_when_discarding() {
    let mut take = Fixture::new();
    take.running();
    take.worker(WorkerEvent::Flushed(FLUSHED)).unwrap();
    let kept = WorkerEvent::PrefixKept {
        end_100ns: FLUSHED.end_100ns,
    };
    assert_eq!(
        take.worker(kept.clone()),
        Err(ControlError::IllegalTransition)
    );
    assert_eq!(
        take.worker(WorkerEvent::Failed(reason())),
        Ok(Some(Effect::Quiesce))
    );
    assert_eq!(take.status().kept_100ns, None);
    assert_eq!(take.worker(kept.clone()), Ok(None));
    assert_eq!(take.status().phase, Phase::Failed);
    assert_eq!(take.status().reason, Some(reason()));
    assert_eq!(take.status().kept_100ns, Some(FLUSHED.end_100ns));
    take.send(Command::RequestDiscard { selection: INITIAL })
        .unwrap();
    assert_eq!(take.status().kept_100ns, Some(FLUSHED.end_100ns));
    let confirmation = take.status().discard_confirmation.unwrap();
    take.send(Command::AnswerDiscard {
        selection: INITIAL,
        confirmation,
        confirm: true,
    })
    .unwrap();
    assert_eq!(take.worker(kept), Err(ControlError::IllegalTransition));
    assert_eq!(take.worker(WorkerEvent::Discarded), Ok(None));
    assert_eq!(take.status().kept_100ns, None);
}

#[test]
fn failures_while_arming_or_finalizing_preserve_the_actual_durable_state() {
    for ready in [false, true] {
        let mut take = Fixture::new();
        take.arm();
        if ready {
            take.worker(WorkerEvent::TargetReady).unwrap();
        }
        assert_eq!(
            take.worker(WorkerEvent::Failed(reason())),
            Ok(Some(Effect::Quiesce))
        );
        assert_eq!(take.status().phase, Phase::Failed);
        assert_eq!(take.status().capture_id, None);
        assert_eq!(take.status().desired, None);
        assert_eq!(
            take.worker(WorkerEvent::Failed(reason())),
            Err(ControlError::IllegalTransition)
        );
    }
    let mut take = Fixture::new();
    take.running();
    take.worker(WorkerEvent::Flushed(FLUSHED)).unwrap();
    take.send(desire(DesiredState::Stopped)).unwrap();
    take.worker(WorkerEvent::Drained).unwrap();
    let rewrite = Reason::Diagnostic {
        operation: "rewrite".into(),
        detail: "disk full".into(),
        code: Some(-1),
    };
    assert_eq!(
        take.worker(WorkerEvent::Failed(rewrite.clone())),
        Ok(Some(Effect::Quiesce))
    );
    assert_eq!(take.status().phase, Phase::Failed);
    assert_eq!(take.status().reason, Some(rewrite));
    assert_eq!(take.status().durable, FLUSHED);
    assert_eq!(
        take.worker(WorkerEvent::Published),
        Err(ControlError::IllegalTransition)
    );
}

#[test]
fn drain_and_discard_completions_wait_for_reservation() {
    for discard in [false, true] {
        let mut take = Fixture::new();
        take.arm();
        take.accept();
        let (completion, pending, done, effect) = if discard {
            let ask = Command::RequestDiscard { selection: INITIAL };
            assert_eq!(take.send(ask), Ok(None));
            let confirmation = take.status().discard_confirmation.unwrap();
            assert_eq!(
                take.send(Command::AnswerDiscard {
                    selection: INITIAL,
                    confirmation,
                    confirm: true
                }),
                Ok(Some(Effect::Discard))
            );
            (
                WorkerEvent::Discarded,
                Phase::Discarding,
                Phase::Discarded,
                None,
            )
        } else {
            assert_eq!(
                take.send(desire(DesiredState::Stopped)),
                Ok(Some(Effect::Stop))
            );
            (
                WorkerEvent::Drained,
                Phase::Stopping,
                Phase::Finalizing,
                Some(Effect::Finalize),
            )
        };
        assert_eq!(take.worker(completion.clone()), Ok(None));
        assert_eq!(take.worker(completion.clone()), Ok(None));
        assert_eq!(take.status().phase, pending);
        assert_eq!(take.status().capture_id, None);
        assert_eq!(take.worker(WorkerEvent::Reserved(ID)), Ok(effect));
        assert_eq!(take.status().phase, done);
        assert_eq!(take.status().capture_id, Some(ID));
        assert_eq!(
            take.worker(completion),
            Err(ControlError::IllegalTransition)
        );
    }
}

#[test]
fn discard_replaces_a_queued_drain_and_completes_if_reservation_fails() {
    let mut take = Fixture::new();
    take.arm();
    take.accept();
    take.send(desire(DesiredState::Stopped)).unwrap();
    take.worker(WorkerEvent::Drained).unwrap();
    take.send(Command::RequestDiscard { selection: INITIAL })
        .unwrap();
    let confirmation = take.status().discard_confirmation.unwrap();
    assert_eq!(
        take.send(Command::AnswerDiscard {
            selection: INITIAL,
            confirmation,
            confirm: true
        }),
        Ok(Some(Effect::Discard))
    );
    assert_eq!(take.worker(WorkerEvent::Discarded), Ok(None));
    assert_eq!(
        take.worker(WorkerEvent::ReservationFailed(reason())),
        Ok(None)
    );
    assert_eq!(take.status().phase, Phase::Discarded);
    assert_eq!(take.status().reason, Some(reason()));
    assert_eq!(take.status().capture_id, None);
}

#[test]
fn stale_progress_keeps_new_drops_and_never_rewinds_elapsed() {
    let mut take = Fixture::new();
    take.running();
    take.worker(WorkerEvent::Flushed(FLUSHED)).unwrap();
    let since_flush = take.status().clone();
    assert_eq!(
        take.worker(WorkerEvent::Progress {
            elapsed_100ns: FLUSHED.end_100ns - 1,
            dropped_frames: 7
        }),
        Ok(None)
    );
    assert_eq!(take.status().elapsed_100ns, FLUSHED.end_100ns);
    assert_eq!(take.status().dropped_frames, 7);
    assert!(take.status().is_newer_than(&since_flush));
    assert_eq!(
        take.worker(WorkerEvent::Progress {
            elapsed_100ns: FLUSHED.end_100ns + 10,
            dropped_frames: 3
        }),
        Ok(None)
    );
    let newest = take.status().clone();
    assert_eq!(newest.dropped_frames, 7);
    assert_eq!(newest.elapsed_100ns, FLUSHED.end_100ns + 10);
    take.worker(WorkerEvent::Progress {
        elapsed_100ns: 0,
        dropped_frames: 0,
    })
    .unwrap();
    assert_eq!(take.status(), &newest);
}

#[test]
fn countdown_cancel_only_discards_empty_takes_and_disconnect_never_discards() {
    for pending in [true, false] {
        let mut take = Fixture::new();
        take.arm();
        take.accept();
        if !pending {
            take.worker(WorkerEvent::Reserved(ID)).unwrap();
            take.worker(WorkerEvent::Flushed(DurableProgress {
                bytes: 500,
                ..DurableProgress::default()
            }))
            .unwrap();
        }
        let before_disconnect = take.status().clone();
        assert_eq!(take.recorder.client_lost(Client::Picker(ATTEMPT)), None);
        assert_eq!(take.recorder.client_lost(Client::Tray), None);
        assert_eq!(take.status(), &before_disconnect);
        let cancel = Command::Cancel { attempt: ATTEMPT };
        assert_eq!(take.send(cancel.clone()), Ok(Some(Effect::DiscardEmpty)));
        let (_, replay) = take.recorder.request(request(take.sequence, cancel));
        assert_eq!(replay, None);
        assert_eq!(
            take.worker(WorkerEvent::StartReady),
            Err(ControlError::IllegalTransition)
        );
        assert_eq!(take.worker(WorkerEvent::Discarded), Ok(None));
        if pending {
            assert_eq!(take.status().phase, Phase::Discarding);
            assert_eq!(take.worker(WorkerEvent::Reserved(ID)), Ok(None));
        }
        assert_eq!(take.status().phase, Phase::Discarded);
    }

    let mut take = Fixture::new();
    take.arm();
    take.accept();
    take.worker(WorkerEvent::Reserved(ID)).unwrap();
    take.worker(WorkerEvent::Flushed(FLUSHED)).unwrap();
    let before_cancel = take.status().clone();
    assert_eq!(
        take.send(Command::Cancel { attempt: ATTEMPT }),
        Err(ControlError::IllegalTransition)
    );
    assert_eq!(take.recorder.client_lost(Client::Picker(ATTEMPT)), None);
    assert_eq!(take.status(), &before_cancel);
    assert_eq!(
        take.send(Command::AnswerDiscard {
            selection: INITIAL,
            confirmation: 0,
            confirm: true
        }),
        Err(ControlError::ConfirmationMismatch)
    );
    take.send(Command::RequestDiscard { selection: INITIAL })
        .unwrap();
    let confirmation = take.status().discard_confirmation.unwrap();
    assert_eq!(
        take.send(Command::AnswerDiscard {
            selection: INITIAL,
            confirmation,
            confirm: true
        }),
        Ok(Some(Effect::Discard))
    );
}

#[test]
fn restarted_client_and_competing_commands_follow_arrival_order() {
    let mut take = Fixture::new();
    take.running();
    let pause = request(100, desire(DesiredState::Paused));
    let restarted = Request {
        id: RequestId {
            session_nonce: 52,
            sequence: 1,
            ..pause.id
        },
        command: desire(DesiredState::Running),
        ..pause
    };
    let competing = Request {
        id: RequestId {
            client: 7,
            ..restarted.id
        },
        command: pause.command.clone(),
        ..restarted
    };
    for (command, expected, phase) in [
        (pause.clone(), Some(Effect::CloseAdmission), Phase::Paused),
        (
            restarted.clone(),
            Some(Effect::ResumeAdmission),
            Phase::Running,
        ),
        (pause, None, Phase::Running),
        (competing, Some(Effect::CloseAdmission), Phase::Paused),
        (restarted, None, Phase::Paused),
    ] {
        let id = command.id;
        let (reply, effect) = take.recorder.request(command);
        assert_eq!(reply.request, id);
        assert_eq!(reply.result, Ok(()));
        assert_eq!(effect, expected);
        assert_eq!(reply.status.phase, phase);
    }
}

#[test]
fn finalization_keeps_the_last_flush_when_reports_arrive_out_of_order() {
    for publish_first in [false, true] {
        let mut take = Fixture::new();
        take.running();
        assert_eq!(
            take.send(desire(DesiredState::Stopped)),
            Ok(Some(Effect::Stop))
        );
        assert_eq!(
            take.worker(WorkerEvent::Drained),
            Ok(Some(Effect::Finalize))
        );
        assert_eq!(take.status().phase, Phase::Finalizing);
        assert_eq!(take.status().durable.fragments, 0);
        if publish_first {
            assert_eq!(take.worker(WorkerEvent::Published), Ok(None));
        }
        assert_eq!(take.worker(WorkerEvent::Flushed(FLUSHED)), Ok(None));
        if !publish_first {
            assert_eq!(take.status().phase, Phase::Finalizing);
            assert_eq!(take.worker(WorkerEvent::Published), Ok(None));
        }
        assert_eq!(take.status().phase, Phase::Finished);
        assert_eq!(take.status().durable, FLUSHED);
    }
}

#[test]
fn finalization_failure_keeps_the_late_acknowledged_prefix() {
    let mut take = Fixture::new();
    take.running();
    take.send(desire(DesiredState::Stopped)).unwrap();
    take.worker(WorkerEvent::Drained).unwrap();
    take.worker(WorkerEvent::Failed(reason())).unwrap();
    assert_eq!(take.worker(WorkerEvent::Flushed(FLUSHED)), Ok(None));
    assert_eq!(take.status().phase, Phase::Failed);
    assert_eq!(take.status().reason, Some(reason()));
    assert_eq!(take.status().durable, FLUSHED);
}

#[test]
fn verified_picker_loss_exits_only_a_failed_unaccepted_attempt() {
    for accepted in [false, true] {
        let mut take = Fixture::new();
        take.arm();
        if accepted {
            take.accept();
        }
        assert_eq!(
            take.worker(WorkerEvent::Failed(reason())),
            Ok(Some(Effect::Quiesce))
        );
        assert_eq!(take.recorder.client_lost(Client::Tray), None);
        assert_eq!(
            take.recorder.client_lost(Client::Picker(AttemptId(99))),
            None
        );
        let effect = take.recorder.client_lost(Client::Picker(ATTEMPT));
        assert_eq!(effect, if accepted { None } else { Some(Effect::Exit) });
        assert_eq!(take.recorder.client_lost(Client::Picker(ATTEMPT)), None);
        assert_eq!(take.status().phase, Phase::Failed);
        assert_eq!(take.status().reason, Some(reason()));
    }
}

#[test]
fn application_identity_can_be_bound_at_arm_or_accept() {
    let process = ProcessIdentity {
        pid: 42,
        created_at: 100,
    };
    let application = ApplicationIdentity {
        process,
        executable: r"C:\Apps\Player.exe".into(),
    };
    let options = Options {
        sound: Sound::Application(process),
        ..Options::default()
    };
    for preselected in [true, false] {
        let mut take = Fixture::new();
        let command = if preselected {
            take.send(Command::ArmApplication {
                attempt: INITIAL.attempt,
                monitor: 1,
                application: application.clone(),
            })
            .unwrap();
            let reused = Options {
                sound: Sound::Application(ProcessIdentity {
                    created_at: 101,
                    ..process
                }),
                ..options
            };
            assert_eq!(
                take.send(Command::Accept {
                    selection: INITIAL,
                    options: reused
                }),
                Err(ControlError::InvalidOptions)
            );
            Command::Accept {
                selection: INITIAL,
                options,
            }
        } else {
            take.arm();
            assert_eq!(
                take.send(Command::AcceptApplication {
                    selection: INITIAL,
                    options,
                    executable: String::new(),
                }),
                Err(ControlError::InvalidOptions)
            );
            Command::AcceptApplication {
                selection: INITIAL,
                options,
                executable: application.executable.clone(),
            }
        };
        assert!(matches!(
            take.send(command.clone()),
            Ok(Some(Effect::Reserve { .. }))
        ));
        assert_eq!(take.recorder.application(), Some(&application));
        assert_eq!(take.send(command), Ok(None));
        assert_eq!(
            take.send(Command::AcceptApplication {
                selection: INITIAL,
                options,
                executable: "different.exe".into(),
            }),
            Err(ControlError::IllegalTransition)
        );
    }
}

#[test]
fn automatic_application_sound_requires_a_region() {
    let mut take = Fixture::new();
    take.arm();
    let options = Options {
        sound: Sound::RegionApplication,
        ..Options::default()
    };
    assert_eq!(
        take.send(Command::Accept {
            selection: INITIAL,
            options
        }),
        Err(ControlError::InvalidOptions)
    );
    let selection = Selection {
        generation: 2,
        ..INITIAL
    };
    let target = Target::Region {
        display: 1,
        rect: Rect::new(10, 20, 640, 480),
    };
    take.send(Command::Retarget { selection, target }).unwrap();
    assert_eq!(
        take.send(Command::Accept { selection, options }),
        Ok(Some(Effect::Reserve { target, options }))
    );
    take.recorder
        .worker(selection, WorkerEvent::SoundApplication("Player".into()))
        .unwrap();
    assert_eq!(take.status().sound_application.as_deref(), Some("Player"));
}

#[test]
fn application_sound_can_follow_the_recorded_window_owner() {
    let mut take = Fixture::new();
    take.arm();
    let selection = Selection {
        generation: 2,
        ..INITIAL
    };
    let process = ProcessIdentity {
        pid: 10,
        created_at: 100,
    };
    let target = Target::Window { handle: 5, process };
    take.send(Command::Retarget { selection, target }).unwrap();
    let options = Options {
        sound: Sound::Application(process),
        ..Options::default()
    };
    assert_eq!(
        take.send(Command::Accept { selection, options }),
        Ok(Some(Effect::Reserve { target, options }))
    );
}

#[test]
fn default_options_are_h264_and_the_model_accepts_av1_and_hevc_with_hdr() {
    assert_eq!(Options::default().codec, Codec::H264);
    assert!(Options::default().supported_by_v1());
    let process = ProcessIdentity {
        pid: 9,
        created_at: 1,
    };
    for codec in [Codec::Av1, Codec::Hevc] {
        for keep_hdr in [false, true] {
            let mut take = Fixture::new();
            take.arm();
            let options = Options {
                codec,
                keep_hdr,
                ..Options::default()
            };
            assert!(
                matches!(take.send(Command::Accept { selection: INITIAL, options }),
                Ok(Some(Effect::Reserve { options: actual, .. })) if actual == options)
            );
        }
    }
    assert!(
        Options {
            sound: Sound::Application(process),
            ..Options::default()
        }
        .supported_by_v1()
    );
    let rejected = [
        Options {
            sound: Sound::Application(process),
            ..Options::default()
        },
        Options {
            constant_frame_rate: true,
            ..Options::default()
        },
    ];
    for options in rejected {
        let mut take = Fixture::new();
        take.arm();
        let before = take.status().phase;
        assert_eq!(
            take.send(Command::Accept {
                selection: INITIAL,
                options
            }),
            Err(ControlError::InvalidOptions),
            "{options:?}"
        );
        assert_eq!(take.status().phase, before);
        assert_eq!(take.status().capture_id, None);
    }
    let mut take = Fixture::new();
    take.arm();
    let system = Options {
        sound: Sound::System,
        frame_rate: FrameRate::Fps30,
        ..Options::default()
    };
    assert!(
        take.send(Command::Accept {
            selection: INITIAL,
            options: system
        })
        .is_ok()
    );
}

#[test]
fn disk_low_and_target_closed_stop_and_finish_keeping_the_file() {
    let cases = [
        (
            WorkerEvent::DiskLow {
                free_bytes: 1 << 30,
            },
            Reason::DiskLow {
                free_bytes: 1 << 30,
            },
        ),
        (WorkerEvent::TargetClosed, Reason::TargetClosed),
    ];
    for (event, reason) in cases {
        for pause_first in [false, true] {
            let mut take = Fixture::new();
            take.running();
            if pause_first {
                take.send(desire(DesiredState::Paused)).unwrap();
            }
            assert_eq!(take.worker(event.clone()), Ok(Some(Effect::Stop)));
            assert_eq!(take.status().phase, Phase::Stopping);
            assert_eq!(take.status().desired, Some(DesiredState::Stopped));
            assert_eq!(take.status().reason, Some(reason.clone()));
            // A repeat while stopping changes nothing.
            let before = take.status().clone();
            assert_eq!(take.worker(event.clone()), Ok(None));
            assert_eq!(take.status(), &before);
            assert_eq!(
                take.worker(WorkerEvent::Drained),
                Ok(Some(Effect::Finalize))
            );
            assert_eq!(take.worker(WorkerEvent::Published), Ok(None));
            assert_eq!(take.status().phase, Phase::Finished);
            assert_eq!(take.status().reason, Some(reason.clone()));
            assert_eq!(take.status().discard_confirmation, None);
        }
    }
}

#[test]
fn worker_requests_are_refused_when_no_recording_is_active() {
    for event in [
        WorkerEvent::DiskLow { free_bytes: 5 },
        WorkerEvent::TargetClosed,
        WorkerEvent::TargetMinimized,
        WorkerEvent::SoundLevel(Some(5)),
    ] {
        let mut take = Fixture::new();
        take.arm();
        assert_eq!(
            take.worker(event.clone()),
            Err(ControlError::IllegalTransition)
        );
        assert_eq!(take.status().reason, None);
    }
}

#[test]
fn minimizing_the_target_pauses_until_an_explicit_resume() {
    let mut take = Fixture::new();
    take.running();
    assert_eq!(
        take.worker(WorkerEvent::TargetMinimized),
        Ok(Some(Effect::CloseAdmission))
    );
    assert_eq!(take.status().phase, Phase::Paused);
    assert_eq!(take.status().desired, Some(DesiredState::Paused));
    assert_eq!(take.status().reason, Some(Reason::TargetMinimized));
    // A repeat is a no-op, and a warning clear does not erase the notice.
    assert_eq!(take.worker(WorkerEvent::TargetMinimized), Ok(None));
    assert_eq!(take.worker(WorkerEvent::Warning(None)), Ok(None));
    assert_eq!(take.status().reason, Some(Reason::TargetMinimized));
    assert_eq!(
        take.send(desire(DesiredState::Running)),
        Ok(Some(Effect::ResumeAdmission))
    );
    assert_eq!(take.status().phase, Phase::Running);
    assert_eq!(take.status().reason, None);
    // The user can still stop from the auto-paused state.
    take.worker(WorkerEvent::TargetMinimized).unwrap();
    assert_eq!(
        take.send(desire(DesiredState::Stopped)),
        Ok(Some(Effect::Stop))
    );
}

#[test]
fn r16b_late_diagnostic_preserves_the_pause_reason() {
    let mut take = Fixture::new();
    take.running();
    take.worker(WorkerEvent::TargetMinimized).unwrap();
    take.worker(WorkerEvent::Warning(Some(Reason::Diagnostic {
        operation: "capture border".into(),
        detail: "border remains visible".into(),
        code: None,
    })))
    .unwrap();
    assert_eq!(take.status().reason, Some(Reason::TargetMinimized));
}

#[test]
fn r16b_discard_retires_the_pause_reason() {
    let mut take = Fixture::new();
    take.running();
    take.worker(WorkerEvent::TargetMinimized).unwrap();
    take.send(Command::RequestDiscard { selection: INITIAL })
        .unwrap();
    take.send(Command::AnswerDiscard {
        selection: INITIAL,
        confirmation: take.status().discard_confirmation.unwrap(),
        confirm: true,
    })
    .unwrap();
    assert_eq!(take.status().phase, Phase::Discarding);
    assert_eq!(take.status().reason, None);
}

#[test]
fn controls_failure_preserves_auto_pause_reason_until_the_fail_safe_stops() {
    let mut take = Fixture::new();
    take.running();
    take.worker(WorkerEvent::TargetMinimized).unwrap();
    take.worker(WorkerEvent::Warning(Some(Reason::Diagnostic {
        operation: "recording controls".into(),
        detail: "presentation failed".into(),
        code: None,
    })))
    .unwrap();
    assert!(take.status().controls_unavailable);
    assert_eq!(take.status().phase, Phase::Paused);
    assert_eq!(take.status().reason, Some(Reason::TargetMinimized));
    assert_eq!(
        take.worker(WorkerEvent::ControlsUnavailableStop),
        Ok(Some(Effect::Stop))
    );
    assert_eq!(take.status().reason, Some(Reason::ControlsUnavailable));
}

#[test]
fn minimizing_during_startup_starts_the_recording_paused() {
    let mut take = Fixture::new();
    take.arm();
    take.worker(WorkerEvent::TargetReady).unwrap();
    take.accept();
    take.worker(WorkerEvent::Reserved(ID)).unwrap();
    assert_eq!(take.worker(WorkerEvent::TargetMinimized), Ok(None));
    assert_eq!(take.worker(WorkerEvent::StartReady), Ok(None));
    assert_eq!(take.status().phase, Phase::Paused);
    assert_eq!(take.status().reason, Some(Reason::TargetMinimized));
    assert_eq!(
        take.send(desire(DesiredState::Running)),
        Ok(Some(Effect::StartAdmission))
    );
    assert_eq!(take.status().phase, Phase::Running);
}

#[test]
fn closing_an_auto_paused_window_finishes_the_kept_prefix() {
    let mut take = Fixture::new();
    take.running();
    let prefix = DurableProgress {
        end_100ns: 42,
        bytes: 100,
        fragments: 1,
    };
    take.worker(WorkerEvent::Flushed(prefix)).unwrap();
    take.worker(WorkerEvent::TargetMinimized).unwrap();
    assert_eq!(
        take.worker(WorkerEvent::TargetClosed),
        Ok(Some(Effect::Stop))
    );
    assert_eq!(
        take.worker(WorkerEvent::Drained),
        Ok(Some(Effect::Finalize))
    );
    assert_eq!(take.worker(WorkerEvent::Published), Ok(None));
    assert_eq!(take.status().phase, Phase::Finished);
    assert_eq!(take.status().reason, Some(Reason::TargetClosed));
    assert_eq!(take.status().durable, prefix);
}

#[test]
fn minimizing_during_a_manual_startup_pause_preserves_its_reason() {
    let mut take = Fixture::new();
    take.arm();
    take.worker(WorkerEvent::TargetReady).unwrap();
    take.accept();
    take.worker(WorkerEvent::Reserved(ID)).unwrap();
    take.send(desire(DesiredState::Paused)).unwrap();
    assert_eq!(take.worker(WorkerEvent::TargetMinimized), Ok(None));
    assert_eq!(take.worker(WorkerEvent::StartReady), Ok(None));
    assert_eq!(take.status().phase, Phase::Paused);
    assert_eq!(take.status().reason, None);
}

fn sound_options() -> Options {
    Options {
        sound: Sound::System,
        ..Options::default()
    }
}

fn running_with_sound() -> Fixture {
    let mut take = Fixture::new();
    take.arm();
    take.worker(WorkerEvent::TargetReady).unwrap();
    take.send(Command::Accept {
        selection: INITIAL,
        options: sound_options(),
    })
    .unwrap();
    take.worker(WorkerEvent::Reserved(ID)).unwrap();
    take
}

#[test]
fn sound_level_is_clamped_scoped_to_sound_and_cleared_on_stop() {
    let mut take = running_with_sound();
    // Accepted while starting.
    assert_eq!(take.worker(WorkerEvent::SoundLevel(Some(10))), Ok(None));
    assert_eq!(take.status().sound_level, Some(10));
    take.worker(WorkerEvent::StartReady).unwrap();
    let sequence = take.status().sequence;
    take.worker(WorkerEvent::SoundLevel(Some(40))).unwrap();
    assert_eq!(take.status().sound_level, Some(40));
    assert_eq!(take.status().sequence, sequence + 1);
    take.worker(WorkerEvent::SoundLevel(Some(250))).unwrap();
    assert_eq!(take.status().sound_level, Some(100));
    take.send(desire(DesiredState::Stopped)).unwrap();
    assert_eq!(take.status().sound_level, None);
    assert_eq!(take.worker(WorkerEvent::SoundLevel(Some(5))), Ok(None));
    assert_eq!(take.status().sound_level, None);

    // No level when sound is off.
    let mut silent = Fixture::new();
    silent.running();
    assert_eq!(silent.worker(WorkerEvent::SoundLevel(Some(40))), Ok(None));
    assert_eq!(silent.status().sound_level, None);
}

#[test]
fn stop_notices_are_sticky_and_start_phase_events_stop_the_take() {
    for event in [
        WorkerEvent::DiskLow { free_bytes: 7 },
        WorkerEvent::TargetClosed,
    ] {
        let mut take = Fixture::new();
        take.arm();
        take.worker(WorkerEvent::TargetReady).unwrap();
        take.accept();
        assert_eq!(take.worker(event.clone()), Ok(Some(Effect::Stop)));
        assert_eq!(take.status().phase, Phase::Stopping);
        let notice = take.status().reason.clone();
        assert!(notice.as_ref().is_some_and(Reason::is_stop_notice));
        assert_eq!(take.worker(WorkerEvent::Warning(Some(reason()))), Ok(None));
        assert_eq!(take.status().reason, notice);
        // Only a failure replaces it.
        take.worker(WorkerEvent::Failed(reason())).unwrap();
        assert_eq!(take.status().reason, Some(reason()));
    }
}

#[test]
fn a_warning_while_finalizing_keeps_the_notice_of_why_the_recording_stopped() {
    // Whatever warns while the take is finalizing (completion once reported its failures
    // from there), the stop notice stays readable until the take ends.
    for event in [
        WorkerEvent::DiskLow { free_bytes: 7 },
        WorkerEvent::TargetClosed,
    ] {
        let mut take = Fixture::new();
        take.running();
        take.worker(event).unwrap();
        assert_eq!(
            take.worker(WorkerEvent::Drained),
            Ok(Some(Effect::Finalize))
        );
        assert_eq!(take.status().phase, Phase::Finalizing);
        let notice = take.status().reason.clone();
        assert!(notice.as_ref().is_some_and(Reason::is_stop_notice));
        let warning = Reason::Diagnostic {
            operation: String::from("complete recording"),
            detail: String::from("folder denied"),
            code: None,
        };
        assert_eq!(take.worker(WorkerEvent::Warning(Some(warning))), Ok(None));
        assert_eq!(take.status().reason, notice);
    }
}

#[test]
fn late_target_events_are_ignored_after_discard_or_failure() {
    let mut take = Fixture::new();
    take.running();
    take.worker(WorkerEvent::Failed(reason())).unwrap();
    for event in [
        WorkerEvent::DiskLow { free_bytes: 1 },
        WorkerEvent::TargetClosed,
        WorkerEvent::TargetMinimized,
        WorkerEvent::SoundLevel(Some(3)),
    ] {
        let before = take.status().clone();
        assert_eq!(take.worker(event), Ok(None));
        assert_eq!(take.status(), &before);
    }
}

#[test]
fn minimize_notice_is_retired_by_any_explicit_leave_and_replaces_warnings() {
    // Resume while still starting.
    let mut take = Fixture::new();
    take.arm();
    take.worker(WorkerEvent::TargetReady).unwrap();
    take.accept();
    take.worker(WorkerEvent::Reserved(ID)).unwrap();
    take.worker(WorkerEvent::Warning(Some(reason()))).unwrap();
    take.worker(WorkerEvent::TargetMinimized).unwrap();
    assert_eq!(take.status().reason, Some(Reason::TargetMinimized));
    assert_eq!(take.send(desire(DesiredState::Running)), Ok(None));
    assert_eq!(take.status().reason, None);
    assert_eq!(
        take.worker(WorkerEvent::StartReady),
        Ok(Some(Effect::StartAdmission))
    );

    // Stop from the auto-pause.
    let mut take = Fixture::new();
    take.running();
    take.worker(WorkerEvent::TargetMinimized).unwrap();
    take.send(desire(DesiredState::Stopped)).unwrap();
    assert_eq!(take.status().reason, None);

    // Minimizing during a manual pause preserves its reason and admission state.
    let mut take = Fixture::new();
    take.running();
    take.send(desire(DesiredState::Paused)).unwrap();
    assert_eq!(take.worker(WorkerEvent::TargetMinimized), Ok(None));
    assert_eq!(take.status().phase, Phase::Paused);
    assert_eq!(take.status().reason, None);
}
