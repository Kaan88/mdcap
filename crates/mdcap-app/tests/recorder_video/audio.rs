use super::*;
use mdcap_capture::Clock;
use mdcap_library::{SystemFreeSpace, recover_recordings};
use mdcap_media::{CaptureSource, Pixel, SourceOptions, Target as MediaTarget, WgcSource};
use mdcap_model::recording::Sound;
use mdcap_mux::movie::{Kind, Movie, to_100ns};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use window::TestWindow;
use windows::Win32::{
    Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_STAGING,
    },
    Media::Audio::*,
    System::Com::*,
};

const RATE: u32 = 48_000;

struct Click {
    trigger: mpsc::Sender<()>,
    due: mpsc::Receiver<i64>,
    render: thread::JoinHandle<Option<f64>>,
}

impl Click {
    fn start(early: bool) -> Self {
        let (ready, started) = mpsc::sync_channel(1);
        let (trigger, requested) = mpsc::channel();
        let (publish, due) = mpsc::sync_channel(1);
        let render = thread::spawn(move || render_click(early, ready, requested, publish));
        started.recv_timeout(TIMEOUT).unwrap();
        Self {
            trigger,
            due,
            render,
        }
    }

    /// Flashes the window when the click reaches the render clock's play position, and
    /// returns the reference A/V offset in 100 ns units: when the click was due on the render
    /// clock minus when the compositor first showed the flash (`probe`).
    fn flash(self, window: &TestWindow, probe: FlashProbe) -> Reference {
        let clock = Clock::new().unwrap();
        self.trigger.send(()).unwrap();
        let due = self.due.recv_timeout(TIMEOUT).unwrap();
        loop {
            let remaining = due - clock.hundred_ns(0, clock.now()) as i64;
            if remaining <= 0 {
                break;
            }
            if remaining > 20_000 {
                thread::sleep(Duration::from_millis(1));
            } else {
                std::hint::spin_loop();
            }
        }
        let requested = clock.hundred_ns(0, clock.now()) as i64;
        window.flash(true);
        let shown = probe.white();
        thread::sleep(Duration::from_millis(350));
        window.flash(false);
        let fitted = self.render.join().unwrap().expect("render clock fit");
        Reference {
            click: fitted.round() as i64,
            requested,
            shown,
        }
    }
}

/// Absolute QPC times (100 ns units) of one flash and click.
struct Reference {
    /// The render clock's play position reached the click.
    click: i64,
    /// The flash was painted (`UpdateWindow` returned).
    requested: i64,
    /// The first composed picture with the flash (WGC `SystemRelativeTime`).
    shown: i64,
}

impl Reference {
    fn offset_ms(&self) -> f64 {
        (self.click - self.shown) as f64 / 10_000.0
    }
}

/// An independent WGC session over a small square of the flash window, the test's own view
/// of when the compositor shows the flash. A GDI paint reaches the screen at the next
/// composition, up to a refresh period (or more) after the paint call returns, so the paint
/// time is not a reference for the picture.
struct FlashProbe {
    white: mpsc::Receiver<i64>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl FlashProbe {
    fn start(x: i32, y: i32) -> Self {
        let (ready, started) = mpsc::sync_channel(1);
        let (send, white) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            thread::spawn(move || probe_flash(Rect::new(x, y, 16, 16), stop, ready, send))
        };
        started.recv_timeout(TIMEOUT).unwrap();
        Self {
            white,
            stop,
            thread: Some(thread),
        }
    }

    fn white(mut self) -> i64 {
        let shown = self
            .white
            .recv_timeout(TIMEOUT)
            .expect("probe saw the flash");
        self.stop.store(true, Ordering::SeqCst);
        self.thread.take().unwrap().join().unwrap();
        shown
    }
}

impl Drop for FlashProbe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn probe_flash(
    rect: Rect,
    stop: Arc<AtomicBool>,
    ready: mpsc::SyncSender<()>,
    white: mpsc::SyncSender<i64>,
) {
    let clock = Clock::new().unwrap();
    let mut source = WgcSource::open(SourceOptions {
        target: MediaTarget::Region(rect),
        pointer: false,
        pixel: Pixel::Bgra8,
        hide_border: true,
    })
    .unwrap();
    let (device, context) = (source.device().clone(), source.context().clone());
    let mut staging = None;
    let mut announced = false;
    while !stop.load(Ordering::SeqCst) {
        let Some(frame) = source.next_frame(Duration::from_millis(20)).unwrap() else {
            continue;
        };
        // SAFETY: The staging texture copies the borrowed frame's description and is mapped
        // for reading only within the row pitch the driver reports.
        let lit = unsafe {
            let staging = staging.get_or_insert_with(|| {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                frame.texture.GetDesc(&mut desc);
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.MiscFlags = 0;
                let mut texture = None;
                device
                    .CreateTexture2D(&desc, None, Some(&mut texture))
                    .unwrap();
                texture.unwrap()
            });
            context.CopyResource(&*staging, &frame.texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&*staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let row = mapped.RowPitch as usize * (frame.height as usize / 2);
            let pixel = std::slice::from_raw_parts(
                mapped
                    .pData
                    .cast::<u8>()
                    .add(row + 4 * (frame.width as usize / 2)),
                3,
            );
            let lit = pixel.iter().all(|&channel| channel > 200);
            context.Unmap(&*staging, 0);
            lit
        };
        let time = clock.hundred_ns(0, frame.qpc as u64) as i64;
        drop(frame);
        if !announced {
            announced = true;
            ready.send(()).unwrap();
        }
        if lit {
            let _ = white.send(time);
            return;
        }
    }
}

fn render_click(
    early: bool,
    ready: mpsc::SyncSender<()>,
    trigger: mpsc::Receiver<()>,
    publish: mpsc::SyncSender<i64>,
) -> Option<f64> {
    // SAFETY: The thread owns all COM interfaces. Render buffers are written only for the
    // frame count acquired and released before fetching another buffer.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        let render = || {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let endpoint = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .unwrap();
            let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None).unwrap();
            let format = WAVEFORMATEX {
                wFormatTag: 1,
                nChannels: 2,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    200_000,
                    0,
                    &format,
                    None,
                )
                .unwrap();
            let render: IAudioRenderClient = client.GetService().unwrap();
            let clock: IAudioClock = client.GetService().unwrap();
            let frequency = clock.GetFrequency().unwrap() as f64;
            let capacity = client.GetBufferSize().unwrap();
            let write = |first: u64, count: u32, click: Option<u64>| {
                let buffer = render.GetBuffer(count).unwrap().cast::<i16>();
                for i in 0..count as usize {
                    let frame = first + i as u64;
                    let sample = if let Some(delta) = click.and_then(|at| frame.checked_sub(at))
                        && delta < 240
                    {
                        let phase = std::f64::consts::TAU * delta as f64 / 24.0;
                        14_000.0 * phase.sin() * (1.0 - delta as f64 / 240.0)
                    } else if early {
                        220.0 * (std::f64::consts::TAU * (frame % 192) as f64 / 192.0).sin()
                    } else {
                        0.0
                    };
                    *buffer.add(2 * i) = sample as i16;
                    *buffer.add(2 * i + 1) = sample as i16;
                }
                render.ReleaseBuffer(count, 0).unwrap();
            };
            write(0, capacity, None);
            let mut written = u64::from(capacity);
            client.Start().unwrap();
            if ready.send(()).is_err() {
                return None;
            }
            let mut positions = Vec::new();
            let mut click = None;
            let mut announced = false;
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                if click.is_none() {
                    match trigger.try_recv() {
                        Ok(()) => click = Some(written + u64::from(RATE / 2)),
                        Err(mpsc::TryRecvError::Disconnected) => break,
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                }
                let (mut position, mut qpc) = (0, 0);
                clock.GetPosition(&mut position, Some(&mut qpc)).unwrap();
                let played = position as f64 * f64::from(RATE) / frequency;
                positions.push((played, qpc as f64));
                if let Some(at) = click {
                    let difference = at as f64 - played;
                    if !announced && difference < f64::from(RATE / 50) {
                        let due = qpc as i64
                            + (difference * 10_000_000.0 / f64::from(RATE)).round() as i64;
                        if publish.send(due).is_err() {
                            break;
                        }
                        announced = true;
                    }
                    if difference < -f64::from(RATE / 4) {
                        break;
                    }
                }
                let available = capacity - client.GetCurrentPadding().unwrap();
                if available > 0 {
                    write(written, available, click);
                    written += u64::from(available);
                }
                thread::sleep(Duration::from_millis(2));
            }
            client.Stop().unwrap();
            click.and_then(|at| fit_position(&positions, at as f64))
        };
        let due = render();
        CoUninitialize();
        due
    }
}

/// QPC (100 ns) at which the render clock reaches frame `at`, by a least-squares line over
/// the position reports within 300 ms of it. A single report is quantized by the engine's
/// update of the position; the line averages that out.
fn fit_position(positions: &[(f64, f64)], at: f64) -> Option<f64> {
    let near: Vec<_> = positions
        .iter()
        .copied()
        .filter(|&(played, _)| (played - at).abs() <= f64::from(RATE) * 0.3)
        .collect();
    if near.len() < 20 {
        return None;
    }
    let n = near.len() as f64;
    let (mx, my) = near
        .iter()
        .fold((0.0, 0.0), |(x, y), &(p, q)| (x + p / n, y + q / n));
    let (sxy, sxx) = near.iter().fold((0.0, 0.0), |(sxy, sxx), &(p, q)| {
        (sxy + (p - mx) * (q - my), sxx + (p - mx) * (p - mx))
    });
    let slope = sxy / sxx;
    Some(my + slope * (at - mx))
}

fn accept_sound(recorder: &mut Recorder, selection: Selection, sound: Sound) {
    recorder.accept_with(
        selection,
        Options {
            frame_rate: FrameRate::Display,
            countdown: false,
            cursor: false,
            sound,
            ..Options::default()
        },
    );
    recorder.until(|s| s.phase == Phase::Running);
}

fn sound_level_for(sound: Sound, status: &Status) -> bool {
    if sound == Sound::Off {
        // Without sound no level event ever arrives, and the field stays empty.
        status.sound_level.is_none()
    } else {
        status.sound_level.is_some()
    }
}

fn audio_track(movie: &Movie) -> &mdcap_mux::movie::Track {
    movie.tracks.iter().find(|t| t.kind == Kind::Audio).unwrap()
}

fn ffmpeg(path: &Path, args: &[&str]) -> Vec<u8> {
    let output = media_tool("ffmpeg.exe")
        .args(["-v", "error", "-threads", "2", "-filter_threads", "1", "-i"])
        .arg(path)
        .args(args)
        .arg("-")
        .output()
        .unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn decoded_sound(path: &Path) -> Vec<i16> {
    ffmpeg(path, &["-map", "0:a:0", "-ac", "1", "-f", "s16le"])
        .as_chunks::<2>()
        .0
        .iter()
        .map(|bytes| i16::from_le_bytes(*bytes))
        .collect()
}

/// The sampled pixel of every decoded frame as `(pts in the movie timescale, luma)`. The
/// frames leave through `-f null`, so no muxer resamples the VFR presentation.
fn frame_luma(path: &Path, x: i32, y: i32) -> Vec<(u64, f64)> {
    let output = media_tool("ffmpeg.exe")
        .args(["-v", "error", "-threads", "2", "-filter_threads", "1", "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-vf",
            &format!("crop=2:2:{x}:{y},scale=1:1,format=gray,signalstats,metadata=print:file=-"),
            "-f",
            "null",
            "-",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (mut frames, mut pts) = (Vec::new(), None);
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(rest) = line.strip_prefix("frame:") {
            pts = rest
                .split("pts:")
                .nth(1)
                .and_then(|v| v.split_whitespace().next())
                .and_then(|v| v.parse().ok());
        } else if let Some(value) = line.strip_prefix("lavfi.signalstats.YAVG=") {
            match (pts, value.trim().parse()) {
                (Some(p), Ok(v)) => frames.push((p, v)),
                _ => panic!("unreadable frame report: {line}"),
            }
        }
    }
    frames
}

/// Locate the rendered 2 kHz burst before applying the onset threshold. An unrelated
/// transient in system loopback can cross the threshold before our test signal.
fn click_onset(pcm: &[i16]) -> Option<usize> {
    const PERIOD: usize = 24;
    const WINDOW: usize = 5 * PERIOD;
    let weights: [(f64, f64); WINDOW] = std::array::from_fn(|index| {
        (std::f64::consts::TAU * index as f64 / PERIOD as f64).sin_cos()
    });
    let (index, score) = pcm
        .windows(WINDOW)
        .step_by(PERIOD / 2)
        .enumerate()
        .map(|(index, samples)| {
            let (sin, cos) = samples.iter().zip(weights.iter()).fold(
                (0.0, 0.0),
                |(s, c), (&sample, &(sin, cos))| {
                    (s + f64::from(sample) * sin, c + f64::from(sample) * cos)
                },
            );
            (index, sin.hypot(cos))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    if score < 600.0 * WINDOW as f64 {
        return None;
    }
    let peak_window = index * (PERIOD / 2);
    let begin = peak_window.saturating_sub(PERIOD);
    pcm[begin..peak_window + WINDOW]
        .iter()
        .position(|x| x.unsigned_abs() > 1_800)
        .map(|offset| begin + offset)
}

#[test]
fn click_detection_ignores_an_earlier_louder_transient() {
    let mut pcm = vec![0; 1_500];
    pcm[100] = 32_000;
    for (index, sample) in pcm[600..840].iter_mut().enumerate() {
        let phase = std::f64::consts::TAU * index as f64 / 24.0;
        *sample = (14_000.0 * phase.sin() * (1.0 - index as f64 / 240.0)) as i16;
    }
    assert_eq!(click_onset(&pcm), Some(601));
}

/// Checks the clip's A/V offset against the reference: the click's render-clock time minus
/// the flash's compositor time. The difference is the recorder's error plus the loopback
/// stamps' own offset from the render clock (DESIGN S5: about 5 to 13 ms; the R15 note in
/// docs/recorder-plan.md has the measured values).
fn check_av(path: &Path, movie: &Movie, xy: i32, early: bool, reference: &Reference, label: &str) {
    let (x, y) = (xy, xy);
    let video = movie.video().unwrap();
    let audio = audio_track(movie);
    assert_eq!(audio.timescale, RATE);
    assert_eq!(audio.samples[0].time, 0);
    assert!(
        audio
            .samples
            .iter()
            .enumerate()
            .all(|(n, packet)| packet.time == n as u64 * 1024 && packet.duration == 1024)
    );
    let frames = frame_luma(path, x, y);
    assert_eq!(frames.len(), video.samples.len());
    let flash = frames
        .iter()
        .position(|&(_, luma)| luma > 235.0)
        .expect("white flash");
    assert!(flash > 0);
    let pcm = decoded_sound(path);
    assert_eq!(pcm.len() as u64, audio.end());
    let leading_peak = pcm[..2_400].iter().map(|x| x.unsigned_abs()).max().unwrap();
    if early {
        assert!(
            leading_peak > 30,
            "pre-existing playback should survive the gate"
        );
        // The priming packet is not kept (no edit list), so the decoder starts cold: report
        // how the first 1,024-sample block compares with the next.
        let rms = |block: &[i16]| {
            (block.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / block.len() as f64).sqrt()
        };
        println!(
            "{label}: first AAC block RMS {:.1}, second {:.1}",
            rms(&pcm[..1024]),
            rms(&pcm[1024..2048])
        );
    } else {
        assert!(
            leading_peak <= 2,
            "late playback should start with quiet PCM"
        );
    }
    let click = click_onset(&pcm).expect("click onset");
    let flash = to_100ns(video.samples[flash].time, video.timescale);
    let click = to_100ns(click as u64, RATE);
    let offset = (click - flash) as f64 / 10_000.0;
    let error = offset - reference.offset_ms();
    println!(
        "{label}: clip A/V {offset:+.3} ms, reference {:+.3} ms, error {error:+.3} ms \
         (flash composed {:.1} ms after the paint)",
        reference.offset_ms(),
        (reference.shown - reference.requested) as f64 / 10_000.0,
    );
    assert!(error.abs() <= 20.0, "{label}: A/V error {error:+.3} ms");
}

fn live_sound(region: bool) {
    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    // Region rects are local to the display; the flash window sits 40 px into it on screen.
    let bounds = Rect::new(20, 20, 640, 480);
    let x = if region { 120 } else { 140 };
    let label = if region { "region" } else { "display" };
    for recover in [false, true] {
        let window = TestWindow::open(display.rect.x + 40, display.rect.y + 40, true);
        let early = recover == region;
        let mut recorder = Recorder::spawn();
        let selection = recorder.arm(display.id, region.then_some(bounds));
        let click = early.then(|| Click::start(true));
        accept_sound(&mut recorder, selection, Sound::System);
        recorder.until(|s| s.durable.fragments > 1);
        let probe = FlashProbe::start(display.rect.x + 132, display.rect.y + 132);
        let reference = click
            .unwrap_or_else(|| Click::start(false))
            .flash(&window, probe);
        let meter = recorder.until(|s| s.sound_level.is_some_and(|peak| peak > 3));
        recorder.until(|s| s.durable.end_100ns > meter.elapsed_100ns + 5_000_000);
        let part = find_file(&recorder.root, PART_FILE).unwrap();
        let index = read_fragmented_index(&mut File::open(&part).unwrap()).unwrap();
        let snapshot = recorder.root.join("live.mp4");
        io::copy(
            &mut File::open(part).unwrap().take(index.whole_end),
            &mut File::create(&snapshot).unwrap(),
        )
        .unwrap();
        let timing = if early { "early sound" } else { "late sound" };
        check_av(
            &snapshot,
            &index.movie,
            x,
            early,
            &reference,
            &format!("{label}, {timing}, live"),
        );
        if recover {
            recorder.child.kill().unwrap();
            recorder.child.wait().unwrap();
            let report =
                recover_recordings(&recorder.root, &SystemFreeSpace, Instant::now() + TIMEOUT)
                    .unwrap();
            assert_eq!(report.recovered.len(), 1, "{report:?}");
        } else {
            recorder.request(Command::SetDesired {
                selection,
                desired: DesiredState::Stopped,
            });
            recorder.until(|s| s.phase == Phase::Finished);
        }
        let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
        let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
        let form = if recover { "recovered" } else { "finished" };
        check_av(
            &clip,
            &movie,
            x,
            early,
            &reference,
            &format!("{label}, {timing}, {form}"),
        );
        if !recover {
            assert!(
                movie
                    .video()
                    .unwrap()
                    .end_100ns()
                    .abs_diff(audio_track(&movie).end_100ns())
                    <= 60
            );
        }
    }
}

#[test]
#[ignore = "requires a Windows desktop, an audible default endpoint, hardware H.264 and FFmpeg"]
fn live_r15_display_flash_and_click() {
    for _ in 0..10 {
        live_sound(false);
    }
}

#[test]
#[ignore = "requires a Windows desktop, an audible default endpoint, hardware H.264 and FFmpeg"]
fn live_r15_region_flash_and_click() {
    for _ in 0..10 {
        live_sound(true);
    }
}

#[test]
#[ignore = "requires a quiet Windows desktop, a default endpoint, hardware H.264 and FFmpeg"]
fn live_r15_silent_system_and_sound_off() {
    for sound in [Sound::System, Sound::Off] {
        let mut recorder = Recorder::spawn();
        let selection = recorder.arm(display_id(), None);
        accept_sound(&mut recorder, selection, sound);
        // The level report runs every 250 ms; the first flush can beat it, so wait for both.
        let status = recorder.until(|s| s.durable.fragments >= 3 && sound_level_for(sound, s));
        recorder.request(Command::SetDesired {
            selection,
            desired: DesiredState::Stopped,
        });
        recorder.until(|s| s.phase == Phase::Finished);
        let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
        let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
        if sound == Sound::System {
            assert_eq!(status.sound_level, Some(0));
            assert!(decoded_sound(&clip).iter().all(|x| x.unsigned_abs() <= 2));
            assert!(
                movie
                    .video()
                    .unwrap()
                    .end_100ns()
                    .abs_diff(audio_track(&movie).end_100ns())
                    <= 60
            );
        } else {
            assert_eq!(status.sound_level, None);
            assert_eq!(movie.tracks.len(), 1);
        }
    }
}
