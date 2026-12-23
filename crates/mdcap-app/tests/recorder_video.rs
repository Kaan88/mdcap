#![cfg(windows)]

use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command as Process, Output},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use mdcap_capture::PipeConn;
use mdcap_library::{CLIP_FILE, PART_FILE, unfinished_recordings};
use mdcap_model::{
    geom::Rect,
    journal::{Record, decode_line},
    pacing::checkpoint_at,
};
use mdcap_mux::{reader::read_index, reader_frag::read_fragmented_index};
use mdcap_proto::recording::{
    AttemptId, Command, DesiredState, FrameRate, FromRecorder, Options, Phase, Reason, Request,
    RequestId, Selection, SessionToken, Status, Target, encode_request,
};

const TIMEOUT: Duration = Duration::from_secs(20);
const SHUTTER_TOOLS: &str = r"C:\Program Files\Shutter Encoder\app\Library";

#[cfg(target_env = "msvc")]
fn is_media_foundation_dll(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("mf") && name.ends_with(".dll")
}

#[cfg(target_env = "msvc")]
#[test]
fn media_foundation_import_guard_covers_the_dll_family() {
    for name in [
        "mf.dll",
        "MFPlat.DLL",
        "mfreadwrite.dll",
        "mfuuid.dll",
        "mfcore.dll",
    ] {
        assert!(is_media_foundation_dll(name), "{name}");
    }
    assert!(!is_media_foundation_dll("d3d11.dll"));
}

#[cfg(target_env = "msvc")]
#[test]
fn the_shared_screenshot_executable_delay_loads_media_foundation() {
    let executable = std::fs::read(env!("CARGO_BIN_EXE_mdcap-app")).unwrap();
    let imports = mdcap::pe::imports(&executable).unwrap();
    let eager: Vec<_> = imports
        .normal
        .iter()
        .filter(|name| is_media_foundation_dll(name))
        .collect();
    assert!(
        eager.is_empty(),
        "Media Foundation DLLs in the normal import table: {eager:?}"
    );
    assert!(
        imports
            .delayed
            .iter()
            .any(|name| name.eq_ignore_ascii_case("mfplat.dll"))
    );
}

#[path = "recorder_video/audio.rs"]
mod audio;
#[path = "recorder_video/r19c.rs"]
mod r19c;
#[path = "recorder_video/r26.rs"]
mod r26;
#[path = "recorder_video/window.rs"]
mod window;

struct Reader(PipeConn);

impl Read for Reader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

struct Recorder {
    child: Child,
    root: PathBuf,
    instance: String,
    pipe: String,
    conn: Option<PipeConn>,
    incoming: mpsc::Receiver<FromRecorder>,
    session: SessionToken,
    sequence: u64,
    retain_library: bool,
}

impl Recorder {
    fn spawn() -> Self {
        Self::spawn_with_log(false)
    }

    fn spawn_logged() -> Self {
        Self::spawn_with_log(true)
    }

    fn spawn_with_log(log: bool) -> Self {
        Self::spawn_in(None, log)
    }

    fn spawn_in(library: Option<PathBuf>, log: bool) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let instance = format!("r14c-{}-{nonce}", std::process::id());
        Self::spawn_instance(library, &instance, log)
    }

    fn spawn_instance(library: Option<PathBuf>, instance: &str, log: bool) -> Self {
        let retain_library = library.is_some();
        let root = library.unwrap_or_else(|| std::env::temp_dir().join(instance));
        let (_, pipe) = mdcap_capture::recorder_names(Some(instance)).unwrap();
        let mut command = Process::new(env!("CARGO_BIN_EXE_mdcap-app"));
        command.creation_flags(0x0800_0000);
        if log {
            fs::create_dir_all(&root).unwrap();
            command.stderr(File::create(root.join("recorder.log")).unwrap());
        }
        let child = command
            .arg("record")
            .arg("--library")
            .arg(&root)
            .arg("--instance")
            .arg(instance)
            .spawn()
            .unwrap();
        let mut recorder = Self {
            child,
            root,
            instance: instance.to_owned(),
            pipe,
            conn: None,
            incoming: mpsc::channel().1,
            session: SessionToken(0),
            sequence: 0,
            retain_library,
        };
        recorder.connect();
        recorder
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("recorder.log")).unwrap()
    }

    fn assert_pause_counters(&self, checkpoints: usize, finished: bool) {
        let log = self.log();
        for (point, count) in [
            ("checkpoint", checkpoints),
            ("finish", usize::from(finished)),
        ] {
            let prefix = format!("record: {point} mux counters ");
            let values: Vec<_> = log
                .lines()
                .filter_map(|line| line.strip_prefix(&prefix))
                .collect();
            assert_eq!(values.len(), count, "{log}");
            assert!(
                values
                    .iter()
                    .all(|&line| line == "0 late resumes, 0 dropped AAC packets"),
                "{log}"
            );
        }
        for line in log
            .lines()
            .filter(|line| line.contains(" pacing Counters "))
        {
            println!("{line}");
        }
    }

    fn connect(&mut self) {
        let deadline = Instant::now() + TIMEOUT;
        let conn = loop {
            if let Ok(conn) = mdcap_capture::connect_recorder(&self.pipe, 50) {
                break conn;
            }
            assert!(
                Instant::now() < deadline && self.child.try_wait().unwrap().is_none(),
                "recorder pipe unavailable"
            );
            thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(conn.server_process_id().unwrap(), self.child.id());
        let (tx, incoming) = mpsc::channel();
        let mut reader = BufReader::new(Reader(conn.clone()));
        thread::spawn(move || {
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok() && line.ends_with('\n') {
                if tx.send(FromRecorder::decode(&line).unwrap()).is_err() {
                    break;
                }
                line.clear();
            }
        });
        self.conn = Some(conn);
        self.incoming = incoming;
        self.session = self.request(Command::Snapshot).session;
    }

    fn request(&mut self, command: Command) -> Status {
        self.sequence += 1;
        let id = RequestId {
            client: 1,
            session_nonce: 1,
            sequence: self.sequence,
        };
        let session = (command != Command::Snapshot).then_some(self.session);
        let line = encode_request(&Request {
            session,
            id,
            command,
        })
        .unwrap();
        self.conn
            .as_ref()
            .unwrap()
            .write_all(line.as_bytes())
            .unwrap();
        loop {
            if let FromRecorder::Reply(reply) = self.incoming.recv_timeout(TIMEOUT).unwrap() {
                assert_eq!(reply.request, id);
                assert_eq!(reply.result, Ok(()));
                return reply.status;
            }
        }
    }

    fn arm(&mut self, display: u64, region: Option<Rect>) -> Selection {
        let attempt = AttemptId(1);
        let mut selection = self
            .request(Command::Arm {
                attempt,
                monitor: display,
            })
            .selection
            .unwrap();
        if let Some(rect) = region {
            selection.generation += 1;
            self.request(Command::Retarget {
                selection,
                target: Target::Region { display, rect },
            });
        }
        selection
    }

    fn hold_journal(&self) -> File {
        fs::create_dir_all(&self.root).unwrap();
        let journal_lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join("journal.lock"))
            .unwrap();
        journal_lock.lock().unwrap();
        journal_lock
    }

    fn accept(&mut self, selection: Selection) {
        self.accept_with(
            selection,
            Options {
                frame_rate: FrameRate::Fps30,
                countdown: false,
                cursor: false,
                ..Options::default()
            },
        );
    }

    fn accept_with(&mut self, selection: Selection, options: Options) {
        self.request(Command::Accept { selection, options });
    }

    fn start(&mut self, display: u64, region: Option<Rect>) -> Selection {
        let selection = self.arm(display, region);
        // The reservation must wait on the worker while the pipe still answers requests.
        let journal_lock = self.hold_journal();
        self.accept(selection);
        let blocked = self.request(Command::Snapshot);
        assert_eq!(blocked.phase, Phase::Starting, "{:?}", blocked.reason);
        assert!(blocked.capture_id.is_none());
        drop(journal_lock);
        self.until(|s| s.phase == Phase::Running);
        selection
    }

    fn until(&self, ready: impl Fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + TIMEOUT;
        let mut last = None;
        loop {
            if let FromRecorder::Status(status) = self
                .incoming
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| panic!("Waiting for recorder status: {e}; last: {last:?}"))
            {
                if ready(&status) {
                    return status;
                }
                assert!(
                    !matches!(
                        status.phase,
                        Phase::Failed | Phase::Discarded | Phase::Finished | Phase::Cancelled
                    ),
                    "Unexpected terminal status: {status:?}"
                );
                last = Some(status);
            }
        }
    }

    fn disconnect(&mut self) {
        if let Some(conn) = self.conn.take() {
            conn.shutdown();
        }
    }

    fn disconnect_and_wait(&mut self) {
        self.disconnect();
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(exit) = self.child.try_wait().unwrap() {
                assert!(exit.success());
                break;
            }
            assert!(Instant::now() < deadline, "recorder did not exit");
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn records(&self) -> Vec<Record> {
        fs::read_to_string(self.root.join("journal.txt"))
            .unwrap()
            .lines()
            .filter_map(|line| decode_line(line).ok())
            .collect()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.disconnect();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !self.retain_library {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                find_file(&path, name)
            } else {
                (entry.file_name() == name).then_some(path)
            }
        })
}

fn media_tool(name: &str) -> Process {
    let bundled = Path::new(SHUTTER_TOOLS).join(name);
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join(name))
        .chain([Path::new(r"C:\Program Files\Shutter Encoder\Library").join(name)])
        .find(|exe| exe.is_file());
    Process::new(on_path.unwrap_or(bundled))
}

fn desire(recorder: &mut Recorder, selection: Selection, desired: DesiredState) -> Status {
    recorder.request(Command::SetDesired { selection, desired })
}

fn pause_checkpoint(recorder: &mut Recorder, selection: Selection, before: &Status) -> Status {
    assert_eq!(
        desire(recorder, selection, DesiredState::Paused).phase,
        Phase::Paused
    );
    recorder.until(|s| {
        s.phase == Phase::Paused
            && s.durable.end_100ns > before.durable.end_100ns
            && s.elapsed_100ns == s.durable.end_100ns
    })
}

fn check_duration(clip: &Path, active: u64) {
    let mut probe = media_tool("ffprobe.exe");
    if !Path::new(probe.get_program()).is_file() {
        println!("ffprobe unavailable; duration checked using the MP4 index");
        return;
    }
    let frames = checked(
        probe
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "frame=best_effort_timestamp_time,duration_time,pkt_duration_time",
                "-of",
                "compact=p=0",
            ])
            .arg(clip)
            .output()
            .unwrap(),
    );
    // Presentation end includes a possible initial video edit delay.
    let measured = frames
        .lines()
        .filter_map(|frame| {
            let value = |name| {
                frame
                    .split('|')
                    .find_map(|field| field.strip_prefix(name)?.parse::<f64>().ok())
            };
            let pts = value("best_effort_timestamp_time=")?;
            let duration = value("duration_time=").or_else(|| value("pkt_duration_time="))?;
            Some(pts + duration)
        })
        .next_back()
        .expect("ffprobe decoded a frame duration");
    println!(
        "ffprobe decoded video end {measured:.6} s; active {:.6} s",
        active as f64 / 10_000_000.0
    );
    assert!((measured - active as f64 / 10_000_000.0).abs() <= 0.001);
}

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn check_packets(clip: &Path, track: &mdcap_mux::movie::Track) {
    assert!(
        track
            .entry
            .windows(15)
            .any(|field| field == b"colrnclx\0\x01\0\x0d\0\x01\0")
    );
    let packets = checked(
        media_tool("ffprobe.exe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "packet=pts,dts,flags",
                "-of",
                "csv=p=0",
            ])
            .arg(clip)
            .output()
            .unwrap(),
    );
    let packets: Vec<_> = packets.lines().collect();
    assert_eq!(packets.len(), track.samples.len());
    for (packet, sample) in packets.iter().zip(&track.samples) {
        let mut fields = packet.split(',');
        let pts = fields.next().unwrap().parse::<u64>().unwrap();
        let dts = fields.next().unwrap().parse::<u64>().unwrap();
        assert_eq!(pts, dts);
        assert!(
            pts.abs_diff(sample.time) <= 1,
            "packet at {pts}, index at {}",
            sample.time
        );
        assert_eq!(fields.next().unwrap().starts_with('K'), sample.key);
    }
    let stream = checked(media_tool("ffprobe.exe").args([
        "-v", "error", "-select_streams", "v:0", "-count_frames", "-show_entries",
        "stream=codec_name,time_base,color_range,color_space,color_transfer,color_primaries,nb_read_frames",
        "-of", "default=nw=1",
    ]).arg(clip).output().unwrap());
    for field in [
        "codec_name=h264",
        "time_base=1/90000",
        "color_range=tv",
        "color_space=bt709",
        "color_transfer=iec61966-2-1",
        "color_primaries=bt709",
    ] {
        assert!(stream.lines().any(|line| line == field), "{stream}");
    }
    assert!(
        stream.lines().any(|line| line
            .strip_prefix("nb_read_frames=")
            .and_then(|n| n.parse().ok())
            == Some(track.samples.len())),
        "{stream}"
    );
}

fn verify_checkpoint_keys(track: &mdcap_mux::movie::Track, through: u64) {
    assert!(track.samples[0].key);
    for checkpoint in (0..)
        .map(checkpoint_at)
        .map(|time| time * 9 / 1000)
        .take_while(|&time| time <= through)
    {
        assert!(
            track.samples.iter().any(
                |sample| sample.key && (checkpoint..checkpoint + 13_500).contains(&sample.time)
            ),
            "no key near {checkpoint}: {:?}",
            track
                .samples
                .iter()
                .filter(|sample| sample.key)
                .map(|sample| sample.time)
                .collect::<Vec<_>>()
        );
    }
}

fn display_id() -> u64 {
    mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap()
        .id
}

#[test]
#[ignore = "requires Windows display enumeration"]
fn held_journal_fails_reservation_with_a_deadline() {
    let mut recorder = Recorder::spawn();
    let selection = recorder.arm(display_id(), None);
    let lock = recorder.hold_journal();
    let start = Instant::now();
    recorder.accept(selection);
    assert_eq!(recorder.request(Command::Snapshot).phase, Phase::Starting);
    let failed = recorder.until(|s| s.phase == Phase::Failed);
    assert!((Duration::from_secs(4)..Duration::from_secs(8)).contains(&start.elapsed()));
    assert!(failed.capture_id.is_none());
    assert!(
        matches!(failed.reason, Some(Reason::Diagnostic { operation, detail, .. })
        if operation == "reserve" && detail.contains("Timed out waiting"))
    );
    recorder.disconnect_and_wait();
    drop(lock);
    assert!(unfinished_recordings(&recorder.root).unwrap().is_empty());
}

#[test]
#[ignore = "requires Windows display enumeration"]
fn stop_while_starting_discards_the_reservation() {
    let mut recorder = Recorder::spawn();
    let selection = recorder.arm(display_id(), None);
    let lock = recorder.hold_journal();
    recorder.accept(selection);
    assert_eq!(recorder.request(Command::Snapshot).phase, Phase::Starting);
    assert_eq!(
        recorder
            .request(Command::SetDesired {
                selection,
                desired: DesiredState::Stopped,
            })
            .phase,
        Phase::Stopping
    );
    drop(lock);
    let status = recorder.until(|s| s.phase == Phase::Discarded);
    assert_eq!(status.reason, None);
    let capture_id = status.capture_id.unwrap();
    assert!(
        recorder
            .records()
            .iter()
            .any(|r| matches!(r, Record::Deleted { id, .. } if *id == capture_id))
    );
    assert!(find_file(&recorder.root, "meta.txt").is_none());
    assert!(find_file(&recorder.root, CLIP_FILE).is_none());
    assert!(find_file(&recorder.root, PART_FILE).is_none());
    assert!(unfinished_recordings(&recorder.root).unwrap().is_empty());
    recorder.disconnect_and_wait();
}

#[test]
#[ignore = "requires a Windows desktop, a hardware H.264 MFT and ffprobe"]
fn live_display_accept_stop() {
    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    let (_, _, watched) = mdcap_capture::recording_display_mode(display.rect).unwrap();
    assert!(matches!(
        watched.unwrap().sample(),
        mdcap_capture::RecordingDisplaySample::Present { .. }
    ));
    let mut recorder = Recorder::spawn();
    let selection = recorder.start(display.id, None);
    thread::sleep(Duration::from_secs(10));
    recorder.request(Command::SetDesired {
        selection,
        desired: DesiredState::Stopped,
    });
    let done = recorder.until(|s| s.phase == Phase::Finished);
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    assert!(find_file(&recorder.root, PART_FILE).is_none());
    let index = read_index(&mut File::open(&clip).unwrap()).unwrap();
    let track = index.video().unwrap();
    check_packets(&clip, track);
    verify_checkpoint_keys(track, 810_000);
    assert_eq!(
        (track.width, track.height),
        (display.rect.w as u32, display.rect.h as u32)
    );
    let duration = track.end() as f64 / f64::from(track.timescale);
    assert!((9.9..10.6).contains(&duration), "{duration}");
    assert!(track.samples.len() as f64 / duration <= 31.0);
    assert_eq!(done.durable.end_100ns, track.end_100ns() as u64);
    let recorded_drops = recorder
        .records()
        .into_iter()
        .find_map(|record| match record {
            Record::Finished { id, extra, .. } if Some(id) == done.capture_id => Some(extra),
            _ => None,
        })
        .unwrap();
    let counts = [
        "encoder_credit",
        "encoder_surface",
        "encoder_key_wait",
        "disk",
        "capture",
        "mux",
    ]
    .map(|cause| {
        let key = format!("drop_{cause}=");
        recorded_drops
            .iter()
            .find_map(|field| field.strip_prefix(&key))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    });
    assert_eq!(counts.into_iter().sum::<u64>(), done.dropped_frames);
    assert!(done.durable.fragments >= 11, "{:?}", done.durable);
    assert!(
        track
            .samples
            .windows(2)
            .all(|s| s[0].time + u64::from(s[0].duration) == s[1].time)
    );
    println!(
        "display {}x{}, {:.3}s, {} frames, {:.2} fps, {} drops, {} bytes, {} durable fragments",
        track.width,
        track.height,
        duration,
        track.samples.len(),
        track.samples.len() as f64 / duration,
        done.dropped_frames,
        fs::metadata(&clip).unwrap().len(),
        done.durable.fragments,
    );
    recorder.disconnect_and_wait();
    let id = done.capture_id.unwrap();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let exports: Vec<_> = recorder
            .records()
            .into_iter()
            .filter_map(|record| match record {
                Record::Exported {
                    id: actual, path, ..
                } if actual == id => Some(PathBuf::from(path)),
                _ => None,
            })
            .collect();
        if let [export] = exports.as_slice() {
            use std::os::windows::fs::MetadataExt;
            assert_eq!(
                export.parent().unwrap().canonicalize().unwrap(),
                recorder.root.join("exports").canonicalize().unwrap()
            );
            assert_eq!(fs::metadata(export).unwrap().file_attributes() & 2, 0);
            assert_eq!(fs::read(export).unwrap(), fs::read(&clip).unwrap());
            break;
        }
        assert!(exports.is_empty(), "multiple exports for {id}: {exports:?}");
        assert!(Instant::now() < deadline, "completion did not export {id}");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
#[ignore = "requires a Windows desktop, a hardware H.264 MFT and ffprobe"]
fn live_odd_region_kill_leaves_acked_prefix() {
    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    let region = Rect::new(17, 19, 641, 479);
    let mut recorder = Recorder::spawn();
    recorder.start(display.id, Some(region));
    let status = recorder.until(|s| s.durable.fragments >= 4);
    let live = unfinished_recordings(&recorder.root).unwrap();
    assert!(
        live.iter()
            .any(|entry| entry.leased && Some(entry.id) == status.capture_id)
    );
    recorder.child.kill().unwrap();
    recorder.child.wait().unwrap();
    let part = find_file(&recorder.root, PART_FILE).unwrap();
    assert!(find_file(&recorder.root, CLIP_FILE).is_none());
    let entries = unfinished_recordings(&recorder.root).unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| !entry.leased && entry.journaled && Some(entry.id) == status.capture_id)
    );
    let index = read_fragmented_index(&mut File::open(&part).unwrap()).unwrap();
    let track = index.movie.video().unwrap();
    assert!(index.fragments as u64 >= status.durable.fragments);
    assert!(index.whole_end >= status.durable.bytes);
    assert!(
        track.end().abs_diff(status.durable.end_100ns * 9 / 1000) <= 1
            || index.fragments as u64 > status.durable.fragments
    );
    assert_eq!((track.width, track.height), (641, 479));
    assert_eq!(&track.entry[32..36], &[0x02, 0x82, 0x01, 0xe0]); // 642 × 480 coded
    assert!(track.entry.windows(4).any(|field| field == b"clap"));
    verify_checkpoint_keys(track, 90_000);
    // Only hand the verified prefix to external tools, even if termination tore the tail.
    let prefix = recorder.root.join("prefix.mp4");
    io::copy(
        &mut File::open(&part).unwrap().take(index.whole_end),
        &mut File::create(&prefix).unwrap(),
    )
    .unwrap();
    check_packets(&prefix, track);
    println!(
        "killed region: {} recoverable fragments, {} frames, {} bytes",
        index.fragments,
        track.samples.len(),
        index.whole_end
    );
}

#[test]
#[ignore = "requires a Windows desktop and a hardware H.264 MFT"]
fn broken_pipe_keeps_recording_until_an_explicit_discard() {
    let mut recorder = Recorder::spawn();
    let selection = recorder.start(display_id(), Some(Rect::new(17, 19, 641, 479)));
    let progress = recorder.until(|s| s.durable.fragments >= 2);
    let pending = recorder.request(Command::RequestDiscard { selection });
    let confirmation = pending.discard_confirmation.unwrap();
    let part = find_file(&recorder.root, PART_FILE).unwrap();
    let notes = part.with_file_name("notes.txt");
    fs::write(&notes, b"user-owned").unwrap();

    recorder.disconnect();
    let before = fs::metadata(&part)
        .expect("the part must survive a broken pipe")
        .len();
    let deadline = Instant::now() + TIMEOUT;
    while fs::metadata(&part)
        .expect("the part must survive a broken pipe")
        .len()
        <= before
    {
        assert!(
            Instant::now() < deadline,
            "recording did not advance without a client"
        );
        thread::sleep(Duration::from_millis(20));
    }
    recorder.connect();
    let snapshot = recorder.request(Command::Snapshot);
    assert_eq!(snapshot.phase, Phase::Running);
    assert_eq!(snapshot.capture_id, progress.capture_id);
    assert_eq!(snapshot.discard_confirmation, Some(confirmation));
    assert!(
        !recorder
            .records()
            .iter()
            .any(|r| matches!(r, Record::Deleted { .. }))
    );

    recorder.request(Command::AnswerDiscard {
        selection,
        confirmation,
        confirm: true,
    });
    recorder.until(|s| s.phase == Phase::Discarded);
    recorder.disconnect_and_wait();
    assert!(
        recorder
            .records()
            .iter()
            .any(|r| matches!(r, Record::Deleted { id, .. }
        if Some(*id) == progress.capture_id))
    );
    assert!(!part.exists());
    assert!(find_file(&recorder.root, CLIP_FILE).is_none());
    assert!(unfinished_recordings(&recorder.root).unwrap().is_empty());
    assert_eq!(fs::read(notes).unwrap(), b"user-owned");
}

// Exercises the recorder's own windows, with a second recorder observing the region frame.
#[test]
#[ignore = "live desktop, hardware H.264 and bundled FFmpeg required"]
fn live_controls_are_excluded_and_do_not_activate() {
    use windows::{
        Win32::{
            Foundation::*,
            Graphics::Gdi::*,
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
                WindowsAndMessaging::*,
            },
        },
        core::w,
    };
    unsafe extern "system" fn witness_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
    unsafe fn bar_for(pid: u32) -> HWND {
        unsafe {
            let deadline = Instant::now() + TIMEOUT;
            loop {
                let mut after = HWND::default();
                while let Ok(hwnd) = FindWindowExW(None, Some(after), w!("mdcap record-bar"), None)
                {
                    let mut owner = 0;
                    GetWindowThreadProcessId(hwnd, Some(&mut owner));
                    if owner == pid {
                        return hwnd;
                    }
                    after = hwnd;
                }
                assert!(Instant::now() < deadline, "bar not shown for {pid}");
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
    unsafe fn rect(hwnd: HWND) -> RECT {
        unsafe {
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r).unwrap();
            r
        }
    }
    const STOP: &str = "stop";
    const DISCARD: &str = "discard";
    const PAUSE: &str = "pause";
    const KEEP: &str = "keep";
    const THROW: &str = "throw";
    /// Where the bar says a control is, as presented, once it offers it.
    unsafe fn point(hwnd: HWND, control: &str) -> (usize, usize) {
        let name = windows::core::HSTRING::from(format!("mdcap.control.{control}"));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let value = unsafe { GetPropW(hwnd, &name) }.0 as usize;
            if value > 0 {
                return ((value - 1) & 0xffff, (value - 1) >> 16);
            }
            assert!(Instant::now() < deadline, "{control} is not offered");
            thread::sleep(Duration::from_millis(10));
        }
    }
    unsafe fn click(hwnd: HWND, control: &str) {
        unsafe {
            let (x, y) = point(hwnd, control);
            let _ = SendMessageW(
                hwnd,
                WM_LBUTTONDOWN,
                Some(WPARAM(0)),
                Some(LPARAM(((y << 16) | x) as isize)),
            );
            let _ = SendMessageW(
                hwnd,
                WM_LBUTTONUP,
                Some(WPARAM(0)),
                Some(LPARAM(((y << 16) | x) as isize)),
            );
        }
    }
    fn green_frames(clip: &Path, crop: (i32, i32, i32, i32), from: f64, duration: f64) {
        let (x, y, w, h) = crop;
        let result = media_tool("ffmpeg.exe")
            .args(["-v", "error", "-i"])
            .arg(clip)
            .args([
                "-ss",
                &format!("{from:.3}"),
                "-t",
                &format!("{duration:.3}"),
                "-vf",
                &format!("crop={w}:{h}:{x}:{y},format=rgb24"),
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let size = (w * h * 3) as usize;
        assert!(result.stdout.len() >= size, "no decoded frames");
        for (index, frame) in result.stdout.chunks_exact(size).enumerate() {
            let green = frame
                .as_chunks::<3>()
                .0
                .iter()
                .filter(|p| {
                    p[0] < 55
                        && p[1] > 60
                        && p[1] > p[0].saturating_add(30)
                        && p[1] > p[2].saturating_add(30)
                })
                .count();
            assert!(
                green * 10 >= (w * h) as usize * 9,
                "frame {index}: {green} green pixels of {} at {crop:?}, first {:?}",
                w * h,
                &frame[..3]
            );
        }
    }
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let display = mdcap_capture::displays()
            .unwrap()
            .into_iter()
            .find(|d| d.id != 0 && d.rect.w >= 800 && d.rect.h >= 600)
            .unwrap();
        let d = display.rect;
        let foreground = GetForegroundWindow();
        let instance = GetModuleHandleW(None).unwrap().into();
        let brush = CreateSolidBrush(COLORREF(0x0000c000));
        let class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: w!("mdcap-r19b-green"),
            lpfnWndProc: Some(witness_proc),
            hbrBackground: brush,
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&class), 0);
        let witness = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("mdcap-r19b-green"),
            w!(""),
            WS_POPUP,
            d.x,
            d.y,
            d.w,
            d.h,
            None,
            None,
            Some(instance),
            None,
        )
        .unwrap();
        let _ = ShowWindow(witness, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(witness);
        thread::sleep(Duration::from_millis(500));
        assert_eq!(GetForegroundWindow(), foreground);
        let mut display_recorder = Recorder::spawn();
        let _display_selection = display_recorder.start(display.id, None);
        let display_bar = bar_for(display_recorder.child.id());
        let display_bar_rect = rect(display_bar);
        let region = Rect::new(
            (d.w / 4) & !1,
            (d.h / 4) & !1,
            (d.w / 2) & !1,
            (d.h / 3) & !1,
        );
        let mut region_recorder = Recorder::spawn_logged();
        let _region_selection = region_recorder.start(display.id, Some(region));
        let region_bar = bar_for(region_recorder.child.id());
        let region_bar_rect = rect(region_bar);
        assert!(IsWindowVisible(display_bar).as_bool());
        assert!(IsWindowVisible(region_bar).as_bool());
        let mut affinity = 0u32;
        GetWindowDisplayAffinity(display_bar, &mut affinity).unwrap();
        assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0);
        let mut after = HWND::default();
        let mut edges = 0;
        while let Ok(edge) = FindWindowExW(None, Some(after), w!("mdcap record-edge"), None) {
            let mut owner = 0;
            GetWindowThreadProcessId(edge, Some(&mut owner));
            if owner == region_recorder.child.id() {
                assert!(IsWindowVisible(edge).as_bool());
                let style = WINDOW_EX_STYLE(GetWindowLongPtrW(edge, GWL_EXSTYLE) as u32);
                assert!(style.contains(
                    WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST
                ));
                GetWindowDisplayAffinity(edge, &mut affinity).unwrap();
                assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0);
                edges += 1;
            }
            after = edge;
        }
        assert_eq!(edges, 4);
        let screen = GetDC(None);
        let witness_pixel = GetPixel(screen, d.x + 40, d.y + 40);
        let _ = ReleaseDC(None, screen);
        assert!(
            (witness_pixel.0 >> 8 & 255) > 60,
            "witness must be visible: {witness_pixel:?}"
        );
        let from =
            display_recorder.request(Command::Snapshot).elapsed_100ns as f64 / 10_000_000.0 + 0.5;
        thread::sleep(Duration::from_secs(3));
        let actual = GetForegroundWindow();
        if actual != foreground {
            let mut class = [0u16; 256];
            let len = GetClassNameW(actual, &mut class) as usize;
            let mut pid = 0;
            GetWindowThreadProcessId(actual, Some(&mut pid));
            panic!(
                "foreground changed from {foreground:?} to {actual:?}, class {:?}, pid {pid}",
                String::from_utf16_lossy(&class[..len])
            );
        }
        assert_eq!(
            SendMessageW(
                region_bar,
                WM_MOUSEACTIVATE,
                Some(WPARAM(0)),
                Some(LPARAM(0))
            ),
            LRESULT(MA_NOACTIVATE as isize)
        );
        click(region_bar, PAUSE);
        region_recorder.until(|s| s.phase == Phase::Paused);
        let deadline = Instant::now() + TIMEOUT;
        while !region_recorder
            .log()
            .contains("record: pause source frames")
        {
            assert!(Instant::now() < deadline, "pause checkpoint did not finish");
            thread::sleep(Duration::from_millis(20));
        }
        // The checkpoint notification follows the log entry on the recorder thread.
        thread::sleep(Duration::from_millis(300));
        let paused = region_recorder.request(Command::Snapshot);
        assert_eq!(paused.phase, Phase::Paused);
        thread::sleep(Duration::from_secs(1));
        assert_eq!(
            region_recorder.request(Command::Snapshot).elapsed_100ns,
            paused.elapsed_100ns
        );
        click(region_bar, PAUSE);
        let resumed = region_recorder.until(|s| s.phase == Phase::Running);
        region_recorder.until(|s| s.elapsed_100ns > resumed.elapsed_100ns);
        // Allow the controls thread to present the resumed state before the next click.
        thread::sleep(Duration::from_millis(350));
        assert_eq!(GetForegroundWindow(), foreground);
        click(region_bar, DISCARD);
        let confirming = region_recorder.until(|s| s.discard_confirmation.is_some());
        assert_eq!(confirming.phase, Phase::Running);
        click(region_bar, THROW);
        let guarded = region_recorder.request(Command::Snapshot);
        assert_eq!(guarded.phase, Phase::Running);
        assert!(guarded.discard_confirmation.is_some());
        thread::sleep(Duration::from_millis(350));
        click(region_bar, KEEP);
        region_recorder.until(|s| s.discard_confirmation.is_none());
        thread::sleep(Duration::from_millis(350));
        assert_eq!(GetForegroundWindow(), foreground);
        region_recorder.disconnect();
        thread::sleep(Duration::from_millis(100));
        click(region_bar, STOP);
        region_recorder.disconnect_and_wait();
        // A whole display's bar rests by now; the pointer opens it.
        let _ = SendMessageW(
            display_bar,
            WM_MOUSEMOVE,
            Some(WPARAM(0)),
            Some(LPARAM((10 << 16) | 10)),
        );
        point(display_bar, STOP);
        thread::sleep(Duration::from_millis(350));
        click(display_bar, STOP);
        display_recorder.until(|s| s.phase == Phase::Finished);
        assert_eq!(GetForegroundWindow(), foreground);
        let clip = find_file(&display_recorder.root, CLIP_FILE).unwrap();
        let pill = (
            display_bar_rect.left - d.x + 4,
            display_bar_rect.top - d.y + 4,
            8,
            8,
        );
        green_frames(&clip, pill, from, 1.0);
        green_frames(&clip, (region.x + 20, region.y - 2, 16, 2), from, 1.0);
        green_frames(
            &clip,
            (
                region_bar_rect.left - d.x + 4,
                region_bar_rect.top - d.y + 4,
                8,
                8,
            ),
            from,
            1.0,
        );
        let region_clip = find_file(&region_recorder.root, CLIP_FILE).unwrap();
        // Region recording itself remains the unobscured green witness.
        green_frames(&region_clip, (20, 20, 8, 8), 0.5, 1.0);
        println!(
            "pill={display_bar_rect:?} region bar={region_bar_rect:?} frame={region:?}; local discard/cancel and stop passed"
        );
        display_recorder.disconnect_and_wait();
        let _ = DestroyWindow(witness);
        let _ = UnregisterClassW(w!("mdcap-r19b-green"), Some(instance));
        let _ = DeleteObject(brush.into());
    }
}
