use super::*;
use mdcap_library::{FreeSpace, LOW_DISK_BYTES, START_FREE_BYTES, SystemFreeSpace};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::os::windows::io::AsRawHandle;
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{GetDiskFreeSpaceExW, GetFinalPathNameByHandleW, VOLUME_NAME_GUID},
    System::Threading::GetProcessHandleCount,
};
use windows::core::PCWSTR;

const DISK_FULL: [i32; 2] = [39, 112];

#[test]
#[ignore = "R26 evidence; requires the interactive desktop and release recorder"]
fn evidence() {
    let mode = std::env::var("MDCAP_R26_STAGE").unwrap();
    let output = PathBuf::from(std::env::var_os("MDCAP_R26_OUT").unwrap());
    assert!(output.is_absolute() && output.is_dir());
    match mode.as_str() {
        "native" | "hdr" | "long-take" => display_take(&output, &mode),
        "first-flush" => crash(&output, 1, false),
        "second-flush" => crash(&output, 2, false),
        "steady" => crash(&output, 8, false),
        "paused" => crash(&output, 3, true),
        "disk-start-refused" | "low-disk" | "short-scratch" | "enospc" => disk_take(&output, &mode),
        "r19c-deferred" => super::r19c::deferred(&output),
        "gpu-held-precheck" => {
            let hdr = mdcap_capture::Warm::hdr_outputs().unwrap();
            if hdr.is_empty() {
                println!("R26_RESULT=SKIPPED No enabled HDR output; this PC only");
                return;
            }
            assert!(
                hdr.contains(&Rect::new(0, 0, 3440, 1440)),
                "the held-frame script needs the reference HDR output at 3440x1440, origin (0, 0); found {hdr:?}"
            );
            let (hz, _, _) =
                mdcap_capture::recording_display_mode(Rect::new(0, 0, 3440, 1440)).unwrap();
            println!("R26_MODE=3440x1440 @ {hz} Hz, HDR on");
            if hz != 143 {
                println!("R26_RESULT=SKIPPED GPU-held reference phase requires 143 Hz");
            }
        }
        _ => panic!("unknown stage {mode}"),
    }
}

fn options(rate: FrameRate) -> Options {
    Options {
        frame_rate: rate,
        cursor: false,
        countdown: false,
        ..Options::default()
    }
}

pub(super) fn start(
    recorder: &mut Recorder,
    display: u64,
    region: Option<Rect>,
    rate: FrameRate,
) -> Selection {
    let selection = recorder.arm(display, region);
    recorder.accept_with(selection, options(rate));
    recorder.until(|s| s.phase == Phase::Running);
    selection
}

pub(super) fn stop(recorder: &mut Recorder, selection: Selection) -> Status {
    let reply = desire(recorder, selection, DesiredState::Stopped);
    if reply.phase == Phase::Finished {
        reply
    } else {
        recorder.until(|s| s.phase == Phase::Finished)
    }
}

fn native_output(hdr: bool) -> Option<mdcap_capture::Display> {
    let displays = mdcap_capture::displays().unwrap();
    if hdr {
        let outputs = mdcap_capture::Warm::hdr_outputs().unwrap();
        if outputs.is_empty() {
            return None;
        }
        return Some(
            displays
                .into_iter()
                .find(|d| d.id != 0 && outputs.contains(&d.rect))
                .expect("HDR output has no matching recorder display ID"),
        );
    }
    Some(
        displays
            .iter()
            .find(|d| d.id != 0 && d.rect.x == 0 && d.rect.y == 0)
            .or_else(|| displays.iter().find(|d| d.id != 0))
            .copied()
            .expect("no usable recorder display"),
    )
}

struct Motion {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<thread::JoinHandle<u64>>,
}

impl Motion {
    fn start(rect: Rect) -> Self {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let (ready, started) = mpsc::channel();
        let thread = thread::spawn(move || {
            let window = window::TestWindow::open(rect.x + 28, rect.y + 30, true);
            ready.send(()).unwrap();
            let mut frames = 0;
            while !running.load(Ordering::Relaxed) {
                window.flash(frames % 2 != 0);
                unsafe { windows::Win32::Graphics::Dwm::DwmFlush() }.unwrap();
                frames += 1;
            }
            frames
        });
        let motion = Self {
            stop,
            thread: Some(thread),
        };
        started.recv_timeout(TIMEOUT).unwrap();
        motion
    }

    fn finish(&mut self) -> u64 {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.thread
            .take()
            .map_or(0, |handle| handle.join().unwrap_or(0))
    }
}

impl Drop for Motion {
    fn drop(&mut self) {
        self.finish();
    }
}

fn process_sample(child: &Child) -> (f64, u64) {
    let (private, cpu) = mdcap_capture::process_usage(child.id()).unwrap();
    (cpu as f64 / 10_000_000., private as u64)
}

fn p95(values: &mut [f64]) -> f64 {
    assert!(!values.is_empty());
    values.sort_by(f64::total_cmp);
    values[(values.len() * 95).div_ceil(100) - 1]
}

fn slope(points: &[(f64, f64)]) -> f64 {
    let n = points.len() as f64;
    let (x, y, xy, xx) = points
        .iter()
        .fold((0., 0., 0., 0.), |(x, y, xy, xx), &(t, v)| {
            (x + t, y + v, xy + t * v, xx + t * t)
        });
    (n * xy - x * y) / (n * xx - x * x)
}

#[test]
fn r26_statistics_use_nearest_rank_and_elapsed_time() {
    let mut data: Vec<f64> = (1..=100).rev().map(f64::from).collect();
    assert_eq!(p95(&mut data), 95.);
    assert_eq!(p95(&mut [1., 3., 2.]), 3.);
    assert_eq!(slope(&[(0., 9.), (1., 7.), (3., 3.)]), -2.);
}

fn media_index(path: &Path) -> (mdcap_mux::movie::Movie, bool) {
    let mut file = File::open(path).unwrap();
    match read_index(&mut file) {
        Ok(movie) if movie.video().is_some_and(|v| !v.samples.is_empty()) => (movie, false),
        _ => {
            let fragmented = read_fragmented_index(&mut file).unwrap();
            assert!(fragmented.fragments > 0);
            assert_eq!(
                fragmented.whole_end,
                file.metadata().unwrap().len(),
                "torn published tail"
            );
            (fragmented.movie, true)
        }
    }
}

fn write_media_evidence(
    recorder: &Recorder,
    id: mdcap_model::ids::CaptureId,
    clip: &Path,
    output: &Path,
    movie: &mdcap_mux::movie::Movie,
) {
    use mdcap_mux::movie::{Kind, to_100ns};
    let (journal_ms, journal_bytes) = recorder
        .records()
        .into_iter()
        .find_map(|record| match record {
            Record::Finished {
                id: actual,
                duration_ms,
                bytes,
                ..
            } if actual == id => Some((duration_ms, bytes)),
            _ => None,
        })
        .expect("the published clip has no Finished journal entry");
    assert_eq!(journal_bytes, fs::metadata(clip).unwrap().len());
    let mut evidence = File::create(output.join("media-expectation.csv")).unwrap();
    writeln!(
        evidence,
        "capture_id,journal_duration_ms,journal_bytes,stream_kind,packets,start_100ns,end_100ns"
    )
    .unwrap();
    for track in &movie.tracks {
        let kind = match track.kind {
            Kind::Video => "video",
            Kind::Audio => "audio",
        };
        let start = track
            .samples
            .first()
            .expect("published track has no packets")
            .time;
        writeln!(
            evidence,
            "{},{journal_ms},{journal_bytes},{kind},{},{},{}",
            id.to_text(),
            track.samples.len(),
            to_100ns(start, track.timescale),
            track.presentation_end_100ns()
        )
        .unwrap();
    }
    fs::write(output.join("clip-path.txt"), clip.to_str().unwrap()).unwrap();
}

fn display_take(output: &Path, mode: &str) {
    let hdr = mode == "hdr";
    let long = mode == "long-take";
    let Some(display) = native_output(hdr) else {
        println!("R26_RESULT=SKIPPED No enabled HDR output");
        return;
    };
    let (hz, white, _) = mdcap_capture::recording_display_mode(display.rect).unwrap();
    let output_hdr = mdcap_capture::Warm::hdr_outputs()
        .unwrap()
        .contains(&display.rect);
    let mode_summary = format!(
        "{}x{} @ {hz} Hz, HDR {output_hdr}",
        display.rect.w, display.rect.h
    );
    println!("R26_MODE={mode_summary}");
    println!(
        "display={:?} refresh={hz} Hz HDR case={hdr} SDR white={white:?}",
        display.rect
    );
    let mut motion = Motion::start(display.rect);
    let mut recorder = Recorder::spawn_in(Some(output.join("library")), true);
    let selection = recorder.arm(display.id, None);
    let accepted_at = Instant::now();
    recorder.accept_with(selection, options(FrameRate::Display));
    recorder.until(|s| s.phase == Phase::Running);
    let clock = Instant::now();
    let duration = Duration::from_secs(if hdr {
        15
    } else if long {
        1800
    } else {
        600
    });
    let interval = if long {
        Duration::from_secs(10)
    } else {
        Duration::from_millis(100)
    };
    let mut next = Duration::ZERO;
    let (initial_cpu, _) = process_sample(&recorder.child);
    let mut data = File::create(output.join("recording-samples.csv")).unwrap();
    writeln!(
        data,
        "seconds,cpu_seconds,private_bytes,elapsed_100ns,durable_100ns,fragments,drops,lag_seconds,handles"
    )
    .unwrap();
    let mut lag = Vec::new();
    let mut memory = Vec::new();
    let mut cpu = Vec::new();
    let mut handles = Vec::new();
    let mut first = None;
    let tail = loop {
        let now = clock.elapsed();
        if now >= next {
            let status = recorder.request(Command::Snapshot);
            assert_eq!(status.phase, Phase::Running, "{status:?}");
            let time = clock.elapsed().as_secs_f64();
            let (used, private) = process_sample(&recorder.child);
            let handle_field = if long {
                let mut count = 0;
                // The owned process handle stays live until Recorder is dropped.
                unsafe {
                    GetProcessHandleCount(HANDLE(recorder.child.as_raw_handle()), &mut count)
                }
                .unwrap();
                handles.push((time, f64::from(count)));
                count.to_string()
            } else {
                String::new()
            };
            if status.durable.fragments > 0 && first.is_none() {
                first = Some((time, status.durable.fragments));
            }
            let age = (time - status.durable.end_100ns as f64 / 10_000_000.).max(0.);
            writeln!(
                data,
                "{time:.6},{used:.6},{private},{},{},{},{},{age:.6},{handle_field}",
                status.elapsed_100ns,
                status.durable.end_100ns,
                status.durable.fragments,
                status.dropped_frames
            )
            .unwrap();
            memory.push((time, private as f64));
            cpu.push((time, used));
            if !long && time >= 5. {
                lag.push(age);
            }
            if now >= duration {
                break status;
            }
            next = (next + interval).min(duration);
        }
        match recorder
            .incoming
            .recv_timeout(next.saturating_sub(clock.elapsed()))
        {
            Ok(FromRecorder::Status(status)) if status.durable.fragments > 0 && first.is_none() => {
                first = Some((clock.elapsed().as_secs_f64(), status.durable.fragments));
            }
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("{e}"),
        }
    };
    let (final_cpu, _) = process_sample(&recorder.child);
    let wall = clock.elapsed().as_secs_f64();
    let motion_frames = motion.finish();
    let done = stop(&mut recorder, selection);
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let (movie, fragmented) = media_index(&clip);
    write_media_evidence(&recorder, done.capture_id.unwrap(), &clip, output, &movie);
    let track = movie.video().unwrap();
    assert_eq!(
        (track.width, track.height),
        (display.rect.w as u32, display.rect.h as u32)
    );
    assert!(track.presentation_end_100ns() as f64 / 10_000_000. >= duration.as_secs_f64() - 0.5);
    assert!(
        track
            .entry
            .windows(15)
            .any(|f| f == b"colrnclx\0\x01\0\x0d\0\x01\0")
    );
    if long {
        let window_start = memory.last().unwrap().0 - 600.;
        let from = memory.partition_point(|sample| sample.0 < window_start);
        let report = format!(
            "sample_count={} wall_seconds={wall:.3}\nfull_private_bytes_per_min={:.3}\nlast_10_min_private_bytes_per_min={:.3}\nfull_handles_per_min={:.3}\nlast_10_min_handles_per_min={:.3}\n",
            memory.len(),
            slope(&memory) * 60.,
            slope(&memory[from..]) * 60.,
            slope(&handles) * 60.,
            slope(&handles[from..]) * 60.
        );
        fs::write(output.join("memory-trend.txt"), &report).unwrap();
        print!("{report}");
        println!(
            "R26_RESULT=REVIEW 30-minute display-only resource trend (sound off); see memory-trend.txt and recording-samples.csv"
        );
        return;
    }
    let (first_time, first_count) = first.expect("no first video flush observed");
    assert_eq!(
        first_count, 1,
        "first observed video acknowledgement was coalesced"
    );
    let p95 = p95(&mut lag);
    let core = 100. * (final_cpu - initial_cpu) / wall;
    let log = recorder.log();
    let counters = log
        .lines()
        .find(|line| line.contains("WGC coalesces"))
        .expect("capture pipeline counters");
    println!("{counters}");
    let first_from_accept = clock.duration_since(accepted_at).as_secs_f64() + first_time;
    println!(
        "first_flush_from_running_s={first_time:.3} first_flush_from_accept_s={first_from_accept:.3} steady_durable_lag_p95_seconds={p95:.3} steady_samples={}; 1.5 s plan target",
        lag.len()
    );
    println!(
        "motion_updates={motion_frames} video_samples={} fragments={} dropped_frames={} fragmented={fragmented}",
        track.samples.len(),
        tail.durable.fragments,
        done.dropped_frames
    );
    println!(
        "total_recorder_cpu_one_core_pct={core:.3} cpu_slope_core_pct={:.3} private_bytes_slope_per_second={:.3}",
        slope(&cpu) * 100.,
        slope(&memory)
    );
    let mut misses = Vec::new();
    if !hdr && p95 > 1.5 {
        misses.push("steady durable lag p95 > 1.5 s");
    }
    let requested_reference = !hdr && std::env::var_os("MDCAP_R26_DESIGN_HARDWARE").is_some();
    let reference = requested_reference
        && output_hdr
        && (display.rect.w, display.rect.h, hz) == (3440, 1440, 143);
    let coalesces: u64 = counters
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .find(|pair| pair[1] == "WGC")
        .unwrap()[0]
        .parse()
        .unwrap();
    if reference && (done.dropped_frames != 0 || coalesces != 0) {
        misses.push("capture/encode/mux drop or WGC coalescing budget");
    }
    println!(
        "DESIGN recording comparison: {}",
        if reference {
            "reference mode"
        } else {
            "other hardware or separate HDR smoke"
        }
    );
    assert!(misses.is_empty(), "{}", misses.join("; "));
    if requested_reference && !reference {
        println!("R26_RESULT=REVIEW Reference comparison requires 3440x1440 @ 143 Hz with HDR");
    } else if reference
        && (core >= 5.
            || motion_frames as f64 / wall < f64::from(hz) * 0.98
            || track.samples.len() as f64 / wall < f64::from(hz) * 0.98)
    {
        println!(
            "R26_RESULT=REVIEW CPU attribution or sustained native-rate workload needs review (see stage log)"
        );
    }
}

// Keep exactly the init segment and the acknowledged moof/mdat pairs. A live
// writer may already have appended another pair before the kill.
fn acknowledged_media(part: &Path, fragments: u64) -> (Cursor<Vec<u8>>, mdcap_mux::movie::Movie) {
    let mut file = File::open(part).unwrap();
    let mut prefix = Vec::new();
    let mut count = 0;
    while count < fragments {
        let mut header = [0; 8];
        file.read_exact(&mut header).unwrap();
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        assert!(
            (8..=64 * 1024 * 1024).contains(&len),
            "unexpected recording box length"
        );
        prefix.extend(header);
        let body = prefix.len();
        prefix.resize(body + len - header.len(), 0);
        file.read_exact(&mut prefix[body..]).unwrap();
        if &header[4..] == b"mdat" {
            count += 1;
        }
    }
    let mut prefix = Cursor::new(prefix);
    let index = read_fragmented_index(&mut prefix).unwrap();
    assert_eq!(index.fragments as u64, fragments);
    (prefix, index.movie)
}

fn assert_media_prefix(
    (source, index): &mut (Cursor<Vec<u8>>, mdcap_mux::movie::Movie),
    clip: &Path,
    published: &mdcap_mux::movie::Movie,
) {
    let mut file = File::open(clip).unwrap();
    for track in &index.tracks {
        if track.samples.is_empty() {
            continue;
        }
        let actual = published
            .tracks
            .iter()
            .find(|t| t.kind == track.kind)
            .unwrap();
        assert_eq!(track.timescale, actual.timescale);
        assert!(actual.samples.len() >= track.samples.len());
        let mut observed = Vec::new();
        let mut expected = Vec::new();
        for (sample, recovered) in track.samples.iter().zip(&actual.samples) {
            assert_eq!((sample.time, sample.size), (recovered.time, recovered.size));
            expected.resize(sample.size as usize, 0);
            observed.resize(sample.size as usize, 0);
            source.seek(SeekFrom::Start(sample.offset)).unwrap();
            file.seek(SeekFrom::Start(recovered.offset)).unwrap();
            source.read_exact(&mut expected).unwrap();
            file.read_exact(&mut observed).unwrap();
            assert!(
                expected == observed,
                "changed {:?} packet at {}",
                track.kind,
                sample.time
            );
        }
    }
}

fn clip_sha256(clip: &Path) -> String {
    let result = Process::new(
        PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/certutil.exe"),
    )
    .args(["-hashfile"])
    .arg(clip)
    .arg("SHA256")
    .output()
    .unwrap();
    assert!(result.status.success(), "{result:?}");
    String::from_utf8_lossy(&result.stdout)
        .lines()
        .map(|line| line.split_whitespace().collect::<String>())
        .find(|line| line.len() == 64 && line.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .expect("missing SHA-256 digest")
}

fn verify_recovery(
    recorder: &Recorder,
    saved: &Status,
    output: &Path,
    prefix: Option<&mut (Cursor<Vec<u8>>, mdcap_mux::movie::Movie)>,
    expect_audio: bool,
) -> PathBuf {
    let id = saved.capture_id.unwrap();
    let mut original = None;
    for pass in 1..=2 {
        let result = Process::new(env!("CARGO_BIN_EXE_mdcap-app"))
            .arg("recover-recordings")
            .arg("--library")
            .arg(&recorder.root)
            .args(["--instance", &recorder.instance, "--no-completion"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        println!(
            "startup recovery pass {pass}: {} stdout={stdout} stderr={}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            result.status.success() && stdout.trim().is_empty(),
            "startup recovery diagnostic"
        );
        let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
        assert!(find_file(&recorder.root, PART_FILE).is_none());
        let (movie, _) = media_index(&clip);
        let video = movie.video().unwrap();
        assert!(
            video.end_100ns() as u64 + 112 >= saved.durable.end_100ns,
            "{saved:?}"
        );
        let finished = recorder
            .records()
            .into_iter()
            .filter(|record| matches!(record, Record::Finished { id: actual, .. } if *actual == id))
            .count();
        assert_eq!(finished, 1);
        let state = clip_sha256(&clip);
        if let Some(before) = &original {
            assert_eq!(&state, before, "recovery replay changed the published clip");
        }
        original = Some(state);
    }
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    fs::write(output.join("capture-id.txt"), id.to_text()).unwrap();
    let (movie, _) = media_index(&clip);
    if let Some(prefix) = prefix {
        assert_media_prefix(prefix, &clip, &movie);
    }
    if expect_audio {
        assert!(
            movie.tracks.iter().any(|track| {
                track.kind == mdcap_mux::movie::Kind::Audio
                    && track.entry.get(4..8) == Some(b"mp4a")
                    && !track.samples.is_empty()
            }),
            "sound-enabled paused take lost its AAC packets"
        );
    }
    fs::write(output.join("recovered-sha256.txt"), original.unwrap()).unwrap();
    write_media_evidence(recorder, id, &clip, output, &movie);
    clip
}

fn crash(output: &Path, fragments: u64, paused: bool) {
    let mut recorder = Recorder::spawn_in(Some(output.join("library")), true);
    let selection = recorder.arm(display_id(), Some(Rect::new(17, 19, 640, 480)));
    let mut settings = options(FrameRate::Fps30);
    if paused {
        // Exercise A/V verification on a short recovered take without
        // changing the baseline workload of either display benchmark.
        settings.sound = mdcap_model::recording::Sound::System;
    }
    recorder.accept_with(selection, settings);
    recorder.until(|s| s.phase == Phase::Running);
    if paused {
        super::audio::play_recovery_test_click();
    }
    let mut saved = recorder.until(|s| s.durable.fragments >= fragments);
    if paused {
        saved = pause_checkpoint(&mut recorder, selection, &saved);
    } else {
        assert_eq!(
            saved.durable.fragments, fragments,
            "missed the requested video flush"
        );
    }
    let part = find_file(&recorder.root, PART_FILE).unwrap();
    let mut prefix = acknowledged_media(&part, saved.durable.fragments);
    recorder.child.kill().unwrap();
    recorder.child.wait().unwrap();
    assert!(find_file(&recorder.root, PART_FILE).is_some());
    assert!(find_file(&recorder.root, CLIP_FILE).is_none());
    println!(
        "killed at phase={:?}, durable={:?}",
        saved.phase, saved.durable
    );
    verify_recovery(&recorder, &saved, output, Some(&mut prefix), paused);
}

fn filler_space(volume: &str, filler: &File, capacity: u64) -> u64 {
    let mut path = [0; 1024];
    // The handle remains open for all allocations. The GUID path cannot fall back
    // to the host directory if the drive's folder mount disappears.
    let len = unsafe {
        GetFinalPathNameByHandleW(HANDLE(filler.as_raw_handle()), &mut path, VOLUME_NAME_GUID)
    } as usize;
    assert!((1..path.len()).contains(&len));
    assert!(
        String::from_utf16(&path[..len])
            .unwrap()
            .to_ascii_lowercase()
            .starts_with(&volume.to_ascii_lowercase())
    );
    let volume: Vec<u16> = volume.encode_utf16().chain([0]).collect();
    let (mut free, mut total) = (0, 0);
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(volume.as_ptr()),
            Some(&mut free),
            Some(&mut total),
            None,
        )
    }
    .unwrap();
    assert!(0 < total && total <= capacity && free <= total);
    free
}

fn fill_to(volume: &str, filler: &File, capacity: u64, target: u64) {
    let free = filler_space(volume, filler, capacity);
    assert!(free > target, "VHD free space {free}, target {target}");
    // At exhaustion NTFS may still need space to grow the filler metadata.
    // Leave a small remainder if the full allocation itself returns disk-full.
    match filler.set_len(free - target) {
        Ok(()) => {}
        Err(error)
            if target == 0
                && error
                    .raw_os_error()
                    .is_some_and(|code| DISK_FULL.contains(&code)) =>
        {
            let remaining = filler_space(volume, filler, capacity);
            let length = filler.metadata().unwrap().len();
            let requested = length
                .checked_add(remaining.saturating_sub(64 << 10))
                .unwrap();
            assert!(requested <= capacity);
            filler.set_len(requested).unwrap();
        }
        Err(error) => panic!("could not allocate VHD filler: {error}"),
    }
    filler.sync_all().unwrap();
    let actual = filler_space(volume, filler, capacity);
    println!("VHD free={actual}, target={target}");
    assert!(
        actual <= target + (64 << 10) && actual >= target.saturating_sub(8 << 20),
        "filler allocation did not constrain the volume"
    );
}

fn disk_take(output: &Path, mode: &str) {
    let volume_id = std::env::var("MDCAP_R26_VOLUME_GUID").expect("dedicated batch VHD required");
    let guid = volume_id
        .strip_prefix(r"\\?\Volume{")
        .and_then(|s| s.strip_suffix("}\\"))
        .unwrap();
    assert!(guid.len() == 36 && guid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
    let volume = PathBuf::from(&volume_id);
    let capacity = (if mode == "disk-start-refused" {
        1536
    } else {
        2560
    }) << 20;
    let token = std::env::var("MDCAP_R26_VHD_TOKEN").unwrap();
    assert_eq!(
        fs::read_to_string(volume.join("mdcap-volume-token")).unwrap(),
        token
    );
    let free = SystemFreeSpace.free_bytes(&volume).unwrap();
    let mut recorder = Recorder::spawn_in(Some(volume.join(mode)), true);
    if mode == "disk-start-refused" {
        assert!(
            free < START_FREE_BYTES,
            "refusal fixture must be below the start gate"
        );
        let selection = recorder.arm(display_id(), Some(Rect::new(17, 19, 640, 480)));
        let reply = recorder.request(Command::Accept {
            selection,
            options: options(FrameRate::Fps30),
        });
        let refused = if reply.phase == Phase::Failed {
            reply
        } else {
            recorder.until(|s| s.phase == Phase::Failed || s.phase == Phase::Running)
        };
        let needed = format!(", {START_FREE_BYTES} needed");
        assert!(
            refused.phase == Phase::Failed
                && matches!(&refused.reason, Some(Reason::Diagnostic { operation, detail, .. })
                    if operation == "free space" && detail.ends_with(&needed)),
            "expected the free-space refusal, got {refused:?}"
        );
        assert!(refused.capture_id.is_none() && refused.durable.bytes == 0);
        assert!(find_file(&recorder.root, PART_FILE).is_none());
        assert!(find_file(&recorder.root, CLIP_FILE).is_none());
        recorder.disconnect_and_wait();
        println!(
            "start gate refused at {free} free bytes: {:?}",
            refused.reason
        );
        return;
    }
    assert!(
        free >= START_FREE_BYTES,
        "mid-take VHD has {free} free bytes, needs {START_FREE_BYTES} at Accept"
    );
    println!("mid-take VHD starts with {free} free bytes (gate {START_FREE_BYTES})");
    let selection = start(
        &mut recorder,
        display_id(),
        Some(Rect::new(17, 19, 640, 480)),
        FrameRate::Fps30,
    );
    let before = recorder.until(|s| s.durable.fragments >= 3);
    let filler_path = volume.join(format!("{mode}.fill"));
    let filler = File::options()
        .write(true)
        .create_new(true)
        .open(&filler_path)
        .unwrap();
    if mode == "enospc" {
        let paused = pause_checkpoint(&mut recorder, selection, &before);
        let part = find_file(&recorder.root, PART_FILE).unwrap();
        let mut prefix = acknowledged_media(&part, paused.durable.fragments);
        fill_to(&volume_id, &filler, capacity, 0);
        desire(&mut recorder, selection, DesiredState::Running);
        let outcome = recorder.until(|s| matches!(s.phase, Phase::Failed | Phase::Finished));
        let stopped_for_low_disk = match (&outcome.phase, &outcome.reason) {
            (
                Phase::Failed,
                Some(Reason::Diagnostic {
                    operation,
                    code: Some(code),
                    ..
                }),
            ) if operation == "write recording" && DISK_FULL.contains(code) => false,
            (Phase::Finished, Some(Reason::DiskLow { free_bytes }))
                if *free_bytes < LOW_DISK_BYTES =>
            {
                true
            }
            _ => panic!("expected a disk-full write or a clean low-disk stop: {outcome:?}"),
        };
        println!("exhausted VHD outcome: {outcome:?}");
        drop(filler);
        fs::remove_file(filler_path).unwrap();
        recorder.disconnect_and_wait();
        let clip = match find_file(&recorder.root, CLIP_FILE) {
            Some(clip) => {
                assert_media_prefix(&mut prefix, &clip, &media_index(&clip).0);
                clip
            }
            None if !stopped_for_low_disk => {
                verify_recovery(&recorder, &paused, output, Some(&mut prefix), false)
            }
            None => panic!("the low-disk stop did not publish a clip"),
        };
        assert!(
            media_index(&clip).0.video().unwrap().end_100ns() as u64 + 112
                >= paused.durable.end_100ns
        );
        fs::copy(clip, output.join("published.mp4")).unwrap();
        if stopped_for_low_disk {
            println!(
                "R26_RESULT=REVIEW Low-disk monitor finalized the take before a write failed; the acknowledged clip was preserved. Actual ENOSPC remains unverified."
            );
        } else {
            println!(
                "R26_MODE=Verified a real disk-full write and preserved the acknowledged clip"
            );
        }
    } else {
        let target = if mode == "short-scratch" {
            32 << 20
        } else {
            LOW_DISK_BYTES - (16 << 20)
        };
        fill_to(&volume_id, &filler, capacity, target);
        let done = recorder.until(|s| s.phase == Phase::Finished);
        assert!(
            matches!(done.reason, Some(Reason::DiskLow { free_bytes }) if free_bytes < LOW_DISK_BYTES)
        );
        let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
        let (movie, fragmented) = media_index(&clip);
        assert!(movie.video().unwrap().end_100ns() as u64 + 112 >= before.durable.end_100ns);
        if mode == "short-scratch" {
            assert!(fragmented, "short scratch published a progressive file");
        }
        println!("automatic stop: {:?}; fragmented={fragmented}", done.reason);
        drop(filler);
        fs::remove_file(filler_path).unwrap();
        fs::copy(clip, output.join("published.mp4")).unwrap();
        recorder.disconnect_and_wait();
    }
    fs::copy(
        recorder.root.join("recorder.log"),
        output.join("recorder.log"),
    )
    .unwrap();
}
