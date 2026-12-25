//! Tests of the window: opening, closing, playing, trimming and repairing.

use super::*;
use super::{
    editor::guarded_output,
    load::{CancelReader, Clip, load, read_movie},
    recording::{Shown, draw_stage, paint_picture},
    repair::{capture_line, keep_deleted_question, repair_with_consent},
    transport::{
        Cadence, DEFAULT_REFRESH, HOLD, MAX_LEAD, composition_grid, measure_lead, next_tick,
    },
    trimming::{Exported, guarded_export, previous_playable_frame},
};

#[test]
fn a_pending_switch_blocks_new_trim_gestures_and_waits_for_the_active_drag_save() {
    let current = CaptureId::new(2, 0);
    let next = CaptureId::new(3, 0);
    let mut shell = Shell::new(current, Ok(PathBuf::new()), Look::new(false));
    shell.save.status = SaveStatus::Saving;
    shell.save.edit = 1;
    assert!(shell.queue_selection(next));
    assert!(!shell.trim_gestures_allowed());
    shell.grab = Some(HandleGrab {
        handle: Handle::Start,
        pointer: 0.,
        edge: 0,
    });
    assert!(shell.save.acknowledge(1, &Ok(())));
    assert_eq!(shell.take_ready_selection(), None);
    shell.grab = None;
    shell.save.status = SaveStatus::Saving;
    shell.save.edit = 2;
    assert_eq!(shell.take_ready_selection(), None);
    assert!(!shell.save.acknowledge(1, &Ok(())));
    assert!(shell.save.acknowledge(2, &Ok(())));
    assert_eq!(shell.take_ready_selection(), Some(next));
}

#[test]
fn a_later_open_replaces_the_pending_id_while_export_and_trim_are_busy() {
    let mut shell = Shell::new(CaptureId::new(2, 0), Ok(PathBuf::new()), Look::new(false));
    let first = CaptureId::new(3, 0);
    let latest = CaptureId::new(4, 0);
    shell.exporting = Some(Arc::new(AtomicBool::new(false)));
    assert!(shell.queue_selection(first));
    assert!(shell.queue_selection(latest));
    assert_eq!(shell.take_ready_selection(), None);
    shell.exporting = None;
    shell.save.status = SaveStatus::Saving;
    assert_eq!(shell.take_ready_selection(), None);
    shell.save.status = SaveStatus::Saved;
    assert_eq!(shell.take_ready_selection(), Some(latest));
}

#[test]
fn screenshot_save_failure_survives_a_queued_switch() {
    let mut shell = Shell::new(CaptureId::new(2, 0), Ok(PathBuf::new()), Look::new(false));
    shell.screenshot_output = true;
    let next = CaptureId::new(4, 0);
    shell.queue_selection(next);
    assert_eq!(shell.take_ready_selection(), None);
    let error = "Save failed for existing.png: file exists";
    shell.record_screenshot_output(&Err(error.into()));
    assert_eq!(shell.take_ready_selection(), Some(next));
    shell.clear_export_result();
    assert_eq!(shell.output_error.as_deref(), Some(error));
}

fn history_entry(id: CaptureId, used: bool) -> mdcap_library::HistoryEntry {
    let mut capture = mdcap_model::journal::Capture::new(id, 1, CaptureKind::Screenshot);
    capture.used = used;
    mdcap_library::HistoryEntry {
        capture,
        directory: None,
        journal_uncertain: false,
        annotation_uncertain: false,
        stray_damage: false,
    }
}

#[test]
fn a_load_result_from_a_superseded_entry_is_never_shown() {
    let id = CaptureId::new(2, 0);
    let mut shell = Shell::new(id, Ok(PathBuf::new()), Look::new(false));
    let aiming = history_entry(id, false);
    let confirmed = history_entry(id, true);
    // Before any snapshot there is nothing to compare with: the result stands.
    assert!(!shell.superseded(Some(&aiming)));
    assert!(!shell.superseded(None));
    // Edit opened the capture while it was being aimed; the snapshot then learns the
    // confirmed entry while that load still runs.
    shell.history.replace(vec![confirmed.clone()]);
    assert!(shell.superseded(Some(&aiming)));
    // A load that looked the capture up itself and found nothing is just as stale.
    assert!(shell.superseded(None));
    // The reload reads the current entry, so its result, error or not, is shown.
    assert!(!shell.superseded(Some(&confirmed)));
    // A capture the snapshot does not list has no newer entry to prefer.
    shell.history.replace(Vec::new());
    assert!(!shell.superseded(Some(&aiming)));
}

#[test]
fn a_silent_resident_delays_the_window_for_a_bounded_time_only() {
    use reuse::{Admission, Show};
    let mut shell = Shell::new(None, Ok(PathBuf::new()), Look::new(false));
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    assert_eq!(
        shell.admission_gate(Admission::Unanswered, at(0), true, false),
        Show::Defer
    );
    assert_eq!(
        shell.admission_gate(Admission::Unanswered, at(4_000), true, false),
        Show::Defer
    );
    // An answer in between starts the count again.
    assert_eq!(
        shell.admission_gate(Admission::Busy, at(4_500), true, false),
        Show::Defer
    );
    assert_eq!(
        shell.admission_gate(Admission::Unanswered, at(5_500), true, false),
        Show::Defer
    );
    assert_eq!(
        shell.admission_gate(Admission::Unanswered, at(10_400), true, false),
        Show::Defer
    );
    assert_eq!(
        shell.admission_gate(Admission::Unanswered, at(10_500), true, false),
        Show::Reveal
    );
    assert!(!shell.restart_notice);
    // A resident that says a capture is active is believed for as long as it says so.
    assert_eq!(
        shell.admission_gate(Admission::Busy, at(3_600_000), true, false),
        Show::Defer
    );
}

#[test]
fn a_resident_of_another_build_shows_the_window_with_the_restart_notice() {
    use reuse::{Admission, Show};
    let mut shell = Shell::new(None, Ok(PathBuf::new()), Look::new(false));
    let now = Instant::now();
    assert_eq!(
        shell.admission_gate(Admission::VersionMismatch, now, true, false),
        Show::Reveal
    );
    assert!(shell.restart_notice);
    // The notice stays for the life of the window.
    assert_eq!(
        shell.admission_gate(Admission::Admit, now, false, false),
        Show::Activate
    );
    assert!(shell.restart_notice);
}

fn editor_playing_sound(now: Instant) -> Shell {
    let mut shell = Shell::new(CaptureId::new(0, 0), Ok(PathBuf::new()), Look::new(false));
    let transport = &mut shell.transport;
    let heard = PreviewClock {
        started: now,
        pts: 450_000,
        lead: Duration::ZERO,
    };
    transport.clock = Some(PreviewClock {
        pts: 480_000,
        ..heard
    });
    transport.displayed = Some(Frame::test_picture(500_000));
    transport.duration = 1_000_000;
    transport.trim = Trim::new(transport.duration, None);
    transport.play = true;
    transport.next_tick = Some(now);
    let sound = Sound::detached();
    sound.play(heard, transport.kept());
    sound.publish_current(heard);
    transport.sound = Some(sound);
    let play = recording::Spot::Control(timeline::Control::Play);
    shell.held = Some((viewer::Hit::Time(play), (0., 0.)));
    shell
}

/// A window over a screenshot with an annotation that is not saved, behind Settings or the
/// Library.
fn editing_behind(directory: &crate::annotation::TestDirectory, cover: View) -> Shell {
    use crate::annotation::{Command, Tool};
    let mut viewer = recognise::tests::viewer(directory, 40, 30);
    viewer.edit.command(Command::Tool(Tool::Line));
    viewer.edit.press([2., 2.], 5.);
    viewer.edit.moved([30., 20.], false);
    viewer.edit.release();
    assert!(viewer.dirty());
    let mut shell = Shell::new(CaptureId::new(2, 0), Ok(PathBuf::new()), Look::new(false));
    shell.state = State::Screenshot(Box::new(viewer));
    self::cover(&mut shell, cover);
    shell
}

fn cover(shell: &mut Shell, view: View) {
    shell.settings.shown = view == View::Settings;
    shell.in_library = view == View::Library;
    assert_eq!(shell.view(), view);
}

const COVERS: [View; 2] = [View::Settings, View::Library];

fn screenshot(shell: &Shell) -> &viewer::Viewer {
    let State::Screenshot(viewer) = &shell.state else {
        panic!("no screenshot");
    };
    viewer
}

/// What the info bars say of the edits, which they do only over the screenshot.
fn said_of_edits(shell: &Shell) -> String {
    let notices = shell.wanted_notices();
    let mut saves = notices.iter().filter(|notice| notice.topic == Topic::Save);
    saves.next().map(Notice::words).unwrap_or_default()
}

fn told_to_close_again(shell: &Shell) -> bool {
    said_of_edits(shell).contains("Close again")
}

#[test]
fn a_close_from_settings_or_the_library_shows_why_the_window_stays() {
    for (i, over) in COVERS.into_iter().enumerate() {
        let directory = crate::annotation::TestDirectory::new(&format!("close-over-{i}"));
        let mut shell = editing_behind(&directory, over);
        assert!(!shell.annotations_not_saved(true, "conflict"));
        // Nobody is closing: the view stays.
        assert_eq!(shell.view(), over);
        assert!(!shell.may_close(Closer::User));
        assert!(told_to_close_again(&shell) && screenshot(&shell).dirty());
        assert!(shell.may_close(Closer::User));
        assert!(!screenshot(&shell).dirty());

        // The save that a close was waiting for fails.
        let directory = crate::annotation::TestDirectory::new(&format!("close-save-{i}"));
        let mut shell = editing_behind(&directory, over);
        shell.annotation_close = Some(Closer::User);
        assert!(shell.annotations_not_saved(false, "disk full"));
        assert!(told_to_close_again(&shell) && screenshot(&shell).dirty());

        // An export's reason is over the recording.
        let mut shell = editor_playing_sound(Instant::now());
        let id = CaptureId::new(2, 0);
        shell.id = Some(id);
        shell.history.replace(vec![mdcap_library::HistoryEntry {
            capture: mdcap_model::journal::Capture::new(id, 1, CaptureKind::Recording),
            directory: None,
            journal_uncertain: false,
            annotation_uncertain: false,
            stray_damage: false,
        }]);
        cover(&mut shell, over);
        shell.exporting = Some(Arc::new(AtomicBool::new(false)));
        assert!(!shell.allows_close());
        shell.close_failed();
        assert_eq!(shell.view(), View::Recording);
        let notices = shell.wanted_notices();
        assert!(notices.iter().any(|n| n.text.contains("can close when")));
    }
}

/// "Restart to update" from Settings with annotations that cannot be saved: whatever the
/// order, the user's own closes are two, and the first one says what the second does.
#[test]
fn the_updaters_close_is_neither_of_the_two_that_discard_edits() {
    // The edits are in conflict already.
    let directory = crate::annotation::TestDirectory::new("update-conflict");
    let mut shell = editing_behind(&directory, View::Settings);
    shell.annotations_not_saved(true, "conflict");
    assert!(!shell.may_close(Closer::Update));
    assert!(screenshot(&shell).dirty());
    assert!(said_of_edits(&shell).contains("mdcap stays open"));
    assert!(!told_to_close_again(&shell));
    assert!(!shell.may_close(Closer::User));
    assert!(told_to_close_again(&shell) && screenshot(&shell).dirty());
    // Asked again after the user was warned, it does not discard, and takes the warning
    // it writes over back.
    cover(&mut shell, View::Settings);
    assert!(!shell.may_close(Closer::Update));
    assert!(screenshot(&shell).dirty() && !told_to_close_again(&shell));
    assert!(!shell.may_close(Closer::User));
    assert!(told_to_close_again(&shell) && screenshot(&shell).dirty());
    assert!(shell.may_close(Closer::User));
    assert!(!screenshot(&shell).dirty());

    // The save it waits for fails, by a conflict or otherwise.
    for conflict in [false, true] {
        let directory = crate::annotation::TestDirectory::new("update-save");
        let mut shell = editing_behind(&directory, View::Settings);
        assert!(shell.may_close(Closer::Update));
        shell.annotation_close = Some(Closer::Update);
        shell.annotations_not_saved(conflict, "disk full");
        assert_eq!(shell.view(), View::Editor);
        assert!(screenshot(&shell).dirty());
        assert!(!said_of_edits(&shell).is_empty() && !told_to_close_again(&shell));
        // The user's first close: told, or the save is tried once more. Never discarded.
        assert_eq!(shell.may_close(Closer::User), !conflict);
        assert!(screenshot(&shell).dirty());
    }
    // Told by a failed save of their own close, the user still has both.
    let directory = crate::annotation::TestDirectory::new("update-armed");
    let mut shell = editing_behind(&directory, View::Settings);
    shell.annotation_close = Some(Closer::User);
    shell.annotations_not_saved(false, "disk full");
    assert!(shell.may_close(Closer::Update));
    assert!(screenshot(&shell).dirty() && !screenshot(&shell).discard_on_close);
}

#[test]
fn the_updaters_close_is_taken_back_when_it_fails_or_is_stopped() {
    let now = Instant::now();
    let mut shell = editor_playing_sound(now);
    shell.close_wanted(Closer::Update);
    shell.pause_for_close(now, false);
    assert!(shell.closing.requested && shell.closing.for_update);
    // The trim could not be saved: the window can be used again.
    shell.close_failed();
    assert!(!shell.closing.requested);

    shell.annotation_close = Some(Closer::Update);
    shell.close_wanted(Closer::Update);
    shell.pause_for_close(now, false);
    shell.update_withdrawn();
    assert!(!shell.closing.requested && shell.annotation_close.is_none());

    // The user's own close is not the updater's to take back, whoever asked first.
    for order in [
        [Closer::User, Closer::Update],
        [Closer::Update, Closer::User],
    ] {
        let mut shell = editor_playing_sound(now);
        for closer in order {
            shell.close_wanted(closer);
            shell.pause_for_close(now, false);
        }
        shell.annotation_close = Some(Closer::User);
        shell.update_withdrawn();
        shell.close_failed();
        assert!(shell.closing.requested, "{order:?}");
        assert_eq!(shell.annotation_close, Some(Closer::User));
    }
}

/// The bar for a newer release stands in every view and has the model's own button.
#[test]
fn a_newer_release_is_said_in_every_view_with_its_button() {
    let mut shell = Shell::new(None, Ok(PathBuf::new()), Look::new(false));
    let bar = |shell: &Shell| {
        let mut all = shell.wanted_notices().into_iter();
        all.find(|notice| notice.topic == Topic::Update)
    };
    assert_eq!(bar(&shell), None);
    shell.settings.updates.offer_fixture();
    for over in COVERS {
        cover(&mut shell, over);
        let notice = bar(&shell).unwrap();
        assert_eq!(notice.title, "mdcap 99.0.0 is ready");
        assert_eq!(notice.acts, [Act::Update]);
        assert_eq!(notice.acts[0].label(), "Restart to update");
        assert!(notice.closable);
    }
    // While it is on its way the bar has the way back, and stays.
    shell.settings.press_update();
    let notice = bar(&shell).unwrap();
    assert_eq!((notice.acts[0].label(), notice.closable), ("Stop", false));
}

#[test]
fn requesting_close_pauses_sound_immediately_and_keeps_the_heard_position() {
    let now = Instant::now();
    let mut shell = editor_playing_sound(now);
    shell.pause_for_close(now, false);
    assert!(shell.closing.requested);
    assert!(!shell.transport.play && shell.held.is_none());
    assert_eq!(shell.transport.position, 450_000);
    assert!(shell.transport.clock.is_none() && shell.transport.next_tick.is_none());
    let sound = shell.transport.sound.as_ref().unwrap();
    assert!(
        sound.is_current(2),
        "close should pause, leaving shutdown to final close"
    );
    assert!(sound.play_command().is_none());
    assert!(sound.clock().is_none());
}

#[test]
fn external_close_during_export_shows_feedback_without_cancelling() {
    let mut shell = editor_playing_sound(Instant::now());
    let cancel = Arc::new(AtomicBool::new(false));
    shell.exporting = Some(Arc::clone(&cancel));
    assert!(!shell.allows_close());
    assert!(!shell.closing.requested);
    assert!(!cancel.load(Ordering::Relaxed));
    let said = |shell: &Shell| shell.recording_notices();
    assert_eq!(said(&shell)[0].title, "Still exporting");
    shell.exporting = None;
    assert!(said(&shell).is_empty());
    assert!(shell.allows_close());
}

#[test]
fn sound_stays_paused_until_the_trim_close_gate_is_clear() {
    let now = Instant::now();
    let mut shell = editor_playing_sound(now);
    shell.save = SaveProgress {
        edit: 2,
        status: SaveStatus::Saving,
    };
    shell.pause_for_close(now, false);
    assert!(!shell.closing.can_close(&shell.save, false));
    assert!(!shell.save.acknowledge(1, &Ok(())));
    assert!(shell.save.acknowledge(2, &Ok(())));
    assert!(shell.closing.can_close(&shell.save, false));

    shell.save.status = SaveStatus::Conflict;
    assert!(
        !shell.closing.can_close(&shell.save, false),
        "trim still pending"
    );
    shell.pause_for_close(now, true);
    assert!(shell.closing.can_close(&shell.save, false));
    let sound = shell.transport.sound.as_ref().unwrap();
    assert!(sound.is_current(2) && sound.play_command().is_none());
    shell.retire_sound();
    assert!(shell.transport.sound.is_none());
}

#[test]
fn close_waits_for_both_latest_trim_and_export() {
    let mut closing = CloseProgress {
        requested: true,
        ..CloseProgress::default()
    };
    let mut save = SaveProgress {
        edit: 2,
        status: SaveStatus::Saving,
    };
    assert!(!save.acknowledge(1, &Ok(())));
    assert!(!closing.can_close(&save, true));
    assert!(
        !closing.can_close(&save, false),
        "export finished before save"
    );
    assert!(save.acknowledge(2, &Err(io::Error::other("disk error"))));
    assert!(
        !closing.can_close(&save, false),
        "export finished but save failed"
    );
    assert!(
        !closing.can_close(&save, true),
        "export still running and save failed"
    );

    closing.force_trim = true;
    assert!(
        !closing.can_close(&save, true),
        "forcing trim still waits for export"
    );
    assert!(closing.can_close(&save, false));
    closing.force_trim = false;
    save.status = SaveStatus::Saving;
    save.edit = 3;
    assert!(save.acknowledge(3, &Ok(())));
    assert!(
        !closing.can_close(&save, true),
        "save completed before export"
    );
    assert!(closing.can_close(&save, false));
}

#[test]
fn export_feedback_clears_with_the_trim_and_hides_no_other_trouble() {
    let mut shell = Shell::new(CaptureId::new(0, 0), Ok(PathBuf::new()), Look::new(false));
    let topics = |shell: &Shell| -> Vec<Topic> {
        let all = shell.recording_notices();
        all.iter().map(|notice| notice.topic).collect()
    };
    shell.exported = Some(Exported::Done(PathBuf::from("folder").join("clip.mp4")));
    shell.export_range = Some(Range { start: 0, end: 10 });
    let done = shell.recording_notices().remove(0);
    assert_eq!(
        (done.title.as_str(), done.text.as_str()),
        ("Exported", "clip.mp4")
    );
    assert_eq!(done.acts, [Act::ShowExport]);
    shell.save_error = Some("The disk is full.".into());
    shell.save.status = SaveStatus::Failed;
    shell.note = Some("note".into());
    shell.transport.sound_error = Some("no device".into());
    let all = [Topic::Trim, Topic::Export, Topic::Cuts, Topic::Sound];
    assert_eq!(topics(&shell), all);
    let trim = shell.recording_notices().remove(0);
    assert_eq!(trim.acts, [Act::SaveTrim]);
    assert!(trim.text.contains("Ctrl+Shift+W"));
    // A save that another window got in the way of cannot be tried again.
    shell.save.status = SaveStatus::Conflict;
    assert!(shell.recording_notices()[0].acts.is_empty());
    shell.clear_export_result();
    assert!(shell.exported.is_none() && shell.export_range.is_none());
    assert_eq!(topics(&shell), [Topic::Trim, Topic::Cuts, Topic::Sound]);
    shell.exported = Some(Exported::Failed("disk full".into()));
    let failed = shell.recording_notices();
    assert_eq!(failed[1].severity, Severity::Error);
    assert!(failed[1].acts.is_empty());
}

#[test]
fn the_state_words_say_what_the_recording_waits_for() {
    let mut shell = Shell::new(CaptureId::new(0, 0), Ok(PathBuf::new()), Look::new(false));
    assert_eq!(shell.recording_state(), "Opening\u{2026}");
    shell.state = State::Unfinished;
    assert_eq!(shell.recording_state(), "");
    assert_eq!(shell.recording_notices()[0].topic, Topic::Open);
    assert!(!shell.recording_notices()[0].closable);
    shell.save.status = SaveStatus::Saving;
    assert_eq!(shell.recording_state(), "");
    shell.closing.requested = true;
    assert_eq!(shell.recording_state(), "Saving\u{2026}");
    let cancel = Arc::new(AtomicBool::new(false));
    shell.exporting = Some(Arc::clone(&cancel));
    shell.export_progress = 62;
    assert_eq!(shell.recording_state(), "Exporting\u{2026} 62 %");
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(shell.recording_state(), "Cancelling\u{2026}");
}
#[test]
fn export_panic_becomes_completion_error() {
    let error = guarded_export::<()>(|| panic!("export panic")).unwrap_err();
    assert_eq!(error.to_string(), "Export worker failed");
}
use mdcap_model::journal::{self, CaptureKind, Record};
use std::fs;
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "mdcap-ui-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn add(&self, id: CaptureId, bytes: &[u8]) {
        self.add_kind(id, bytes, CaptureKind::Recording);
    }
    fn add_kind(&self, id: CaptureId, bytes: &[u8], kind: CaptureKind) {
        let dir = self.0.join("2026/12/10").join(format!("120000-{id}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("clip.mp4"), bytes).unwrap();
        let record = Record::Created {
            id,
            time_ms: id.time_ms(),
            kind,
            width: 1280,
            height: 720,
            app: String::new(),
            title: String::new(),
            taken: String::new(),
            extra: vec![],
        };
        use std::io::Write;
        let mut journal = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.0.join("journal.txt"))
            .unwrap();
        writeln!(journal, "{}", journal::encode(&record)).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn media_tool(name: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join(name))
        .find(|exe| exe.is_file());
    let bundled = Path::new("C:/Program Files/Shutter Encoder/app/Library").join(name);
    let mut command = std::process::Command::new(on_path.unwrap_or(bundled));
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    command
}

fn media_output(command: &mut std::process::Command) -> String {
    let out = command
        .output()
        .unwrap_or_else(|e| panic!("{command:?}: {e}"));
    assert!(
        out.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
#[ignore = "requires Windows Media Foundation and ffmpeg/ffprobe"]
fn preview_pts_match_ffprobe_for_ordinary_and_fragmented_clips() {
    use mdcap_media::decoder::{Backend, Factory};
    let mut backends = vec![None, Some(Backend::Software)];
    if Factory::new(mdcap_media::decoder::Stream::H264)
        .unwrap()
        .has_hardware_mft()
    {
        backends.push(Some(Backend::HardwareMft));
    } else {
        eprintln!("No dedicated H.264 hardware MFT enumerated");
    }
    let fixture = Fixture::new();
    let source = fixture.0.join("vfr-h264.mp4");
    media_output(
        media_tool("ffmpeg.exe")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=162x90:rate=12:duration=3",
                "-vf",
                r"select=not(eq(mod(n\,5)\,1))",
                "-fps_mode",
                "vfr",
                "-c:v",
                "libx264",
                "-g",
                "8",
                "-sc_threshold",
                "0",
                "-bf",
                "2",
                "-pix_fmt",
                "yuv420p",
                "-colorspace",
                "bt709",
                "-color_trc",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_range",
                "tv",
                "-chroma_sample_location",
                "left",
                "-use_editlist",
                "0",
                "-movflags",
                "+faststart+negative_cts_offsets",
            ])
            .arg(&source),
    );

    let bytes = fs::read(&source).unwrap();
    let mut movie = mdcap_mux::reader::read_index(&mut io::Cursor::new(&bytes)).unwrap();
    let video = movie.tracks.first_mut().unwrap();
    assert!(video.samples.iter().any(|s| !s.key));
    assert!(video.samples.iter().any(|s| s.cto != 0));
    // Use the recorder's top-left aperture on a real, inter-frame coded video.
    let entry = &mut video.entry;
    entry.extend_from_slice(&40u32.to_be_bytes());
    entry.extend_from_slice(b"clap");
    for field in [161u32, 1, 89, 1, u32::MAX, 2, u32::MAX, 2] {
        entry.extend_from_slice(&field.to_be_bytes());
    }
    let size = entry.len() as u32;
    entry[..4].copy_from_slice(&size.to_be_bytes());
    let ordinary = mdcap_mux::movie::progressive(&movie)
        .unwrap()
        .assemble(&bytes)
        .unwrap();
    // The first frame of the ordinary clip per backend, at 1:1 (the preview bounds
    // are the aperture itself), so the GPU video processor and the CPU converter can
    // be compared on colour alone.
    let mut firsts: Vec<(Backend, Vec<u8>)> = Vec::new();
    for (id, bytes, size, fragmented) in [
        (CaptureId::new(50, 0), ordinary.as_slice(), (161, 89), false),
        (
            CaptureId::new(51, 0),
            include_bytes!(
                "../../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4"
            )
            .as_slice(),
            (1280, 720),
            true,
        ),
    ] {
        fixture.add(id, bytes);
        let State::Ready(clip) = load(&fixture.0, id, Arc::new(AtomicBool::new(false))) else {
            panic!("fixture did not open");
        };
        assert_eq!(clip.fragmented.is_some(), fragmented);
        let reference: Vec<_> = media_output(
            media_tool("ffprobe.exe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "frame=best_effort_timestamp_time",
                    "-of",
                    "csv=p=0",
                ])
                .arg(&clip.path),
        )
        .lines()
        .filter_map(|line| {
            line.split(',')
                .next()?
                .parse::<f64>()
                .ok()
                .map(|s| (s * TICKS_PER_SECOND).round() as i64)
        })
        .collect();
        assert!(reference.len() >= 4);
        for &backend in &backends {
            let (send, recv) = std::sync::mpsc::channel();
            let worker = Worker::start_with_backend(
                clip.path.clone(),
                Arc::clone(&clip.movie),
                backend,
                move |reply| send.send(reply).unwrap(),
            )
            .unwrap();
            let at_size = |action, bounds| {
                worker.request(action, bounds);
                let reply = recv.recv_timeout(Duration::from_secs(15)).unwrap();
                assert!(worker.is_current(&reply));
                reply.result.unwrap()
            };
            let request = |action| at_size(action, size);
            let check = |frame: Frame, expected: i64| {
                assert!(
                    (frame.pts - expected).abs() <= 5,
                    "actual {}, expected {expected}",
                    frame.pts
                );
                assert_eq!((frame.picture.width, frame.picture.height), size);
                assert!(
                    frame
                        .picture
                        .pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|px| px[..3].iter().any(|&channel| channel > 32))
                );
            };
            let first = request(Action::Seek(0)).unwrap();
            if let Some(backend) = backend {
                assert_eq!(first.backend, backend);
            }
            use mdcap_media::decoder::PicturePath;
            match first.backend {
                Backend::Dxva => assert_eq!(first.path, PicturePath::VideoProcessor),
                Backend::Software => assert_eq!(first.path, PicturePath::Processor),
                Backend::HardwareMft => {}
            }
            eprintln!(
                "Media Foundation {:?} via {:?} for {size:?}",
                first.backend, first.path
            );
            if !fragmented {
                firsts.push((first.backend, first.picture.pixels.clone()));
            }
            let (w, h) = size;
            let mut bitmap = mdshared_text::bitmap::Bitmap::new(w + 4, h + 4);
            let mut gfx = mdshared_ui::gfx::Gfx::new();
            let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
            paint_picture(
                &mut painter,
                &Look::new(true),
                Rect::new(0., 0., (w + 4) as f32, h as f32),
                &first.picture,
            );
            let offset = (h / 2 * w + w / 2) as usize;
            let pixel = first.picture.pixels.as_chunks::<4>().0[offset];
            let offset = (h / 2 * (w + 4) + w / 2 + 2) as usize;
            assert_eq!(bitmap.pixels.as_chunks::<4>().0[offset], pixel);
            check(first, reference[0]);
            let resized = at_size(Action::Seek(0), (w / 2, h)).unwrap();
            assert!((resized.pts - reference[0]).abs() <= 5);
            assert_eq!(resized.picture.width, w / 2);
            assert!(resized.picture.height < h);
            for &expected in &reference[1..] {
                check(request(Action::Next).unwrap(), expected);
            }
            assert!(request(Action::Next).is_none());
            for i in [reference.len() - 2, 1, reference.len() / 2, 0] {
                let mid = (reference[i] + reference[i + 1]) / 2;
                check(request(Action::Seek(mid)).unwrap(), reference[i]);
                check(request(Action::Next).unwrap(), reference[i + 1]);
            }
            if !fragmented {
                request(Action::Seek(0)).unwrap();
                let ahead = reference[reference.len() / 2];
                worker.set_clock(Some((
                    PreviewClock {
                        started: Instant::now(),
                        pts: ahead,
                        lead: Duration::ZERO,
                    },
                    DEFAULT_REFRESH,
                )));
                let caught_up = request(Action::Next).unwrap();
                assert!(caught_up.skipped > 0);
                assert!(caught_up.pts >= ahead - 200_000);
                worker.set_clock(None);
            }
            eprintln!(
                "{} frames matched ffprobe for {size:?}, fragmented={fragmented}",
                reference.len()
            );
        }
        // Both paths converted the same first frame at 1:1 (the preview bounds are
        // the aperture), so ffmpeg's own BT.709 limited conversion is the
        // reference: neither path may carry a systematic shift, and both stay
        // close to it. The absolute part is looser than rounding because the video
        // processor's chroma filter differs from swscale's on hard colour edges.
        if !fragmented {
            let reference = media_tool("ffmpeg.exe")
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-i",
                    source.to_str().unwrap(),
                    "-frames:v",
                    "1",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgb24",
                    "-",
                ])
                .output()
                .unwrap()
                .stdout;
            // This ffmpeg build applies the container's clean aperture and rounds
            // the result to even sizes, so the 162 x 90 raster is taken whole from
            // the source before assembly and the aperture is cut here.
            let (raster, crop) = ((162usize, 90usize), (161usize, 89usize));
            assert_eq!(reference.len(), raster.0 * raster.1 * 3);
            for (backend, pixels) in &firsts {
                assert_eq!(pixels.len(), crop.0 * crop.1 * 4);
                let (mut abs, mut signed) = ([0f64; 3], [0f64; 3]);
                for y in 0..crop.1 {
                    for x in 0..crop.0 {
                        for (c, channel) in (0..3).enumerate() {
                            // The frame is BGRA, ffmpeg's reference is RGB.
                            let ours = f64::from(pixels[(y * crop.0 + x) * 4 + 2 - c]);
                            let theirs = f64::from(reference[(y * raster.0 + x) * 3 + c]);
                            abs[channel] += (ours - theirs).abs();
                            signed[channel] += ours - theirs;
                        }
                    }
                }
                let per = (crop.0 * crop.1) as f64;
                eprintln!(
                    "{backend:?} against ffmpeg, mean channel difference: abs [{:.2} {:.2} {:.2}], signed [{:.2} {:.2} {:.2}]",
                    abs[0] / per,
                    abs[1] / per,
                    abs[2] / per,
                    signed[0] / per,
                    signed[1] / per,
                    signed[2] / per
                );
                for c in 0..3 {
                    assert!(
                        signed[c].abs() / per <= 3.,
                        "{backend:?} carries a systematic shift of {:.2} levels on channel {c}",
                        signed[c].abs() / per
                    );
                    assert!(
                        abs[c] / per <= 15.,
                        "{backend:?} strays {:.2} levels from the reference on channel {c}",
                        abs[c] / per
                    );
                }
            }
        }
        firsts.clear();
        if !fragmented {
            use std::io::Write;
            let corrupt = fixture.0.join("corrupt-sample.mp4");
            fs::copy(&clip.path, &corrupt).unwrap();
            let offset = clip.movie.video().unwrap().samples[0].offset;
            let mut file = fs::OpenOptions::new().write(true).open(&corrupt).unwrap();
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.write_all(&[0xff; 4]).unwrap();
            drop(file);
            let (send, recv) = std::sync::mpsc::channel();
            let worker = Worker::start(corrupt, Arc::clone(&clip.movie), move |reply| {
                send.send(reply).unwrap();
            })
            .unwrap();
            let seek = |pts| {
                worker.request(Action::Seek(pts), size);
                recv.recv_timeout(Duration::from_secs(15)).unwrap().result
            };
            let backend = seek(clip.duration).unwrap().unwrap().backend;
            let recovered = seek(0).unwrap().unwrap();
            assert!(recovered.pts > reference[0]);
            assert_eq!(seek(clip.duration).unwrap().unwrap().backend, backend);
        }
    }
}
#[test]
fn late_refreshes_skip_queued_frames_without_moving_the_clock() {
    let start = Instant::now();
    let clock = PreviewClock {
        started: start,
        pts: 500_000,
        lead: Duration::ZERO,
    };
    let period = Duration::from_millis(16);
    let cadence = Cadence {
        monitor: Some((0, 0, 1280, 720)),
        phase: start,
        period,
        compositor: Some(period),
    };
    let mut queue = VecDeque::from([660_000, 820_000, 980_000]);
    let stalled = start + Duration::from_millis(51);
    assert_eq!(
        latest_due(&mut queue, clock.media_time_now(stalled), |pts| *pts),
        Some(980_000)
    );
    assert!(queue.is_empty());
    queue.extend([1_140_000, 1_300_000, 1_460_000]);
    // The first of these is due 14 ms after the stall: its tick is that picture's
    // own time (64 ms, a blank here), not one refresh after the late tick.
    let due = clock.due(1_140_000);
    assert_eq!(due, start + Duration::from_millis(64));
    let next = next_tick(stalled, cadence, due);
    assert_eq!(next, start + Duration::from_millis(64));
    assert_eq!(
        latest_due(&mut queue, clock.media_time_now(next), |pts| *pts),
        Some(1_140_000)
    );
    assert_eq!(queue.len(), 2);
}

fn grid(phase: Instant, period: Duration) -> Cadence {
    Cadence {
        monitor: Some((0, 0, 3440, 1440)),
        phase,
        period,
        compositor: Some(period),
    }
}

#[test]
fn present_ticks_wait_for_the_picture_and_land_on_a_vertical_blank() {
    let start = Instant::now();
    // 144 Hz blanks that do not share a phase with the pictures.
    let period = Duration::from_nanos(1_000_000_000 / 144);
    let cadence = grid(start + Duration::from_millis(3), period);
    let frame = Duration::from_nanos(1_000_000_000 / 60);
    for n in 0..240u32 {
        let due = start + frame * n;
        let tick = next_tick(start, cadence, due);
        assert!(tick >= due, "tick before picture {n}");
        assert!(tick - due < period, "tick {n} skipped a blank");
        assert_eq!((tick - cadence.phase).as_nanos() % period.as_nanos(), 0);
    }
    // A picture that is late already waits for the next blank rather than waking at once.
    let now = start + Duration::from_secs(10);
    let tick = next_tick(now, cadence, now - Duration::from_millis(50));
    assert!(tick >= now);
    assert!(tick - now < period);
    // One that is not due yet is not shown early, however near the blank is.
    let due = now + Duration::from_millis(20);
    assert!(next_tick(now, cadence, due) >= due);
}

#[test]
fn thirty_pictures_a_second_wake_thirty_times_on_a_144_hz_display() {
    let start = Instant::now();
    let period = Duration::from_nanos(1_000_000_000 / 144);
    let cadence = grid(start + Duration::from_millis(3), period);
    let frame = Duration::from_nanos(1_000_000_000 / 30);
    let (mut wakes, mut last) = (0, start);
    for n in 0..300u32 {
        let tick = next_tick(last, cadence, start + frame * n);
        if tick > last {
            wakes += 1;
            last = tick;
        }
    }
    assert!((300..=301).contains(&wakes), "{wakes} wakes in ten seconds");
    // And 144 pictures a second still get every blank.
    let (mut wakes, mut last) = (0, start);
    for n in 0..1440u32 {
        let tick = next_tick(last, cadence, start + period * n);
        if tick > last {
            wakes += 1;
            last = tick;
        }
    }
    assert!(
        (1439..=1440).contains(&wakes),
        "{wakes} wakes in ten seconds"
    );
}

#[test]
fn cadence_follows_the_monitor_and_the_display_mode() {
    let start = Instant::now();
    let period = Duration::from_nanos(6_944_445);
    let cadence = grid(start, period);
    assert!(!cadence.stale(Some((0, 0, 3440, 1440)), Some(period)));
    // The window moved to another monitor, or the desktop was rearranged.
    assert!(cadence.stale(Some((3440, 0, 1920, 1080)), Some(period)));
    assert!(cadence.stale(None, Some(period)));
    // The same monitor changed its refresh rate.
    assert!(cadence.stale(Some((0, 0, 3440, 1440)), Some(DEFAULT_REFRESH)));
    assert!(cadence.stale(Some((0, 0, 3440, 1440)), None));
}

#[test]
fn composition_grid_trusts_the_compositor_only_on_the_monitors_rate() {
    let start = Instant::now();
    let period = Duration::from_nanos(6_944_445);
    let blank = start + Duration::from_millis(3);
    // Agrees with the monitor within half a millisecond: its phase is used.
    assert_eq!(
        composition_grid(
            start,
            Some(period + Duration::from_micros(400)),
            Some((blank, period))
        ),
        (blank, period)
    );
    // The compositor times another monitor: the monitor's rate, counted from now.
    let slow = Duration::from_nanos(16_666_667);
    assert_eq!(
        composition_grid(start, Some(slow), Some((blank, period))),
        (start, slow)
    );
    // No monitor and no compositor.
    assert_eq!(
        composition_grid(start, None, None),
        (start, DEFAULT_REFRESH)
    );
    assert_eq!(
        composition_grid(start, None, Some((blank, Duration::ZERO))),
        (start, DEFAULT_REFRESH)
    );
    // No monitor: the compositor's own grid.
    assert_eq!(
        composition_grid(start, None, Some((blank, period))),
        (blank, period)
    );
}

#[test]
fn the_sound_device_drives_the_clock_and_the_silent_clock_takes_over_without_it() {
    let start = Instant::now();
    let ms = Duration::from_millis;
    let silent = PreviewClock {
        started: start,
        pts: 1_000_000,
        lead: Duration::ZERO,
    };
    // No sound track: the clock is R22's, untouched, with no lead.
    let mut transport = Transport {
        clock: Some(silent),
        ..Transport::default()
    };
    transport.sync_clock(start + ms(5));
    assert_eq!(transport.clock, Some(silent));
    assert_eq!(transport.clock.unwrap().due(1_160_000), start + ms(16));

    // With sound, a play holds its first picture until the device's first reading,
    // leading by two refreshes until a present is measured. The kept range goes with
    // the play.
    let held = PreviewClock {
        started: start + HOLD,
        ..silent
    };
    let mut transport = Transport {
        clock: Some(held),
        waiting_for_sound: true,
        sound: Some(Sound::detached()),
        duration: 100_000_000,
        ..Transport::default()
    };
    let kept = Range {
        start: 0,
        end: 100_000_000,
    };
    let sound = transport.sound.as_ref().unwrap();
    sound.play(held, kept);
    assert_eq!(sound.kept_range(), Some(kept));
    transport.sync_clock(start + ms(40));
    let lead = 2 * DEFAULT_REFRESH;
    assert_eq!(transport.clock, Some(PreviewClock { lead, ..held }));
    assert_eq!(transport.media_time_now(start + ms(100)), 1_000_000);

    // The device's first sound was heard 30 ms after play: from then on its clock is
    // the master, taken as it is.
    let device = PreviewClock {
        started: start + ms(30),
        pts: 1_000_000,
        lead: Duration::ZERO,
    };
    transport.sound.as_ref().unwrap().publish_current(device);
    transport.sync_clock(start + ms(40));
    assert_eq!(
        transport.clock,
        Some(PreviewClock {
            started: start + ms(40),
            pts: 1_100_000,
            lead
        })
    );
    assert_eq!(transport.media_time_now(start + ms(130)), 2_000_000);
    // A coarse reading 2 ms off moves nothing.
    let followed = transport.clock;
    transport
        .sound
        .as_ref()
        .unwrap()
        .publish_current(PreviewClock {
            started: start + ms(50),
            pts: 1_220_000,
            lead: Duration::ZERO,
        });
    transport.sync_clock(start + ms(60));
    assert_eq!(transport.clock, followed);

    // The device fails and publishes no more: the last reading runs on as the silent
    // clock, so the picture neither jumps nor stops.
    transport.sync_clock(start + ms(1030));
    assert_eq!(transport.media_time_now(start + ms(1030)), 11_000_000);

    // A pause or seek starts a new generation: the old device reading is not taken
    // for the new play, which holds on its own.
    let sound = transport.sound.as_ref().unwrap();
    sound.pause(true);
    let resumed = PreviewClock {
        started: start + ms(2000) + HOLD,
        pts: 5_000_000,
        lead,
    };
    transport.clock = Some(resumed);
    sound.play(resumed, kept);
    transport.sync_clock(start + ms(2010));
    assert_eq!(transport.clock, Some(resumed));

    // A measured lead replaces the estimate.
    transport.lead = Some(ms(25));
    transport.sync_clock(start + ms(2010));
    assert_eq!(transport.clock.unwrap().lead, ms(25));
}

#[test]
fn pause_saves_heard_time_during_a_held_picture_and_preserves_a_seek() {
    let now = Instant::now();
    let position = PreviewClock {
        started: now,
        pts: 7_500_000,
        lead: 2 * DEFAULT_REFRESH,
    };
    let mut transport = Transport {
        clock: Some(PreviewClock {
            pts: 8_000_000,
            ..position
        }),
        position: 0, // The static picture began at zero.
        sound: Some(Sound::detached()),
        duration: 10_000_000,
        trim: Trim::new(10_000_000, None),
        ..Default::default()
    };
    let sound = transport.sound.as_ref().unwrap();
    sound.play(position, transport.kept());
    sound.publish_current(position);
    assert_eq!(transport.pause_position(now), 7_500_000);
    transport.seeking = true;
    transport.pending_seek = Some(9_000_000);
    assert_eq!(transport.pause_position(now), 9_000_000);
}

#[test]
fn each_device_reading_corrects_once_even_during_a_correction_hold() {
    let now = Instant::now();
    let clock = PreviewClock {
        started: now,
        pts: 1_000_000,
        lead: 2 * DEFAULT_REFRESH,
    };
    let mut transport = Transport {
        clock: Some(clock),
        sound: Some(Sound::detached()),
        ..Default::default()
    };
    let behind = PreviewClock {
        pts: 900_000,
        ..clock
    };
    transport.sound.as_ref().unwrap().publish_current(behind);
    transport.sync_clock(now);
    let corrected = transport.clock.unwrap();
    assert_eq!(corrected.started, now + Duration::from_micros(2500));
    transport.sync_clock(now + Duration::from_millis(1));
    assert_eq!(transport.clock, Some(corrected));
    let later = now + Duration::from_millis(1);
    transport
        .sound
        .as_ref()
        .unwrap()
        .publish_current(PreviewClock {
            started: later,
            pts: 905_000,
            ..behind
        });
    transport.sync_clock(later);
    let next = transport.clock.unwrap();
    assert_eq!(next.started, later + Duration::from_micros(2375));
    assert_eq!(next.pts, corrected.pts);
}

#[test]
fn silent_presentation_uses_the_unshifted_vblank() {
    let now = Instant::now();
    let cadence = grid(now, DEFAULT_REFRESH);
    let due = now + Duration::from_millis(20);
    let mut transport = Transport {
        cadence: Some(cadence),
        ..Default::default()
    };
    assert_eq!(
        next_tick(now, cadence, due - transport.half_refresh()),
        now + 2 * DEFAULT_REFRESH
    );
    transport.sound = Some(Sound::detached());
    assert_eq!(
        next_tick(now, cadence, due - transport.half_refresh()),
        now + DEFAULT_REFRESH
    );
}

#[test]
fn playing_scrubs_stay_inside_the_kept_range() {
    let mut transport = Transport {
        duration: 1_000_000,
        trim: Trim::new(
            1_000_000,
            Some(Range {
                start: 200_000,
                end: 700_000,
            }),
        ),
        play: true,
        ..Default::default()
    };
    assert_eq!(transport.seek_target(850_000), 699_999);
    assert_eq!(transport.seek_target(0), 200_000);
    transport.play = false;
    assert_eq!(transport.seek_target(850_000), 850_000);
}

#[test]
fn a_live_in_point_ahead_of_the_sound_reprimes_without_a_picture_seek() {
    let now = Instant::now();
    let picture = PreviewClock {
        started: now,
        pts: 1_600_000,
        lead: 2 * DEFAULT_REFRESH,
    };
    let heard = PreviewClock {
        pts: 1_350_000,
        lead: Duration::ZERO,
        ..picture
    };
    let mut transport = Transport {
        play: true,
        position: picture.pts,
        clock: Some(picture),
        sound: Some(Sound::detached()),
        last_device: Some(heard),
        trim: Trim::new(4_000_000, None),
        duration: 4_000_000,
        ..Default::default()
    };
    let sound = transport.sound.as_ref().unwrap();
    sound.play(picture, transport.kept());
    sound.publish_current(heard);
    assert!(transport.trim.set_in(picture.pts));
    let kept = transport.kept();
    assert!(heard.pts < kept.start);
    assert!(matches!(
        transport.edit_playback(now),
        EditPlayback::Schedule
    ));
    let sound = transport.sound.as_ref().unwrap();
    assert_eq!(
        sound.play_command(),
        Some((
            PreviewClock {
                pts: heard.pts,
                ..picture
            },
            kept
        ))
    );
    assert!(sound.is_current(2));
    assert!(transport.play && !transport.seeking);
    assert_eq!(transport.clock, Some(picture));
    assert_eq!(transport.last_device, None);
}

#[test]
fn a_live_cut_far_ahead_of_or_around_the_sound_seeks_to_what_is_kept() {
    let now = Instant::now();
    let heard = PreviewClock {
        started: now,
        pts: 5_000_000,
        lead: Duration::ZERO,
    };
    let playing = |trim: Trim| {
        let transport = Transport {
            play: true,
            position: heard.pts,
            clock: Some(heard),
            sound: Some(Sound::detached()),
            last_device: Some(heard),
            trim,
            duration: 100_000_000,
            ..Default::default()
        };
        let sound = transport.sound.as_ref().unwrap();
        sound.play(heard, transport.kept());
        sound.publish_current(heard);
        transport
    };
    // The start up to 60 s is cut while 0.5 s is playing.
    let mut transport = playing(Trim::new(100_000_000, None));
    assert!(transport.trim.cut(Range {
        start: 0,
        end: 60_000_000
    }));
    assert!(matches!(
        transport.edit_playback(now),
        EditPlayback::Seek(60_000_000)
    ));
    // The piece that is playing is cut.
    let mut transport = playing(Trim::new(100_000_000, None));
    assert!(transport.trim.cut(Range {
        start: 1_000_000,
        end: 20_000_000
    }));
    assert!(matches!(
        transport.edit_playback(now),
        EditPlayback::Seek(20_000_000)
    ));
}

#[test]
fn a_live_out_point_at_heard_time_stops_without_starting_another_run() {
    let now = Instant::now();
    let heard = PreviewClock {
        started: now,
        pts: 2_000_000,
        lead: Duration::ZERO,
    };
    let mut transport = Transport {
        play: true,
        position: 1_900_000,
        clock: Some(heard),
        sound: Some(Sound::detached()),
        trim: Trim::new(4_000_000, None),
        duration: 4_000_000,
        ..Default::default()
    };
    let sound = transport.sound.as_ref().unwrap();
    sound.play(heard, transport.kept());
    sound.publish_current(heard);
    assert!(transport.trim.set_out(heard.pts));
    assert!(matches!(transport.edit_playback(now), EditPlayback::Stop));
    assert!(!transport.play);
    assert_eq!(transport.position, heard.pts);
    assert!(transport.sound.as_ref().unwrap().is_current(1));
}

#[test]
fn an_edit_outside_a_silent_playback_position_seeks_to_the_in_point() {
    let now = Instant::now();
    let mut transport = Transport {
        play: true,
        position: 1_000_000,
        trim: Trim::new(
            4_000_000,
            Some(Range {
                start: 2_000_000,
                end: 3_000_000,
            }),
        ),
        ..Default::default()
    };
    assert!(matches!(
        transport.edit_playback(now),
        EditPlayback::Seek(2_000_000)
    ));
    transport.position = 2_500_000;
    assert!(matches!(
        transport.edit_playback(now),
        EditPlayback::Schedule
    ));
}

#[test]
fn sound_status_is_visible_and_an_old_generation_cannot_clear_it() {
    let mut transport = Transport {
        sound: Some(Sound::detached()),
        ..Default::default()
    };
    let sound = transport.sound.as_ref().unwrap();
    let clock = PreviewClock {
        started: Instant::now(),
        pts: 0,
        lead: Duration::ZERO,
    };
    sound.play(clock, transport.kept());
    assert!(transport.sound_status(Some(1), Err("Endpoint disconnected".into())));
    assert!(
        transport
            .sound_error
            .as_ref()
            .unwrap()
            .contains("Endpoint disconnected")
    );
    transport.sound.as_ref().unwrap().pause(false);
    assert!(!transport.sound_status(Some(1), Ok(())));
    assert!(transport.sound_error.is_some());
    transport
        .sound
        .as_ref()
        .unwrap()
        .play(clock, transport.kept());
    assert!(transport.sound_status(Some(3), Ok(())));
    assert!(transport.sound_error.is_none());
}

#[test]
fn the_lead_is_measured_from_the_refresh_to_the_blank_after_the_compositor_takes_it() {
    let start = Instant::now();
    let ms = Duration::from_millis;
    let cadence = grid(start, ms(16));
    // Drawn at 1 ms, presented by 5 ms: taken at the 16 ms blank, seen at 32 ms.
    assert_eq!(
        measure_lead(None, cadence, start + ms(1), start + ms(5)),
        ms(31)
    );
    // Later readings move it a quarter of the way.
    assert_eq!(
        measure_lead(Some(ms(31)), cadence, start + ms(17), start + ms(21)),
        ms(31)
    );
    assert_eq!(
        measure_lead(Some(ms(31)), cadence, start + ms(1), start + ms(17)),
        ms(35)
    );
    // A stalled present is capped.
    assert_eq!(
        measure_lead(None, cadence, start, start + ms(500)),
        MAX_LEAD
    );
}

/// Click onsets (recording time) in what one run of the sound worker wrote: the first
/// loud frame after at least 10 ms of quiet.
fn click_onsets(written: &[sound::Written], run: u64, rate: u32) -> Vec<i64> {
    let mut onsets = Vec::new();
    let mut quiet = u64::MAX / 2;
    for chunk in written.iter().filter(|w| w.run == run) {
        for (i, frame) in chunk.samples.as_chunks::<2>().0.iter().enumerate() {
            if frame[0].abs() > 0.3 {
                if quiet >= u64::from(rate) / 100 {
                    let at = chunk.first + i as u64;
                    onsets.push(chunk.start + mdcap_mux::movie::to_100ns(at, rate));
                }
                quiet = 0;
            } else {
                quiet += 1;
            }
        }
    }
    onsets
}

#[test]
#[ignore = "opens the real editor and captures default-endpoint audio; needs a desktop and ffmpeg"]
fn flash_and_click_play_in_step_and_a_seek_leaves_no_stale_sound() {
    let mut cargo = std::process::Command::new(env!("CARGO"));
    cargo.args(["test", "--locked"]);
    if !cfg!(debug_assertions) {
        cargo.arg("--release");
    }
    let status = cargo
        .args(["--test", "preview_sound_live", "--", "--run-live-r24"])
        .status()
        .unwrap();
    assert!(status.success(), "live preview test exited with {status}");
}

#[derive(Default)]
struct LiveRun {
    flashes: Vec<(i64, Instant)>,
    clocks: Vec<PreviewClock>,
}

#[derive(Default)]
struct LiveResult {
    runs: [LiveRun; 2],
    written: Vec<sound::Written>,
    completed: bool,
}

struct LiveEditor {
    shell: Shell,
    run: usize,
    result: Arc<std::sync::Mutex<LiveResult>>,
}

impl LiveEditor {
    fn reading(&self) {
        if let Some(device) = self.shell.transport.sound.as_ref().and_then(Sound::clock) {
            let mut result = self.result.lock().unwrap();
            let clocks = &mut result.runs[self.run].clocks;
            if clocks.last() != Some(&device) {
                clocks.push(device);
            }
        }
    }
}

impl App for LiveEditor {
    type Message = Msg;

    fn start(&mut self, cx: &mut Cx<'_, Msg>) {
        self.shell.start(cx);
        cx.timer_at("test deadline", cx.now() + Duration::from_secs(12));
    }

    fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        self.shell.event(cx, event);
    }

    fn message(&mut self, cx: &mut Cx<'_, Msg>, message: Msg) {
        self.shell.message(cx, message);
        self.reading();
    }

    fn draw(&mut self, cx: &mut Cx<'_, Msg>, painter: &mut Painter, damage: Rect) {
        self.shell.draw(cx, painter, damage);
    }

    fn presented(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) {
        self.shell.presented(cx, report);
        if !report.ok || !report.on_screen {
            return;
        }
        let transport = &mut self.shell.transport;
        let Some(frame) = &transport.displayed else {
            return;
        };
        if !transport.play {
            transport.toggle(cx);
            return;
        }
        let Some(cadence) = transport.cadence else {
            return;
        };
        let (w, h) = (frame.picture.width, frame.picture.height);
        let white = frame.picture.pixels.as_chunks::<4>().0[(h / 2 * w + w / 2) as usize][1] > 200;
        if white && !report.repeat {
            let shown = cadence.vblank(report.at) + cadence.period;
            let mut result = self.result.lock().unwrap();
            let flashes = &mut result.runs[self.run].flashes;
            if flashes.last().is_none_or(|&(pts, _)| pts != frame.pts) {
                flashes.push((frame.pts, shown));
                if flashes.len() == 2 {
                    cx.timer_at("test advance", shown + Duration::from_millis(70));
                }
            }
        }
        self.reading();
    }

    fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        match name {
            "test advance" if self.run == 0 => {
                assert!(self.shell.transport.play);
                self.run = 1;
                self.shell.transport.seek_latest(cx, 22_000_000);
            }
            "test advance" | "test deadline" => {
                let mut result = self.result.lock().unwrap();
                if let Some(sound) = &self.shell.transport.sound {
                    result.written = sound.written();
                }
                result.completed = name == "test advance";
                self.shell.close(cx);
            }
            _ => {
                self.shell.timer_fired(cx, name);
                self.reading();
            }
        }
    }
}

/// A device publication is a running correlation. Unlike a preview hold, it can
/// be evaluated in both directions around its timestamp.
fn device_time_at(device: PreviewClock, pts: i64) -> Instant {
    let delta = pts - device.pts;
    let span = Duration::from_nanos(delta.unsigned_abs() * 100);
    if delta < 0 {
        device.started - span
    } else {
        device.started + span
    }
}

fn elapsed_ms(shown: Instant, heard: Instant) -> f64 {
    if shown >= heard {
        shown.duration_since(heard).as_secs_f64() * 1000.0
    } else {
        -heard.duration_since(shown).as_secs_f64() * 1000.0
    }
}

fn check_loopback_offsets(offsets: &[f64]) -> Result<(), String> {
    if offsets.iter().any(|offset| !(0.0..=25.0).contains(offset)) {
        return Err(format!(
            "loopback minus render click times {offsets:.2?} ms outside 0–25 ms"
        ));
    }
    let min = offsets.iter().copied().fold(f64::INFINITY, f64::min);
    let max = offsets.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if max - min > 3.0 {
        return Err(format!(
            "endpoint loopback timing spread {:.2} ms",
            max - min
        ));
    }
    Ok(())
}

#[test]
fn loopback_check_rejects_absolute_offsets_and_spread_across_the_seek() {
    assert!(check_loopback_offsets(&[16.31, 16.31, 16.98, 16.98]).is_ok());
    assert!(check_loopback_offsets(&[0.0, 3.0]).is_ok());
    assert!(check_loopback_offsets(&[22.0, 25.0]).is_ok());
    assert!(check_loopback_offsets(&[-0.01, 0.0]).is_err());
    assert!(check_loopback_offsets(&[25.01, 25.01]).is_err());
    assert!(check_loopback_offsets(&[50.0; 4]).is_err());
    assert!(check_loopback_offsets(&[16.0, 14.0, 18.0, 16.0]).is_err());
}

/// Locate the fixture's two-tone bursts in the system mix. An amplitude threshold
/// alone also counts notifications and any other audio the desktop plays.
fn loopback_clicks(entries: Vec<mdcap_audio::Entry>, rate: u32) -> Vec<Instant> {
    let clock = mdcap_capture::Clock::new().unwrap();
    let before = Instant::now();
    let qpc = clock.hundred_ns(0, clock.now());
    let anchor = before + before.elapsed() / 2;
    let mut mix = Vec::new();
    for entry in entries {
        if let mdcap_audio::Entry::Packet(packet) = entry {
            for (i, &[left, right]) in packet.samples.as_chunks::<2>().0.iter().enumerate() {
                let time = packet
                    .qpc
                    .map(|start| start + i as u64 * 10_000_000 / u64::from(rate));
                mix.push(((left + right) / 2.0, time));
            }
        }
    }
    let width = (rate / 500) as usize;
    let template: Vec<_> = (0..width)
        .map(|i| {
            let phase = std::f32::consts::TAU * i as f32 / rate as f32;
            let (s1, c1) = (phase * 4700.).sin_cos();
            let (s2, c2) = (phase * 6100.).sin_cos();
            [s1, c1, s2, c2]
        })
        .collect();
    let threshold = (width as f32 * 0.10).powi(2);
    let mut clicks = Vec::new();
    let mut next = 0;
    for (first, window) in mix.windows(width).enumerate().step_by((width / 6).max(1)) {
        if first < next {
            continue;
        }
        let mut sums = [0.; 4];
        for (&(sample, _), coefficients) in window.iter().zip(&template) {
            for (sum, coefficient) in sums.iter_mut().zip(coefficients) {
                *sum += sample * coefficient;
            }
        }
        let [s1, c1, s2, c2] = sums;
        if s1 * s1 + c1 * c1 > threshold && s2 * s2 + c2 * c2 > threshold {
            let ticks = window[width / 2]
                .1
                .expect("the loopback click needs a timestamp");
            let span = Duration::from_nanos(ticks.abs_diff(qpc) * 100);
            clicks.push(if ticks < qpc {
                anchor - span
            } else {
                anchor + span
            });
            next = first + (rate / 100) as usize;
        }
    }
    clicks
}

#[test]
fn a_device_clock_can_date_a_click_before_its_reading() {
    let now = Instant::now();
    let device = PreviewClock {
        started: now,
        pts: 1_000_000,
        lead: Duration::ZERO,
    };
    assert_eq!(
        device_time_at(device, 850_000),
        now - Duration::from_millis(15)
    );
}

#[allow(dead_code)] // Main-thread entry for the harnessless test binary.
pub(crate) fn run_flash_click() {
    use mdcap_audio::{Loopback, Source};
    let fixture = Fixture::new();
    let path = fixture.0.join("flash-click.mp4");
    // One white frame and one 6 ms two-tone click at 0.5 s into every second. Without an edit
    // list ffmpeg moves both streams by the encoder's 1024-sample priming.
    media_output(
        media_tool("ffmpeg.exe")
            .args([
                "-v", "error", "-y",
                "-f", "lavfi", "-i",
                r"color=c=black:s=160x90:r=60:d=4,drawbox=x=0:y=0:w=iw:h=ih:color=white:t=fill:enable='between(mod(t\,1)\,0.5\,0.51)'",
                "-f", "lavfi", "-i",
                r"aevalsrc='if(between(mod(t\,1)\,0.5\,0.506)\,0.44*(sin(2*PI*4700*t)+sin(2*PI*6100*t))\,0)':s=48000:d=4",
                "-c:v", "libx264", "-g", "30", "-bf", "0", "-pix_fmt", "yuv420p",
                "-c:a", "aac", "-b:a", "128k", "-use_editlist", "0",
            ])
            .arg(&path),
    );
    let id = CaptureId::new(1, 0);
    fixture.add(id, &fs::read(&path).unwrap());
    let result = Arc::new(std::sync::Mutex::new(LiveResult::default()));
    let app = LiveEditor {
        shell: Shell::new(id, Ok(fixture.0.clone()), Look::new(false)),
        run: 0,
        result: Arc::clone(&result),
    };
    let output = Loopback::start(Source::System).unwrap().unwrap();
    let ring = output.ring();
    let rate = output.sample_rate();
    host::run(
        Config::new("mdcap preview sync test")
            .size(640., 480.)
            .dark(false),
        app,
    )
    .unwrap();
    finish_sound_shutdown();
    let counters = output.stop().unwrap();
    assert_eq!(counters.dropped_frames, 0);
    let result = result.lock().unwrap();
    let mut render_offsets = Vec::new();
    let ms = |d: i64| d as f64 / 10_000.0;
    for (i, run) in result.runs.iter().enumerate() {
        let n = i as u64 + 1;
        let clicks = click_onsets(&result.written, n, 48_000);
        eprintln!(
            "run {n}: {} submitted clicks, {} presented flashes, {} clock readings",
            clicks.len(),
            run.flashes.len(),
            run.clocks.len()
        );
        assert_eq!(
            run.flashes.len(),
            2,
            "two flashed pictures reached the window"
        );
        assert_eq!(
            clicks.len(),
            run.flashes.len(),
            "one submitted click per flash"
        );
        for (&click, &(flash, shown)) in clicks.iter().zip(&run.flashes) {
            assert!(
                (click - flash).abs() <= 10_000,
                "content offset {} ms",
                ms(click - flash)
            );
            let device = *run
                .clocks
                .iter()
                .min_by_key(|c| c.pts.abs_diff(click))
                .expect("the device clock never took over");
            render_offsets.push(elapsed_ms(shown, device_time_at(device, click)));
        }
    }
    assert!(result.completed, "the editor hit the test deadline");
    let second = result.written.iter().find(|write| write.run == 2).unwrap();
    assert_eq!(
        second.queued_before,
        Some(0),
        "stale PCM was queued after the seek"
    );
    assert_eq!(second.start, 22_000_000);
    assert!(
        result
            .written
            .iter()
            .skip_while(|write| write.run != 2)
            .all(|write| write.run == 2 && write.start == second.start)
    );

    // Check the output independently of the submitted-PCM instrumentation.
    let actual_clicks = loopback_clicks(ring.take(), rate);
    assert_eq!(
        actual_clicks.len(),
        4,
        "the endpoint should play exactly four clicks across the seek"
    );
    let loopback_offsets: Vec<_> = result
        .runs
        .iter()
        .flat_map(|run| &run.flashes)
        .zip(actual_clicks)
        .map(|(&(_, shown), heard)| elapsed_ms(shown, heard))
        .collect();
    // The endpoint tap supplies an independent timestamp. Check both its absolute
    // offset from the render clock and the spread across playback and the seek.
    let tap_offsets: Vec<_> = render_offsets
        .iter()
        .zip(&loopback_offsets)
        .map(|(render, tap)| render - tap)
        .collect();
    let worst_render = render_offsets.iter().map(|o| o.abs()).fold(0f64, f64::max);
    eprintln!(
        "A/V offsets (ms): render clock {render_offsets:.2?}, endpoint loopback {loopback_offsets:.2?}; \
         loopback minus render click times {tap_offsets:.2?}"
    );
    eprintln!("Seek check: zero queued PCM on restart and no extra click in endpoint loopback");
    assert!(
        worst_render <= 20.0,
        "render-clock A/V offset {worst_render:.2} ms"
    );
    check_loopback_offsets(&tap_offsets).unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn a_drag_keeps_only_its_latest_target_until_the_seek_has_answered() {
    let mut transport = Transport {
        seeking: true,
        ..Transport::default()
    };
    transport.pending_seek = Some(1_000_000);
    // Pointer moves during the drag keep the last one only.
    transport.pending_seek = Some(2_000_000);
    // The in-flight seek is answered: its picture is shown and the target goes out.
    assert_eq!(transport.answered(), Some(2_000_000));
    assert!(!transport.seeking);
    assert_eq!(transport.answered(), None);
    // Released with nothing held back: the clock simply resumes.
    transport.seeking = true;
    assert_eq!(transport.answered(), None);
    assert!(!transport.seeking);
}

#[test]
#[ignore = "release timing uses the Windows decoder and ffmpeg"]
fn measure_3440x1440_preview_playback() {
    use mdcap_media::decoder::PicturePath;
    let fixture = Fixture::new();
    let path = fixture.0.join("wide-60.mp4");
    media_output(
        media_tool("ffmpeg.exe")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=3440x1440:rate=60:duration=6",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "24",
                "-g",
                "60",
                "-bf",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-colorspace",
                "bt709",
                "-color_range",
                "tv",
                "-chroma_sample_location",
                "left",
                "-movflags",
                "+faststart",
            ])
            .arg(&path),
    );
    let (movie, _) = read_movie(&mut File::open(&path).unwrap()).unwrap();
    let video = movie.video().unwrap();
    assert_eq!(video.samples.len(), 360);
    let duration = video.presentation_end_100ns();
    let (send, recv) = std::sync::mpsc::channel();
    let worker = Worker::start(path, Arc::new(movie), move |reply| {
        let _ = send.send(reply);
    })
    .unwrap();
    let bounds = (1920, 1080);
    worker.request(Action::Seek(0), bounds);
    let first = recv
        .recv_timeout(Duration::from_secs(15))
        .unwrap()
        .result
        .unwrap()
        .unwrap();
    let image_size = (first.picture.width, first.picture.height);
    let backend = first.backend;
    let mut video_processor = usize::from(first.path == PicturePath::VideoProcessor);
    let mut bitmap = mdshared_text::bitmap::Bitmap::new(bounds.0, bounds.1);
    let mut gfx = mdshared_ui::gfx::Gfx::new();
    let viewport = Rect::new(0., 0., bounds.0 as f32, bounds.1 as f32);
    let mut draw = |frame: &Frame| {
        let start = Instant::now();
        let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
        paint_picture(&mut painter, &Look::new(true), viewport, &frame.picture);
        std::hint::black_box(&bitmap.pixels);
        start.elapsed()
    };
    let mut convert = vec![first.conversion];
    let mut paint = vec![draw(&first)];
    let mut combined = vec![convert[0] + paint[0]];
    let mut lag = vec![0];
    let mut skipped = 0;
    let mut displayed = first.pts;
    let mut queue: VecDeque<Frame> = VecDeque::new();
    let (mut ended, mut outstanding) = (false, 0usize);
    // The editor runs the worker ahead on credits (see `Transport::refill`); the
    // measurement replays that, not one request per frame.
    outstanding += worker.prefetch(QUEUE_DEPTH);
    let clock = PreviewClock {
        started: Instant::now(),
        pts: first.pts,
        lead: Duration::ZERO,
    };
    worker.set_clock(Some((clock, DEFAULT_REFRESH)));
    let mut tick = clock.started + DEFAULT_REFRESH;
    let elapsed = loop {
        let now = Instant::now();
        if now >= tick {
            let wanted = clock.media_time_now(now);
            if let Some(frame) = latest_due(&mut queue, wanted, |f| f.pts) {
                displayed = frame.pts;
                lag.push(wanted - displayed);
                let paint_time = draw(&frame);
                paint.push(paint_time);
                combined.push(frame.conversion + paint_time);
                video_processor += usize::from(frame.path == PicturePath::VideoProcessor);
            }
            if wanted >= duration {
                break now.duration_since(clock.started);
            }
            tick += DEFAULT_REFRESH;
        }
        if !ended {
            outstanding += worker.prefetch(QUEUE_DEPTH.saturating_sub(queue.len() + outstanding));
        }
        match recv.recv_timeout(tick.saturating_duration_since(Instant::now())) {
            Ok(reply) => {
                outstanding = outstanding.saturating_sub(1);
                match reply.result.unwrap() {
                    Some(frame) => {
                        convert.push(frame.conversion);
                        skipped += frame.skipped;
                        queue.push_back(frame);
                    }
                    None => ended = true,
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(error) => panic!("{error}"),
        }
    };
    worker.set_clock(None);
    let frames = paint.len();
    let stats = |mut measures: Vec<Duration>| {
        measures.sort_unstable();
        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        (
            ms(measures[measures.len() / 2]),
            ms(measures[measures.len() * 95 / 100]),
        )
    };
    lag.sort_unstable();
    let p95_lag_ms = lag[lag.len() * 95 / 100] as f64 / 10_000.;
    eprintln!(
        "{backend:?} 3440×1440 → {image_size:?}, {video_processor}/{frames} via the video processor, median/p95 ms readback+convert {:?}, toolkit paint {:?}, combined {:?}",
        stats(convert),
        stats(paint),
        stats(combined)
    );
    eprintln!(
        "{} pictures displayed, {skipped} skipped before readback, 6.000 s media in {:.3} s wall, p95 picture lag {p95_lag_ms:.1} ms, last PTS {:.3} s",
        frames,
        elapsed.as_secs_f64(),
        displayed as f64 / TICKS_PER_SECOND
    );
    assert!(elapsed.as_secs_f64() < 6.2);
    assert!(p95_lag_ms < 100.);
    assert!(duration - displayed < 1_000_000);
    assert!(frames > 240);

    // Measure native-size conversion and paint independently of the playback
    // clock. The sustained playback result above uses the editor viewport.
    let native = (3440, 1440);
    let mut bitmap = mdshared_text::bitmap::Bitmap::new(native.0, native.1);
    let viewport = Rect::new(0., 0., native.0 as f32, native.1 as f32);
    let mut native_combined = Vec::new();
    let mut native_convert = Vec::new();
    let mut native_paint = Vec::new();
    let mut native_path = None;
    for i in 0..30 {
        let action = if i == 0 {
            Action::Seek(0)
        } else {
            Action::Next
        };
        worker.request(action, native);
        // Playback credits may still be answering; only the current run counts.
        let reply = loop {
            let reply = recv.recv_timeout(Duration::from_secs(15)).unwrap();
            if worker.is_current(&reply) {
                break reply;
            }
        };
        let frame = reply.result.unwrap().unwrap();
        assert_eq!((frame.picture.width, frame.picture.height), native);
        native_path = Some(frame.path);
        let start = Instant::now();
        let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
        paint_picture(&mut painter, &Look::new(true), viewport, &frame.picture);
        std::hint::black_box(&bitmap.pixels);
        if i > 0 {
            native_convert.push(frame.conversion);
            native_paint.push(start.elapsed());
            native_combined.push(frame.conversion + start.elapsed());
        }
    }
    eprintln!(
        "3440×1440 native output via {:?}, median/p95 ms convert {:?}, toolkit paint {:?}, combined {:?}",
        native_path,
        stats(native_convert),
        stats(native_paint),
        stats(native_combined)
    );
}

#[test]
fn opens_two_ids_and_fragmented_clip() {
    let f = Fixture::new();
    let a = CaptureId::new(1, 0);
    let b = CaptureId::new(2, 0);
    f.add(
        a,
        include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
    );
    f.add(
        b,
        include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.fragmented.mp4"),
    );
    for id in [a, b, a] {
        assert!(matches!(
            load(&f.0, id, Arc::new(AtomicBool::new(false))),
            State::Ready(_)
        ));
    }
}
#[test]
fn a_selection_uses_its_resolved_recording_entry_without_replaying_the_journal() {
    let fixture = Fixture::new();
    let id = CaptureId::new(12, 0);
    fixture.add(
        id,
        include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
    );
    let entry = mdcap_library::history(&fixture.0)
        .unwrap()
        .entries
        .remove(0);
    std::fs::remove_file(fixture.0.join("journal.txt")).unwrap();
    assert!(matches!(
        load_entry(
            &fixture.0,
            id,
            Some(entry),
            Arc::new(AtomicBool::new(false))
        )
        .state,
        State::Ready(_)
    ));
    assert!(matches!(
        load(&fixture.0, id, Arc::new(AtomicBool::new(false))),
        State::Error(_)
    ));
}

fn ready(f: &Fixture, id: CaptureId) -> Clip {
    match load(&f.0, id, Arc::new(AtomicBool::new(false))) {
        State::Ready(clip) => clip,
        _ => panic!("the recording did not open"),
    }
}

#[test]
fn resize_after_out_stop_keeps_the_last_visible_picture() {
    let transport = Transport {
        duration: 100,
        position: 50,
        displayed: Some(Frame::test_picture(45)),
        trim: Trim::new(100, Some(Range { start: 20, end: 50 })),
        ..Transport::default()
    };
    assert_eq!(transport.resize_target(Instant::now()), 45);
    assert_eq!(transport.position, 50);
}

#[test]
fn resizing_and_resubmitting_video_keep_the_running_sound_generation() {
    use std::sync::mpsc;
    let now = Instant::now();
    let (send, replies) = mpsc::channel();
    let worker = Worker::start(
        PathBuf::new(),
        Arc::new(Movie { tracks: vec![] }),
        move |reply| {
            let _ = send.send(reply);
        },
    )
    .unwrap();
    let clock = PreviewClock {
        started: now,
        pts: 200_000,
        lead: Duration::from_millis(10),
    };
    let mut transport = Transport {
        clock: Some(clock),
        sound: Some(Sound::detached()),
        worker: Some(worker),
        play: true,
        duration: 1_000_000,
        trim: Trim::new(1_000_000, None),
        bounds: (160, 90),
        queue: VecDeque::from([Frame::test_picture(220_000)]),
        outstanding: 1,
        ..Transport::default()
    };
    let kept = transport.kept();
    let sound = transport.sound.as_ref().unwrap();
    sound.play(clock, kept);
    sound.publish_current(clock);
    let late = now + Duration::from_millis(1);
    assert!(transport.resize((320, 180), late));
    let first = replies.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(first.action, Action::Seek(310_000)));
    assert_eq!(transport.seek_bounds, (320, 180));
    // A geometry change while that request was in flight requires a new
    // video request, even when the old one replies with an error.
    assert!(first.result.is_err());
    assert!(transport.resize((640, 360), late));
    transport.resubmit_video_seek(late);
    let second = replies.recv_timeout(Duration::from_secs(5)).unwrap();
    let worker = transport.worker.as_ref().unwrap();
    assert!(!worker.is_current(&first));
    assert!(worker.is_current(&second));
    assert_eq!(transport.seek_bounds, (640, 360));
    assert!(transport.seeking && transport.rebuilding_video && transport.play);
    assert_eq!(transport.clock, Some(clock));
    let sound = transport.sound.as_ref().unwrap();
    assert!(sound.is_current(1), "resize stopped or restarted the sound");
    assert_eq!(sound.play_command(), Some((clock, kept)));
    assert_eq!(sound.clock(), Some(clock));
    assert!(transport.queue.is_empty());
    assert_eq!(transport.outstanding, 0);
}

#[test]
fn backward_step_jumps_over_the_skipped_gop() {
    let fixture = Fixture::new();
    let id = CaptureId::new(908, 0);
    fixture.add(
        id,
        include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
    );
    let clip = ready(&fixture, id);
    let frames = &clip.frames;
    let first = frames.first().unwrap();
    let start = frames.next(first).unwrap();
    let recovered = frames.next(start).unwrap();
    assert_eq!(
        previous_playable_frame(frames, recovered, None),
        Some(start)
    );
    assert_eq!(
        previous_playable_frame(frames, recovered, Some((start, recovered))),
        Some(first)
    );
}

#[test]
fn editor_shutdown_tracks_a_worker_until_its_thread_finishes() {
    std::thread::spawn(|| {
        let (release, wait) = std::sync::mpsc::channel();
        assert!(!editor_workers_running());
        track_worker(std::thread::spawn(move || wait.recv().unwrap()));
        assert!(editor_workers_running());
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while editor_workers_running() {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
    })
    .join()
    .unwrap();
}

#[test]
fn slow_open_stays_eligible_to_receive_the_loaded_clip() {
    let mut state = State::Loading { slow: false };
    assert!(state.note_slow_open());
    assert!(matches!(state, State::Loading { slow: true }));
    assert!(!State::Unfinished.note_slow_open());
}

#[test]
fn active_seeks_and_replies_stay_inside_the_kept_range() {
    let mut transport = Transport {
        duration: 100,
        trim: Trim::new(100, Some(Range { start: 20, end: 50 })),
        play: true,
        ..Transport::default()
    };
    assert_eq!(transport.seek_target(5), 20);
    assert_eq!(transport.seek_target(80), 49);
    assert!(!transport.accepts_picture(19));
    assert!(transport.accepts_picture(20));
    assert!(!transport.accepts_picture(50));
    transport.play = false;
    assert_eq!(transport.seek_target(80), 80);
    assert!(transport.accepts_picture(50));
}

#[test]
fn a_handle_grab_preserves_the_pointer_offset() {
    let grab = HandleGrab {
        handle: Handle::End,
        pointer: 508.,
        edge: 5_000,
    };
    assert_eq!(grab.target(508., 1_000., 10_000), 5_000);
    assert_eq!(grab.target(500., 1_000., 10_000), 4_920);
}

#[test]
fn close_requires_acknowledgement_for_the_latest_trim() {
    let mut save = SaveProgress {
        edit: 2,
        status: SaveStatus::Saving,
    };
    let closing = CloseProgress {
        requested: true,
        ..CloseProgress::default()
    };
    assert!(!save.acknowledge(1, &Ok(())));
    assert!(save.status == SaveStatus::Saving);
    assert!(save.acknowledge(2, &Err(io::Error::other("disk error"))));
    assert!(save.status == SaveStatus::Failed);
    assert!(!save.acknowledge(2, &Ok(())));
    save.edit = 3;
    save.status = SaveStatus::Saving;
    assert!(closing.on_save_deadline(&save).is_some());
    assert!(save.acknowledge(3, &Ok(())));
    assert!(save.status == SaveStatus::Saved);
    assert!(closing.can_close(&save, false));
}

#[test]
fn a_trimmed_recording_reopens_with_the_same_range_and_the_source_is_untouched() {
    let f = Fixture::new();
    let id = CaptureId::new(7, 0);
    let source: &[u8] =
        include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4");
    f.add(id, source);
    let clip = ready(&f, id);
    assert_eq!(clip.cuts.cuts, Cuts::None);
    let dir = clip.path.parent().unwrap().to_path_buf();
    let frames = Frames::new(clip.movie.video().unwrap(), clip.duration);
    // Trim by key: in at the second picture, out after the third.
    let mut trim = Trim::new(clip.duration, None);
    let first = frames.next(frames.nearest(0).unwrap()).unwrap();
    let last = frames.next(first).unwrap();
    assert!(trim.mark(Handle::Start, first, &frames));
    assert!(trim.mark(Handle::End, last, &frames));
    let wanted = trim.range();
    let (send, replies) = std::sync::mpsc::channel();
    let saver = Saver::start(dir.clone(), clip.cuts.clone(), move |edit, result| {
        send.send((edit, result)).unwrap();
    })
    .unwrap();
    let save = |edit, range| {
        saver.save(edit, range).unwrap();
        let (answered, result) = replies.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(answered, edit);
        result.unwrap();
    };
    save(1, trim.saved());
    // Undo and redo the same edit: the file follows each.
    assert!(trim.undo());
    save(2, trim.saved());
    assert_eq!(ready(&f, id).cuts.cuts, Cuts::Kept(vec![trim.range()]));
    assert!(trim.redo());
    save(3, trim.saved());
    drop(saver);
    // Close and reopen.
    drop(clip);
    let reopened = ready(&f, id);
    let Cuts::Kept(saved) = reopened.cuts.cuts.clone() else {
        panic!("no trim was read back: {:?}", reopened.cuts);
    };
    assert_eq!(saved, vec![wanted]);
    let saved = saved[0];
    assert_eq!(Trim::new(reopened.duration, Some(saved)).range(), wanted);
    assert_eq!(
        fs::read(&reopened.path).unwrap(),
        source,
        "the source file is never modified"
    );
    // Playback of the kept range: it starts at the in point, from outside it, and
    // does not begin at the end of one.
    let kept = Trim::new(reopened.duration, Some(saved)).range();
    assert!(kept.contains(kept.start) && !kept.contains(kept.end));
    // A corrupt file opens as the whole clip, with the reason.
    fs::write(dir.join(trim::FILE_NAME), "not a trim").unwrap();
    assert!(matches!(ready(&f, id).cuts.cuts, Cuts::Corrupt(_)));
}

#[test]
fn stepping_the_real_recording_visits_every_picture_by_presentation_time() {
    let f = Fixture::new();
    let id = CaptureId::new(8, 0);
    f.add(
        id,
        include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
    );
    let clip = ready(&f, id);
    let track = clip.movie.video().unwrap();
    let mut expected: Vec<_> = track
        .samples
        .iter()
        .map(|s| playback::pts(s, track.timescale))
        .collect();
    expected.sort_unstable();
    let frames = Frames::new(track, clip.duration);
    let mut seen = vec![expected[0]];
    while let Some(next) = frames.next(*seen.last().unwrap()) {
        seen.push(next);
    }
    assert_eq!(seen, expected);
}

#[test]
fn missing_and_unreadable_are_errors() {
    let f = Fixture::new();
    let id = CaptureId::new(3, 0);
    assert!(matches!(
        load(&f.0, id, Arc::new(AtomicBool::new(false))),
        State::Error(_)
    ));
    f.add(id, b"broken");
    assert!(matches!(
        load(&f.0, id, Arc::new(AtomicBool::new(false))),
        State::Error(_)
    ));
}
#[test]
fn unverified_clip_with_part_waits_for_recovery() {
    let f = Fixture::new();
    let id = CaptureId::new(42, 0);
    f.add(
        id,
        include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4"),
    );
    let path = mdcap_library::recording_clip(&f.0, id).unwrap().unwrap();
    fs::write(
        path.with_file_name(mdcap_library::PART_FILE),
        b"source part",
    )
    .unwrap();
    assert!(matches!(
        load(&f.0, id, Arc::new(AtomicBool::new(false))),
        State::Unfinished
    ));
}
#[test]
fn a_capture_that_cannot_be_shown_leaves_words_on_the_stage_in_both_palettes() {
    for look in [Look::new(false), Look::new(true)] {
        let s = shell::shell(1120., 740., View::Recording, Words::default());
        let at = recording::layout(&s, 0., None);
        let mut bitmap = Bitmap::new(1120, 740);
        bitmap.clear(look.stage());
        let mut gfx = Gfx::new();
        let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.0);
        let shown = Shown::Nothing(glyph::WARN, "Nothing to show");
        draw_stage(&mut painter, &look, &at, shown);
        let [r, g, b] = look.stage();
        let bgra = [b, g, r, 255];
        assert!(
            bitmap
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| *pixel != bgra)
        );
    }
}
#[test]
fn opens_clip_published_by_crash_recovery() {
    use mdcap_library::{FreeSpace, RecordingStart, SCRATCH_MARGIN};
    use mdcap_model::{geom::Rect as Region, names::Fields};
    struct Low;
    impl FreeSpace for Low {
        fn free_bytes(&self, _: &std::path::Path) -> std::io::Result<u64> {
            Ok(SCRATCH_MARGIN)
        }
    }
    let f = Fixture::new();
    let start = RecordingStart {
        time_ms: 10,
        fields: Fields {
            year: 2026,
            month: 12,
            day: 10,
            ..Fields::default()
        },
        region: Region::new(0, 0, 1280, 720),
        source: "wgc",
        extra_meta: "codec=h264\n",
    };
    let lease = mdcap_library::start_recording(&f.0, &start).unwrap();
    let id = lease.id;
    fs::write(
        lease.part_path(),
        include_bytes!(
            "../../../mdcap-mux/tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4"
        ),
    )
    .unwrap();
    lease.release();
    let result = mdcap_library::recover_recordings(
        &f.0,
        &Low,
        std::time::Instant::now() + std::time::Duration::from_secs(20),
    )
    .unwrap();
    assert_eq!(result.recovered.len(), 1, "{:?}", result.unrecoverable);
    let path = mdcap_library::recording_clip(&f.0, id).unwrap().unwrap();
    let mut file = File::open(path).unwrap();
    assert!(mdcap_mux::reader::read_index(&mut file).is_err());
    assert!(mdcap_mux::reader_frag::read_fragmented_index(&mut file).is_ok());
    match load(&f.0, id, Arc::new(AtomicBool::new(false))) {
        State::Ready(clip) => {
            let info = clip.fragmented.expect("fragmented metadata");
            assert_eq!(info.lost_bytes, 0);
            assert_eq!(info.problem, None);
        }
        _ => panic!("recovered clip did not open"),
    }
}
#[test]
fn screenshot_unfinished_and_deleted_are_distinct() {
    use std::io::Write;
    let f = Fixture::new();
    let shot = CaptureId::new(40, 0);
    f.add_kind(shot, b"", CaptureKind::Screenshot);
    assert!(mdcap_library::recording_clip(&f.0, shot).unwrap().is_none());
    assert!(matches!(
        load(&f.0, shot, Arc::new(AtomicBool::new(false))),
        State::Error(_)
    ));
    let recording = CaptureId::new(41, 0);
    f.add(recording, b"");
    fs::remove_file(
        f.0.join("2026/12/10")
            .join(format!("120000-{recording}"))
            .join("clip.mp4"),
    )
    .unwrap();
    assert!(matches!(
        load(&f.0, recording, Arc::new(AtomicBool::new(false))),
        State::Unfinished
    ));
    let mut journal = fs::OpenOptions::new()
        .append(true)
        .open(f.0.join("journal.txt"))
        .unwrap();
    writeln!(
        journal,
        "{}",
        journal::encode(&Record::Deleted {
            id: recording,
            extra: vec![]
        })
    )
    .unwrap();
    assert!(matches!(
        load(&f.0, recording, Arc::new(AtomicBool::new(false))),
        State::Error(_)
    ));
    assert!(
        mdcap_library::recording_clip(&f.0, recording)
            .unwrap()
            .is_none()
    );
}
#[test]
fn cancellation_stops_reads_and_seeks_and_drop_signals_worker() {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut reader = CancelReader {
        inner: std::io::Cursor::new(vec![1; 100]),
        cancel: cancel.clone(),
    };
    assert_eq!(reader.read(&mut [0; 1]).unwrap(), 1);
    cancel.store(true, Ordering::Relaxed);
    assert!(reader.read(&mut [0; 1]).is_err());
    assert!(reader.seek(SeekFrom::Start(0)).is_err());
    let cancel = Arc::new(AtomicBool::new(false));
    let mut shell = Shell::new(CaptureId::new(0, 0), Ok(PathBuf::new()), Look::new(false));
    shell.cancel = cancel.clone();
    drop(shell);
    assert!(cancel.load(Ordering::Relaxed));
}
#[test]
fn a_loader_panic_is_an_error_for_its_entry_and_is_not_loaded_again() {
    let id = CaptureId::new(2, 0);
    let mut shell = Shell::new(id, Ok(PathBuf::new()), Look::new(false));
    let entry = history_entry(id, true);
    shell.history.replace(vec![entry.clone()]);
    let loaded = guarded_load(Some(entry), || panic!("test panic"));
    assert!(matches!(loaded.state, State::Error(_)));
    // The window sees the error as the answer for the current entry. Without the entry
    // it would look superseded and be loaded again, forever.
    assert!(!shell.superseded(loaded.entry.as_ref()));
    assert!(shell.superseded(None));
}

#[test]
fn an_output_worker_panic_ends_the_output_with_a_failure() {
    let mut shell = Shell::new(CaptureId::new(2, 0), Ok(PathBuf::new()), Look::new(false));
    shell.screenshot_output = true;
    let (result, stale) = guarded_output("Save", || panic!("test panic"));
    assert!(!stale);
    assert_eq!(result.as_ref().unwrap_err(), "Save failed unexpectedly");
    shell.record_screenshot_output(&result);
    assert!(!shell.screenshot_output);
    assert_eq!(
        shell.output_error.as_deref(),
        Some("Save failed unexpectedly")
    );
}

#[test]
fn a_window_hidden_by_a_recording_asks_once_a_second_after_the_first_two() {
    use reuse::{Admission, Show};
    let mut shell = Shell::new(None, Ok(PathBuf::new()), Look::new(false));
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut asked = 0;
    let mut now = at(0);
    // One minute of recording.
    while now < at(60_000) {
        assert_eq!(
            shell.admission_gate(Admission::Busy, now, true, false),
            Show::Defer
        );
        asked += 1;
        now = shell.next_admission_check(Admission::Busy, now);
    }
    assert!(asked <= 16 + 59, "asked {asked} times in a minute");
    // The recording ends: the window comes up at the next question, and a later
    // deferral starts quick again.
    assert_eq!(
        shell.admission_gate(Admission::Admit, now, true, false),
        Show::Reveal
    );
    assert_eq!(
        shell.admission_gate(Admission::Busy, now, true, false),
        Show::Defer
    );
    assert_eq!(
        shell.next_admission_check(Admission::Busy, now),
        now + Duration::from_millis(125)
    );
}

fn capture(n: u64, title: &str) -> mdcap_model::journal::Capture {
    let mut capture =
        mdcap_model::journal::Capture::new(CaptureId::new(n, 0), n, CaptureKind::Screenshot);
    capture.title = title.into();
    capture.width = 3;
    capture.height = 2;
    capture
}

#[test]
fn a_repair_that_would_delete_a_listed_capture_asks_first_and_one_that_would_not_does_not() {
    use mdcap_library::Repair;
    use mdcap_model::journal::{self, Record};
    let library = |tag: &str, torn_deletion: bool| {
        let root =
            std::env::temp_dir().join(format!("mdcap-repair-consent-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let created = |n: u64| {
            journal::encode(&Record::Created {
                id: CaptureId::new(n, 0),
                time_ms: n,
                kind: CaptureKind::Screenshot,
                width: 3,
                height: 2,
                app: String::new(),
                title: format!("shot {n}"),
                taken: "gdi-sdr".into(),
                extra: vec![],
            })
        };
        let damage = if torn_deletion {
            format!("deleted\t{}\t\n", CaptureId::new(1, 0).to_text())
        } else {
            String::from("garbage\n")
        };
        let text = format!("{}{}{}{damage}", journal::header(), created(1), created(2));
        std::fs::write(root.join("journal.txt"), &text).unwrap();
        (root, text)
    };
    // Ordinary damage: one click, nobody is asked.
    let (root, _) = library("plain", false);
    let done = repair_with_consent(&root, |_| panic!("asked without need")).unwrap();
    assert!(matches!(done, Repair::Repaired { dropped: 1, .. }));
    // A damaged deletion: the user is shown the capture. No leaves everything as it was.
    let (root, text) = library("declined", true);
    let mut shown = Vec::new();
    let declined = repair_with_consent(&root, |deleted| {
        shown = deleted.to_vec();
        false
    })
    .unwrap();
    assert!(matches!(declined, Repair::Confirm { .. }));
    assert_eq!(shown.len(), 1);
    assert_eq!(capture_line(&shown[0]), "Screenshot, 3 x 2: shot 1");
    assert_eq!(
        std::fs::read_to_string(root.join("journal.txt")).unwrap(),
        text
    );
    // Yes repairs and keeps it deleted.
    let agreed = repair_with_consent(&root, |_| true).unwrap();
    let Repair::Repaired { kept_deleted, .. } = agreed else {
        panic!("the confirmed repair did not run");
    };
    assert_eq!(kept_deleted, [CaptureId::new(1, 0)]);
    // The Repair action on a library whose star record is damaged: one click, and the
    // capture is still starred afterwards, which the window says.
    let root =
        std::env::temp_dir().join(format!("mdcap-repair-consent-star-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let created = journal::encode(&Record::Created {
        id: CaptureId::new(1, 0),
        time_ms: 1,
        kind: CaptureKind::Screenshot,
        width: 3,
        height: 2,
        app: String::new(),
        title: String::from("starred shot"),
        taken: "gdi-sdr".into(),
        extra: vec![],
    });
    std::fs::write(
        root.join("journal.txt"),
        format!(
            "{}{created}starred\t{}\ttrue\t00\n",
            journal::header(),
            CaptureId::new(1, 0).to_text()
        ),
    )
    .unwrap();
    let done = repair_with_consent(&root, |_| panic!("a star needs no question"));
    let note = Shell::repair_note(&done.as_ref().map(Clone::clone).map_err(|e| e.to_string()));
    let Ok(Repair::Repaired { kept_starred, .. }) = done else {
        panic!("the repair did not run");
    };
    assert_eq!(kept_starred, [CaptureId::new(1, 0)]);
    assert!(
        note.unwrap()
            .contains("1 capture whose star was damaged is kept starred.")
    );
    let after = journal::replay(&std::fs::read_to_string(root.join("journal.txt")).unwrap());
    assert_eq!(after.damaged, 0);
    assert!(
        after.captures[0].starred,
        "Repair left a damaged star unstarred"
    );
    // The question lists what it is about and says what No means.
    let many: Vec<_> = (1..=11).map(|n| capture(n, "")).collect();
    let question = keep_deleted_question(&many).text;
    assert!(question.contains("and 3 more"));
    assert!(question.contains(&CaptureId::new(1, 0).to_text()));
    assert!(question.contains("Without the repair nothing changes"));
}

#[test]
fn the_repair_result_is_told() {
    use mdcap_library::Repair;
    assert_eq!(Shell::repair_note(&Ok(Repair::Clean)), None);
    let note = Shell::repair_note(&Ok(Repair::Repaired {
        backup: PathBuf::from("C:\\lib\\journal-damaged-7.txt"),
        dropped: 2,
        kept_deleted: vec![],
        kept_starred: vec![],
    }))
    .unwrap();
    assert!(!note.contains("deleted") && !note.contains("starred"));
    let kept = Shell::repair_note(&Ok(Repair::Repaired {
        backup: PathBuf::from("C:\\lib\\journal-damaged-7.txt"),
        dropped: 2,
        kept_deleted: vec![CaptureId::new(1, 0)],
        kept_starred: vec![CaptureId::new(2, 0), CaptureId::new(3, 0)],
    }))
    .unwrap();
    assert!(kept.contains("2 captures whose star was damaged are kept starred."));
    assert!(kept.contains("1 capture whose deletion was damaged stays deleted."));
    assert!(note.starts_with("Library repaired: 2 damaged journal records removed."));
    assert!(note.contains("journal-damaged-7.txt") && !note.contains("C:\\lib"));
    let declined = Shell::repair_note(&Ok(Repair::Confirm {
        deleted: vec![capture(1, "a.png"), capture(2, "b.png")],
    }))
    .unwrap();
    assert!(
        declined.contains("would delete 2 captures") && declined.contains("Nothing was changed")
    );
    let note = Shell::repair_note(&Err("locked".into())).unwrap();
    assert_eq!(note, "The library was not changed: locked");
}
#[test]
fn non_format_io_error_is_not_retried_as_fragmented() {
    struct Fail {
        seeks: usize,
    }
    impl Seek for Fail {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            self.seeks += 1;
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "original"))
        }
    }
    impl Read for Fail {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            unreachable!()
        }
    }
    let mut file = Fail { seeks: 0 };
    let error = match read_movie(&mut file) {
        Err(e) => e,
        Ok(_) => panic!("expected failure"),
    };
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(error.to_string(), "original");
    assert_eq!(file.seeks, 1);
}
#[test]
fn malformed_format_preserves_the_ordinary_reader_error() {
    let data = b"not an mp4";
    let original = mdcap_mux::reader::read_index(&mut std::io::Cursor::new(data)).unwrap_err();
    let error = match read_movie(&mut std::io::Cursor::new(data)) {
        Err(e) => e,
        Ok(_) => panic!("expected error"),
    };
    assert_eq!(error.kind(), original.kind());
    assert_eq!(error.to_string(), original.to_string());
}
#[test]
fn fragmented_tail_diagnostics_are_retained() {
    let mut data =
        include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.fragmented.mp4")
            .to_vec();
    data.extend_from_slice(b"torn");
    let (_, info) = read_movie(&mut std::io::Cursor::new(data)).unwrap();
    let info = info.unwrap();
    assert!(info.lost_bytes > 0);
    assert!(info.warning().unwrap().contains("incomplete end of file"));
}
#[test]
fn fragment_retry_reports_the_io_error() {
    struct FailsOnRetry {
        inner: std::io::Cursor<&'static [u8]>,
        seeks: usize,
    }
    impl Seek for FailsOnRetry {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks += 1;
            if self.seeks > 2 {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "retry"))
            } else {
                self.inner.seek(pos)
            }
        }
    }
    impl Read for FailsOnRetry {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }
    let mut file = FailsOnRetry {
        inner: std::io::Cursor::new(b"not an mp4"),
        seeks: 0,
    };
    let actual = match read_movie(&mut file) {
        Err(e) => e,
        Ok(_) => panic!("expected failure"),
    };
    assert_eq!(actual.to_string(), "retry");
    assert_eq!(actual.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(file.seeks, 3);
}

#[test]
fn the_view_is_the_open_captures_kind_until_another_view_covers_it() {
    let id = CaptureId::new(7, 0);
    let mut shell = Shell::new(id, Ok(PathBuf::new()), Look::new(false));
    // An opening capture whose entry is not known yet is shown as a screenshot's place.
    assert_eq!(shell.view(), View::Editor);
    let mut entry = history_entry(id, true);
    entry.capture.kind = CaptureKind::Recording;
    shell.history.replace(vec![entry]);
    assert_eq!(shell.view(), View::Recording);
    shell.in_library = true;
    assert_eq!(shell.view(), View::Library);
    // Settings covers whatever was open and gives it back.
    shell.settings.shown = true;
    assert_eq!(shell.view(), View::Settings);
    shell.settings.leave();
    assert_eq!(shell.view(), View::Library);
    shell.in_library = false;
    shell.settings.shown = true;
    shell.settings.leave();
    assert_eq!(shell.view(), View::Recording);
    // Nothing captured yet: there is only the Library to show.
    shell.state = State::Empty;
    assert_eq!(shell.view(), View::Library);
}

#[test]
fn everything_the_title_row_used_to_say_has_an_info_bar_and_none_hides_another() {
    let mut shell = Shell::new(None, Ok(PathBuf::new()), Look::new(false));
    assert!(shell.wanted_notices().is_empty());
    shell.output_error = Some("Copy failed: busy".into());
    shell.capture_error = Some("mdcap is not running in the tray.".into());
    shell.restart_notice = true;
    shell.history.damaged = 3;
    shell.history.error = Some("3 damaged journal records.".into());
    let topics = |shell: &Shell| -> Vec<Topic> {
        let all = shell.wanted_notices();
        all.iter().map(|notice| notice.topic).collect()
    };
    let all = [
        Topic::Delivery,
        Topic::Capture,
        Topic::Restart,
        Topic::History,
    ];
    // The Library says of a damaged history itself, with the button on its own page.
    assert_eq!(topics(&shell), all[..3]);
    shell.state = State::Loading { slow: false };
    assert_eq!(topics(&shell), all);
    let history = |shell: &Shell| shell.wanted_notices().pop().unwrap();
    assert_eq!(history(&shell).acts, [Act::Repair]);
    assert!(history(&shell).closable, "over a capture");
    // While the repair runs it cannot be asked for again.
    shell.repairing = true;
    assert!(history(&shell).acts.is_empty());
    shell.settings.shown = true;
    assert_eq!(topics(&shell), all);
}

#[test]
fn every_view_draws_at_every_size_and_keeps_to_the_card() {
    let directory = crate::annotation::TestDirectory::new("every-view");
    let mut library = Vec::new();
    for n in 0..30 {
        let id = CaptureId::new(n, 0);
        let mut entry = history_entry(id, true);
        entry.capture.title = format!("Capture {n}");
        if n == 3 {
            // Opened second: a recording, whose timeline is laid out while it opens.
            entry.capture.kind = CaptureKind::Recording;
            entry.capture.finished = Some(mdcap_model::journal::Finished::new(41_000, 1000));
        }
        library.push(entry);
    }
    for look in [Look::new(false), Look::new(true)] {
        let mut shell = Shell::new(CaptureId::new(4, 0), Ok(PathBuf::new()), look);
        shell.history.replace(library.clone());
        for state in [
            State::Screenshot(Box::new(viewer::tests::stored_viewer(&directory))),
            State::Error("It is damaged.".into()),
            State::Loading { slow: false },
        ] {
            shell.state = state;
            for (w, h) in [(560., 360.), (1120., 740.)] {
                let s = shell::shell(w, h, shell.view(), Words::default());
                let mut bitmap = Bitmap::new(w as u32, h as u32);
                bitmap.clear(look.chrome());
                let mut gfx = Gfx::new();
                let mut p = Painter::new(&mut bitmap, &mut gfx, 1.);
                shell.lay_editor(&s, 1., &mut |face, size, text| p.measure(face, size, text));
                shell::draw_card(&mut p, &look, &s);
                shell.draw_editor(&mut p, (None, 1.));
                shell.draw_over_editor(&mut p);
                let laid = shell.desk.laid.as_ref().unwrap();
                assert_eq!(laid.dock.is_some(), shell.docked());
                assert_eq!(laid.zoom.is_some(), shell.docked() && w > 1000.);
            }
        }
        shell.id = Some(CaptureId::new(3, 0));
        shell.state = State::Loading { slow: false };
        for (w, h) in [(560., 360.), (720., 520.), (1120., 740.), (1720., 960.)] {
            for in_library in [false, true] {
                shell.in_library = in_library;
                let s = shell::shell(w, h, shell.view(), Words::default());
                let mut bitmap = Bitmap::new(w as u32, h as u32);
                bitmap.clear(look.chrome());
                let mut gfx = Gfx::new();
                let mut p = Painter::new(&mut bitmap, &mut gfx, 1.);
                shell::draw_card(&mut p, &look, &s);
                if in_library {
                    let mut anim = mdshared_ui::anim::Animator::new();
                    shell.list_captures();
                    shell.draw_library(&mut p, &mut anim, (w, h));
                } else {
                    shell.lay_recording(&s, &mut |face, size, words| p.measure(face, size, words));
                    shell.draw_recording(&mut p, None);
                }
                shell::draw_controls(&mut p, &look, &s, &Default::default());
                // The card's rounded corner and the column beside it are still the chrome's.
                let [r, g, b] = look.chrome();
                let at = |x: f32, y: f32| {
                    let i = y as usize * w as usize + x as usize;
                    bitmap.pixels.as_chunks::<4>().0[i]
                };
                if s.left.is_some() {
                    assert_eq!(at(s.card.x, s.card.y), [b, g, r, 255], "{w} {in_library}");
                }
                assert_eq!(at(w - 1., 45.)[3], 255);
            }
        }
    }
}

#[test]
fn window_place_validation_and_persistence_keep_minimum_bounds_and_latest_value() {
    let valid = "x=120.00;y=80.00;w=1280.00;h=820.00;max=0;scale=1.2500;mon=DP-1;monx=0;mony=0;monw=3440;monh=1440";
    let valid_max = "x=120.00;y=80.00;w=560.00;h=360.00;max=1;scale=1.0000;mon=;monx=0;mony=0;monw=1920;monh=1080";
    let too_narrow = "x=120.00;y=80.00;w=559.00;h=740.00;max=0;scale=1.0000;mon=;monx=0;mony=0;monw=1920;monh=1080";
    let too_short = "x=120.00;y=80.00;w=1120.00;h=359.00;max=0;scale=1.0000;mon=;monx=0;mony=0;monw=1920;monh=1080";

    assert!(valid_window_place(valid));
    assert!(valid_window_place(valid_max));
    assert!(!valid_window_place(too_narrow));
    assert!(!valid_window_place(too_short));
    assert!(!valid_window_place("corrupt"));

    let directory = crate::annotation::TestDirectory::new("window-place-ui");
    let root = directory.path().join("library");
    std::fs::create_dir_all(&root).unwrap();
    let shell = Shell::new(None, Ok(root.clone()), Look::new(false));
    shell.queue_window_place(valid.to_owned());
    shell.queue_window_place(valid_max.to_owned());
    let deadline = Instant::now() + Duration::from_secs(5);
    while mdcap_library::read_window_place(&root).as_deref() != Some(valid_max) {
        assert!(Instant::now() < deadline, "window place writer timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}
