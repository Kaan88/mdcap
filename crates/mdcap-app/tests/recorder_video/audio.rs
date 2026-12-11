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
const CLICK_DURATION_MS: u32 = 5;
const CLICK_FRAMES: u64 = (RATE * CLICK_DURATION_MS / 1000) as u64;

fn click_wave(seconds: f64) -> f64 {
    let phase = std::f64::consts::TAU * seconds;
    let envelope = (1.0 - seconds * 1000.0 / f64::from(CLICK_DURATION_MS)).max(0.0);
    ((phase * 2000.0).sin() + (phase * 3600.0).sin()) * envelope
}

pub(super) fn play_recovery_test_click() {
    Click::start(false).play();
}

struct Click {
    trigger: mpsc::Sender<()>,
    due: mpsc::Receiver<i64>,
    render: thread::JoinHandle<Option<f64>>,
}

impl Click {
    fn start(early: bool) -> Self {
        Self::start_on(early, None)
    }

    fn start_on(early: bool, endpoint: Option<Vec<u16>>) -> Self {
        Self::with_tone(early.then_some((250.0, 220.0)), endpoint)
    }

    fn with_tone(tone: Option<(f64, f64)>, endpoint: Option<Vec<u16>>) -> Self {
        let (ready, started) = mpsc::sync_channel(1);
        let (trigger, requested) = mpsc::channel();
        let (publish, due) = mpsc::sync_channel(1);
        let render = thread::spawn(move || render_click(tone, endpoint, ready, requested, publish));
        started.recv_timeout(TIMEOUT).unwrap();
        Self {
            trigger,
            due,
            render,
        }
    }

    fn play(self) {
        self.trigger.send(()).unwrap();
        self.due.recv_timeout(TIMEOUT).unwrap();
        self.render.join().unwrap().expect("render clock fit");
    }

    /// Flashes the window when the click reaches the render clock's play position, and
    /// returns the reference A/V offset in 100 ns units: when the click was due on the render
    /// clock minus when the compositor first showed the flash (`probe`).
    fn flash(self, window: &TestWindow, probe: FlashProbe) -> Reference {
        self.trigger.send(()).unwrap();
        let due = self.due.recv_timeout(TIMEOUT).unwrap();
        flash_reference(window, probe, due, || {
            self.render.join().unwrap().expect("render clock fit")
        })
    }
}

fn flash_reference(
    window: &TestWindow,
    probe: FlashProbe,
    due: i64,
    fitted: impl FnOnce() -> f64,
) -> Reference {
    let clock = Clock::new().unwrap();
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
    Reference {
        click: fitted().round() as i64,
        requested,
        shown,
        loopback_click: None,
        limit_ms: AV_LIMIT_MS,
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
    /// An independent WASAPI loopback timestamp, when the test measures one.
    loopback_click: Option<i64>,
    /// How far the clip's A/V offset may be from this reference, in ms.
    limit_ms: f64,
}

impl Reference {
    fn offset_ms(&self) -> f64 {
        (self.loopback_click.unwrap_or(self.click) - self.shown) as f64 / 10_000.0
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
    tone: Option<(f64, f64)>,
    endpoint_id: Option<Vec<u16>>,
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
            let endpoint = if let Some(id) = &endpoint_id {
                enumerator.GetDevice(windows::core::PCWSTR(id.as_ptr()))
            } else {
                enumerator.GetDefaultAudioEndpoint(eRender, eConsole)
            }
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
            if endpoint_id.is_some() {
                let mut period = 0;
                client.GetDevicePeriod(Some(&mut period), None).unwrap();
                println!(
                    "R17 render: {capacity} buffer frames, period {:.3} ms, maximum stream latency {:?} ms",
                    period as f64 / 10_000.0,
                    client
                        .GetStreamLatency()
                        .ok()
                        .map(|latency| latency as f64 / 10_000.0),
                );
            }
            let write = |first: u64, count: u32, click: Option<u64>| {
                let buffer = render.GetBuffer(count).unwrap().cast::<i16>();
                for i in 0..count as usize {
                    let frame = first + i as u64;
                    let sample = if let Some(delta) = click.and_then(|at| frame.checked_sub(at))
                        && delta < CLICK_FRAMES
                    {
                        10_000.0 * click_wave(delta as f64 / f64::from(RATE))
                    } else if let Some((frequency, amplitude)) = tone {
                        amplitude
                            * (std::f64::consts::TAU * frequency * frame as f64 / f64::from(RATE))
                                .sin()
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
    accept_at_rate(recorder, selection, sound, FrameRate::Display);
}

fn accept_at_rate(
    recorder: &mut Recorder,
    selection: Selection,
    sound: Sound,
    frame_rate: FrameRate,
) {
    recorder.accept_with(
        selection,
        Options {
            frame_rate,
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
        .args([
            "-v",
            "error",
            "-copyts",
            "-threads",
            "2",
            "-filter_threads",
            "1",
            "-i",
        ])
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
            &format!("crop=2:2:{x}:{y},scale=1:1,format=gray,settb=1/90000,signalstats,metadata=print:file=-"),
            "-fps_mode",
            "passthrough",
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

#[derive(Debug)]
struct ClickMatch {
    sample: usize,
    peak: u16,
    correlation: f64,
}

/// Match the full 5 ms tapered two-tone waveform. Normalize by window energy so a loud
/// notification cannot win on level alone. The search uses no video or reference timestamp.
fn click_onset(pcm: &[i16], rate: u32) -> Option<ClickMatch> {
    let width = (rate * CLICK_DURATION_MS / 1000) as usize;
    if pcm.len() < width {
        return None;
    }
    let weights: Vec<_> = (0..width)
        .map(|index| click_wave(index as f64 / f64::from(rate)))
        .collect();
    let template_energy: f64 = weights.iter().map(|w| w * w).sum();
    let score = |samples: &[i16]| {
        let (dot, energy) =
            samples
                .iter()
                .zip(&weights)
                .fold((0.0, 0.0), |(dot, energy), (&sample, &weight)| {
                    let sample = f64::from(sample);
                    (dot + sample * weight, energy + sample * sample)
                });
        // Reject quiet windows even if encoder ringing happens to correlate with the marker.
        if energy >= 600.0_f64.powi(2) * width as f64 {
            dot.abs() / (energy * template_energy).sqrt()
        } else {
            0.0
        }
    };
    // At 48 kHz the nearest coarse window is at most one sample from the true onset.
    let step = (rate / 24_000).max(1) as usize;
    let last = pcm.len() - width;
    let best = (0..=last)
        .step_by(step)
        .map(|start| (start, score(&pcm[start..start + width])))
        .max_by(|a, b| a.1.total_cmp(&b.1))?
        .0;
    let (sample, correlation) = (best.saturating_sub(step - 1)..=(best + step - 1).min(last))
        .map(|start| (start, score(&pcm[start..start + width])))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let peak = pcm[sample..sample + width]
        .iter()
        .map(|sample| sample.unsigned_abs())
        .max()?;
    (correlation >= 0.85 && peak > 1800).then_some(ClickMatch {
        sample,
        peak,
        correlation,
    })
}

#[test]
fn click_detection_ignores_an_earlier_louder_transient() {
    let mut pcm = vec![0; 1_500];
    pcm[100] = 32_000;
    for (index, sample) in pcm[600..840].iter_mut().enumerate() {
        *sample = (10_000.0 * click_wave(index as f64 / f64::from(RATE))) as i16;
    }
    assert_eq!(click_onset(&pcm, RATE).unwrap().sample, 600);
}

#[test]
fn click_detection_rejects_a_louder_two_khz_sound_240_ms_before_the_marker() {
    let first = 600;
    let actual = first + (RATE as usize * 240 / 1000);
    let mut pcm = vec![0; actual + 480];
    for (i, sample) in pcm[first..first + 480].iter_mut().enumerate() {
        *sample = (22_000.0 * (std::f64::consts::TAU * i as f64 / 24.0).sin()) as i16;
    }
    assert!(click_onset(&pcm, RATE).is_none());
    for (i, sample) in pcm[actual..actual + 240].iter_mut().enumerate() {
        *sample = (5000.0 * click_wave(i as f64 / f64::from(RATE))) as i16;
    }
    assert_eq!(click_onset(&pcm, RATE).unwrap().sample, actual);
}

#[test]
fn click_signature_survives_aac_at_different_block_offsets() {
    use mdcap_audio::{AAC_BLOCK, AacEncoder};
    use mdcap_media::sound::AacDecoder;

    for start in [AAC_BLOCK * 2 + 1, AAC_BLOCK * 3 - 31, AAC_BLOCK * 3 + 511] {
        let mut encoder = AacEncoder::new().unwrap();
        let mut decoder = AacDecoder::new(encoder.audio_specific_config(), RATE, 2).unwrap();
        let pcm: Vec<_> = (0..AAC_BLOCK * 6)
            .flat_map(|sample| {
                let value = sample
                    .checked_sub(start)
                    .map_or(0.0, |i| 0.25 * click_wave(i as f64 / f64::from(RATE)))
                    as f32;
                [value; 2]
            })
            .collect();
        let mut packets = encoder.push(&pcm).unwrap();
        packets.extend(encoder.finish().unwrap());
        let mut decoded = Vec::new();
        for packet in packets.into_iter().filter(|p| p.start_sample >= 0) {
            decoded.extend(
                decoder
                    .decode(
                        &packet.data,
                        packet.time_100ns,
                        to_100ns(AAC_BLOCK as u64, RATE),
                    )
                    .unwrap(),
            );
        }
        decoded.extend(decoder.drain().unwrap());
        let mono: Vec<_> = decoded
            .iter()
            .flat_map(|block| {
                block
                    .samples
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[l, r]| ((l + r) * 16_384.0) as i16)
            })
            .collect();
        let marker = click_onset(&mono, RATE).expect("AAC should preserve the click signature");
        assert!(
            marker.sample.abs_diff(start) <= 4,
            "expected {start}, found {marker:?}"
        );
    }
}

/// Checks the clip against an independently captured flash and click. A render-clock
/// reference also includes the endpoint's offset between the render and loopback stamps.
/// The A/V limit against the render clock or a system loopback stamp.
const AV_LIMIT_MS: f64 = 20.0;
/// The limit when the reference is the test's own process-loopback stamp of the same
/// click: the recorder places sound by those stamps, so only its own placement error is
/// left: within 5.6 ms across laptop runs E and G (six takes). 10 ms keeps margin for
/// that run-to-run spread and still fails a placement error half the size of the
/// system-loopback limit.
const TAP_LIMIT_MS: f64 = 10.0;

fn check_av(
    path: &Path,
    movie: &Movie,
    xy: i32,
    early: Option<bool>,
    first_click_sample: u64,
    reference: &Reference,
    label: &str,
) -> f64 {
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
    assert_eq!(video.timescale, mdcap_mux::fragment::VIDEO_TIMESCALE);
    for ((pts, _), sample) in frames.iter().zip(&video.samples) {
        assert!(
            pts.abs_diff(sample.time.saturating_add_signed(i64::from(sample.cto))) <= 1,
            "{label}: decoded movie PTS {pts}, indexed sample {sample:?}"
        );
    }
    let flash = frames
        .iter()
        .position(|&(_, luma)| luma > 235.0)
        .expect("white flash");
    assert!(flash > 0);
    let pcm = decoded_sound(path);
    assert_eq!(pcm.len() as u64, audio.end());
    let leading_peak = pcm[..2_400].iter().map(|x| x.unsigned_abs()).max().unwrap();
    if early == Some(true) {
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
    } else if early == Some(false) {
        assert!(
            leading_peak <= 2,
            "late playback should start with quiet PCM"
        );
    }
    let start = first_click_sample as usize;
    let search = pcm.get(start..).unwrap_or_default();
    let search_peak = search.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0);
    let marker = click_onset(search, RATE).unwrap_or_else(|| {
        panic!("{label}: no decoded click signature, first_click_sample={start}, search_peak={search_peak}")
    });
    let click = start + marker.sample;
    println!(
        "{label}: click onset sample={click}, first_click_sample={start}, peak={}, \
         search_peak={search_peak}, waveform correlation={:.3}",
        marker.peak, marker.correlation,
    );
    let flash = to_100ns(frames[flash].0, video.timescale);
    let click = to_100ns(click as u64, RATE);
    let offset = (click - flash) as f64 / 10_000.0;
    let error = offset - reference.offset_ms();
    println!(
        "{label}: clip A/V {offset:+.3} ms, reference {:+.3} ms, error {error:+.3} ms \
         (flash composed {:.1} ms after the paint)",
        reference.offset_ms(),
        (reference.shown - reference.requested) as f64 / 10_000.0,
    );
    assert!(
        error.abs() <= reference.limit_ms,
        "{label}: A/V error {error:+.3} ms, limit {} ms",
        reference.limit_ms
    );
    error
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
            Some(early),
            0,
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
            Some(early),
            0,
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

#[test]
#[ignore = "requires a Windows desktop, default render endpoint and hardware H.264"]
fn live_r16_flash_and_click_after_resume() {
    live_r16_flash_and_click(Duration::from_millis(320), &[true, false]);
}

#[test]
#[ignore = "requires a Windows desktop, default render endpoint, hardware H.264 and FFmpeg"]
fn live_r16_five_second_pause_with_playback_before_gate() {
    live_r16_long_pause(true);
}

#[test]
#[ignore = "requires a Windows desktop, default render endpoint, hardware H.264 and FFmpeg"]
fn live_r16_five_second_pause_with_playback_after_resume() {
    live_r16_long_pause(false);
}

fn live_r16_long_pause(early: bool) {
    assert!(
        Path::new(media_tool("ffmpeg.exe").get_program()).is_file(),
        "FFmpeg is required to verify the resumed click"
    );
    live_r16_flash_and_click(Duration::from_secs(5), &[early]);
}

fn live_r16_flash_and_click(pause: Duration, playback_before_gate: &[bool]) {
    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    let window = TestWindow::open(display.rect.x + 40, display.rect.y + 40, true);
    for (take, region, early) in (1..=3)
        .flat_map(|take| [None, Some(Rect::new(20, 20, 640, 480))].map(|region| (take, region)))
        .flat_map(|(take, region)| {
            playback_before_gate
                .iter()
                .map(move |&early| (take, region, early))
        })
    {
        let mut recorder = Recorder::spawn_logged();
        let selection = recorder.arm(display.id, region);
        let early_click = early.then(|| Click::start(true));
        // Give the recorder and reference the same composition-rate input. A preset
        // ceiling adds its own frame-selection delay to a composition-time comparison.
        accept_at_rate(&mut recorder, selection, Sound::System, FrameRate::Display);
        let before = recorder.until(|s| s.durable.fragments > 1 && s.sound_level.is_some());
        let paused = pause_checkpoint(&mut recorder, selection, &before);
        let pause_started = Instant::now();
        window.flash(true);
        thread::sleep(Duration::from_millis(220));
        window.flash(false);
        thread::sleep(pause.saturating_sub(pause_started.elapsed()));
        desire(&mut recorder, selection, DesiredState::Running);
        recorder.until(|s| {
            s.phase == Phase::Running && s.elapsed_100ns >= paused.elapsed_100ns + 3_000_000
        });
        let probe = FlashProbe::start(display.rect.x + 132, display.rect.y + 132);
        let reference = early_click
            .unwrap_or_else(|| Click::start(false))
            .flash(&window, probe);
        thread::sleep(Duration::from_millis(300));
        desire(&mut recorder, selection, DesiredState::Stopped);
        let done = recorder.until(|s| s.phase == Phase::Finished);
        let target = if region.is_some() {
            "region"
        } else {
            "display"
        };
        let gate = if early { "before gate" } else { "after gate" };
        let label = format!("R16 {target} {gate} take {take}");
        assert_eq!(done.sound_warning, None, "{label}");
        println!("{label}");
        recorder.assert_pause_counters(1, true);
        let log = recorder.log();
        assert!(
            log.lines()
                .any(|line| line.contains(" pacing Counters ")
                    && line.contains("skipped_ceiling: 0,")),
            "{label}: frame ceiling contaminated the sync measurement\n{log}"
        );
        let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
        let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
        let video = movie.video().unwrap();
        let audio = audio_track(&movie);
        assert_eq!(video.end_100ns(), audio.end_100ns());
        let boundary = mdcap_mux::movie::from_100ns(paused.elapsed_100ns as i64, video.timescale);
        assert!(
            video
                .samples
                .iter()
                .any(|sample| sample.time == boundary && sample.key)
        );
        check_duration(&clip, done.durable.end_100ns);
        if Path::new(media_tool("ffmpeg.exe").get_program()).is_file() {
            let xy = if region.is_some() { 120 } else { 140 };
            // Other desktop audio can be present before our late stream opens.
            let first_click_sample =
                mdcap_mux::movie::from_100ns(paused.elapsed_100ns as i64, RATE);
            check_av(
                &clip,
                &movie,
                xy,
                early.then_some(true),
                first_click_sample,
                &reference,
                &label,
            );
        } else {
            println!("FFmpeg unavailable; skipped decoded flash/click offset");
        }
    }
}

#[test]
#[ignore = "requires a Windows desktop, default render endpoint, hardware H.264 and FFmpeg"]
fn live_r16b_window_minimize_restore_resume() {
    let window = TestWindow::open(90, 90, false);
    let mut recorder = Recorder::spawn_logged();
    let selection = window.arm(&mut recorder);
    accept_sound(&mut recorder, selection, Sound::System);
    let before = recorder.until(|s| s.durable.fragments > 1 && s.sound_level.is_some());

    window.minimize_from_another_process();
    let paused = recorder.until(|s| {
        s.phase == Phase::Paused
            && s.durable.end_100ns > before.durable.end_100ns
            && s.durable.end_100ns == s.elapsed_100ns
    });
    assert_eq!(paused.reason, Some(Reason::TargetMinimized));
    desire(&mut recorder, selection, DesiredState::Running);
    recorder.until(|s| {
        s.phase == Phase::Paused
            && s.reason == Some(Reason::TargetMinimized)
            && s.sequence > paused.sequence
    });

    let paused_wall = Instant::now();
    window.restore();
    window.flash(true);
    Click::start(false).play();
    thread::sleep(Duration::from_secs(3).saturating_sub(paused_wall.elapsed()));
    let restored = recorder.request(Command::Snapshot);
    assert_eq!(restored.phase, Phase::Paused);
    assert_eq!(restored.reason, Some(Reason::TargetMinimized));
    assert_eq!(restored.elapsed_100ns, paused.elapsed_100ns);
    assert_eq!(restored.durable, paused.durable);

    let resumed = Instant::now();
    desire(&mut recorder, selection, DesiredState::Running);
    let running = recorder
        .until(|s| s.phase == Phase::Running && s.elapsed_100ns > paused.elapsed_100ns + 3_000_000);
    assert_eq!(running.reason, None);
    desire(&mut recorder, selection, DesiredState::Stopped);
    let active_wall = resumed.elapsed();
    let done = recorder.until(|s| s.phase == Phase::Finished);
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
    let video = movie.video().unwrap();
    let audio = audio_track(&movie);
    assert_eq!(video.end_100ns(), audio.end_100ns());
    assert_eq!(video.end_100ns() as u64, done.durable.end_100ns);
    let active_after = (done.durable.end_100ns - paused.elapsed_100ns) as f64 / 10_000_000.0;
    assert!(active_after <= active_wall.as_secs_f64() + 0.2);
    assert!(active_after < resumed.duration_since(paused_wall).as_secs_f64());

    let boundary = mdcap_mux::movie::from_100ns(paused.elapsed_100ns as i64, video.timescale);
    let resumed_index = video
        .samples
        .iter()
        .position(|s| s.time == boundary && s.key)
        .unwrap();
    let luma = frame_luma(&clip, 120, 120);
    assert_eq!(luma.len(), video.samples.len());
    assert_eq!(
        luma[resumed_index].0 - luma[resumed_index - 1].0,
        u64::from(video.samples[resumed_index - 1].duration)
    );
    assert!(luma[resumed_index - 1].1 < 235.0);
    assert!(
        luma[resumed_index].1 > 235.0,
        "first resumed picture was stale"
    );
    let decoded = decoded_sound(&clip);
    assert_eq!(decoded.len() as u64, audio.end());
    assert!(
        click_onset(&decoded, RATE).is_none(),
        "the pause-only signal leaked into the clip"
    );
    assert!(
        audio
            .samples
            .windows(2)
            .all(|pair| { pair[0].time + u64::from(pair[0].duration) == pair[1].time })
    );
    check_duration(&clip, done.durable.end_100ns);
    recorder.assert_pause_counters(1, true);
    println!("pause wall ≥3 s; active after resume {active_after:.3} s; gapless A/V");
    recorder.disconnect_and_wait();
}

#[test]
#[ignore = "requires a quiet Windows desktop, default render endpoint and hardware H.264"]
fn live_r16_static_silent_ten_second_pause_and_stop_paused() {
    check_window_close_while_paused();
    assert!(
        (0..3).any(|_| check_static_silent_take()),
        "desktop playback prevented a quiet take"
    );
}

fn check_static_silent_take() -> bool {
    let window = TestWindow::open(90, 90, false);
    // Observe the endpoint independently. An intermittent desktop sound can spoil a
    // take, but quiet input must still decode as silence on the first attempt.
    let monitor = mdcap_audio::Loopback::start(mdcap_audio::Source::System)
        .unwrap()
        .unwrap();
    let meter = monitor.level();
    let mut recorder = Recorder::spawn_logged();
    let selection = window.arm(&mut recorder);
    accept_sound(&mut recorder, selection, Sound::System);
    let before = recorder.until(|s| s.durable.fragments > 1 && s.sound_level == Some(0));
    let paused = pause_checkpoint(&mut recorder, selection, &before);
    let wall = Instant::now();
    // Drive updates during pause so acquiring and discarding frames would show up.
    window.flash(true);
    thread::sleep(Duration::from_millis(300));
    window.flash(false);
    thread::sleep(Duration::from_secs(10));
    let snapshot = recorder.request(Command::Snapshot);
    assert_eq!(snapshot.phase, Phase::Paused);
    assert_eq!(snapshot.elapsed_100ns, paused.elapsed_100ns);
    assert_eq!(snapshot.durable, paused.durable);
    // A change confined to the pause must be visible from the first resumed picture.
    window.flash(true);
    thread::sleep(Duration::from_millis(150));
    let resumed = Instant::now();
    desire(&mut recorder, selection, DesiredState::Running);
    let before = recorder
        .until(|s| s.phase == Phase::Running && s.elapsed_100ns > paused.elapsed_100ns + 3_000_000);
    let second = pause_checkpoint(&mut recorder, selection, &before);
    let active_upper = paused.elapsed_100ns + (resumed.elapsed().as_nanos() / 100) as u64;
    assert!(second.elapsed_100ns <= active_upper + 300_000);
    assert!((second.elapsed_100ns - paused.elapsed_100ns) < 20_000_000);
    desire(&mut recorder, selection, DesiredState::Stopped);
    let done = recorder.until(|s| s.phase == Phase::Finished);
    monitor.stop().unwrap();
    let endpoint_peak = meter.take();
    recorder.assert_pause_counters(2, true);
    let log = recorder.log();
    let frames = |point| {
        let prefix = format!("record: {point} source frames ");
        log.lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap()
    };
    assert_eq!(frames("pause"), frames("resume"), "{log}");
    assert_eq!(done.durable.end_100ns, second.elapsed_100ns);
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
    let video = movie.video().unwrap();
    let audio = audio_track(&movie);
    assert_eq!(video.end_100ns(), audio.end_100ns());
    assert_eq!(audio.end_100ns() as u64, second.elapsed_100ns);
    let boundary = mdcap_mux::movie::from_100ns(paused.elapsed_100ns as i64, video.timescale);
    assert!(
        video
            .samples
            .iter()
            .any(|sample| sample.time == boundary && sample.key)
    );
    println!(
        "static window wall {:.3} s since first checkpoint, active {:.3} s",
        wall.elapsed().as_secs_f64(),
        second.elapsed_100ns as f64 / 10_000_000.0
    );
    check_duration(&clip, second.elapsed_100ns);
    if Path::new(media_tool("ffmpeg.exe").get_program()).is_file() {
        let luma = frame_luma(&clip, 120, 120);
        let resumed_index = video
            .samples
            .iter()
            .position(|sample| sample.time == boundary)
            .unwrap();
        assert!(luma[..resumed_index].iter().all(|&(_, luma)| luma < 235.0));
        assert!(
            luma[resumed_index].1 > 235.0,
            "first resumed picture was stale"
        );
        let decoded = decoded_sound(&clip);
        assert_eq!(decoded.len() as u64, audio.end());
        let peak = decoded.iter().map(|x| x.unsigned_abs()).max().unwrap();
        if peak > 2 && endpoint_peak > 2.0 / 32768.0 {
            println!(
                "desktop audio reached {endpoint_peak:.3}; retrying silence check (decoded peak {peak})"
            );
            return false;
        }
        assert!(peak <= 2, "decoded peak on a quiet endpoint was {peak}");
    }
    true
}

fn check_window_close_while_paused() {
    for pre_gate in [true, false] {
        let window = TestWindow::open(90, 90, false);
        let mut recorder = Recorder::spawn_logged();
        let selection = window.arm(&mut recorder);
        if pre_gate {
            let journal = recorder.hold_journal();
            recorder.accept(selection);
            assert_eq!(
                desire(&mut recorder, selection, DesiredState::Paused).phase,
                Phase::Starting
            );
            drop(journal);
            recorder.until(|s| s.phase == Phase::Paused);
            drop(window);
            let done = recorder.until(|s| s.phase == Phase::Discarded);
            assert_eq!(done.reason, Some(Reason::TargetClosed));
            assert_eq!(done.durable.end_100ns, 0);
            recorder.assert_pause_counters(0, false);
        } else {
            accept_sound(&mut recorder, selection, Sound::System);
            let before = recorder.until(|s| s.durable.fragments > 1 && s.sound_level.is_some());
            let paused = pause_checkpoint(&mut recorder, selection, &before);
            drop(window);
            let done = recorder.until(|s| s.phase == Phase::Finished);
            assert_eq!(done.reason, Some(Reason::TargetClosed));
            assert_eq!(done.durable.end_100ns, paused.elapsed_100ns);
            let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
            let movie = read_index(&mut File::open(clip).unwrap()).unwrap();
            assert_eq!(audio_track(&movie).end_100ns() as u64, paused.elapsed_100ns);
            recorder.assert_pause_counters(1, true);
        }
    }
}

#[test]
#[ignore = "requires a Windows desktop, default render endpoint and hardware H.264"]
fn live_r16_kill_while_paused_recovers_the_checkpoint() {
    let mut recorder = Recorder::spawn_logged();
    let selection = recorder.arm(display_id(), Some(Rect::new(17, 19, 641, 479)));
    accept_sound(&mut recorder, selection, Sound::System);
    let before = recorder.until(|s| s.durable.fragments > 1 && s.sound_level.is_some());
    let paused = pause_checkpoint(&mut recorder, selection, &before);
    recorder.child.kill().unwrap();
    recorder.child.wait().unwrap();
    recorder.assert_pause_counters(1, false);
    let report =
        recover_recordings(&recorder.root, &SystemFreeSpace, Instant::now() + TIMEOUT).unwrap();
    assert_eq!(report.recovered.len(), 1, "{report:?}");
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
    let video = movie.video().unwrap();
    let audio = audio_track(&movie);
    assert_eq!(video.end_100ns() as u64, paused.durable.end_100ns);
    let missing = video.end_100ns() - audio.end_100ns();
    assert!((0..=426_667).contains(&missing));
    println!(
        "recovered checkpoint {:.3} s; {:.3} ms of buffered AAC lost",
        video.end_100ns() as f64 / 10_000_000.0,
        missing as f64 / 10_000.0
    );
    check_duration(&clip, paused.durable.end_100ns);

    // A Pause reply acknowledges the command. Kill at that reply without waiting for
    // sealing and recover at least the last fragment acknowledged before the request.
    let mut recorder = Recorder::spawn_logged();
    let selection = recorder.arm(display_id(), Some(Rect::new(17, 19, 641, 479)));
    accept_sound(&mut recorder, selection, Sound::System);
    let before = recorder.until(|s| s.durable.fragments > 1 && s.sound_level.is_some());
    let accepted = desire(&mut recorder, selection, DesiredState::Paused);
    assert_eq!(accepted.phase, Phase::Paused);
    assert_eq!(accepted.durable, before.durable);
    recorder.child.kill().unwrap();
    recorder.child.wait().unwrap();
    let report =
        recover_recordings(&recorder.root, &SystemFreeSpace, Instant::now() + TIMEOUT).unwrap();
    assert_eq!(report.recovered.len(), 1, "{report:?}");
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
    assert!(movie.video().unwrap().end_100ns() as u64 >= accepted.durable.end_100ns);
    println!(
        "immediate kill recovered {:.6} s, {:.6} s acknowledged at Pause",
        movie.video().unwrap().end_100ns() as f64 / 10_000_000.0,
        accepted.durable.end_100ns as f64 / 10_000_000.0
    );
}

#[test]
#[ignore = "requires a Windows desktop and hardware H.264"]
fn live_r16_sound_off_resume_and_discard_paused() {
    for discard in [false, true] {
        let mut recorder = Recorder::spawn_logged();
        let selection = recorder.arm(display_id(), Some(Rect::new(17, 19, 641, 479)));
        accept_sound(&mut recorder, selection, Sound::Off);
        let before = recorder.until(|s| s.durable.fragments > 1);
        let paused = pause_checkpoint(&mut recorder, selection, &before);
        thread::sleep(Duration::from_millis(300));
        if discard {
            let status = recorder.request(Command::RequestDiscard { selection });
            recorder.request(Command::AnswerDiscard {
                selection,
                confirmation: status.discard_confirmation.unwrap(),
                confirm: true,
            });
            recorder.until(|s| s.phase == Phase::Discarded);
            assert!(find_file(&recorder.root, CLIP_FILE).is_none());
            assert!(find_file(&recorder.root, PART_FILE).is_none());
        } else {
            desire(&mut recorder, selection, DesiredState::Running);
            recorder.until(|s| {
                s.phase == Phase::Running && s.elapsed_100ns > paused.elapsed_100ns + 3_000_000
            });
            desire(&mut recorder, selection, DesiredState::Stopped);
            let done = recorder.until(|s| s.phase == Phase::Finished);
            let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
            let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
            assert_eq!(movie.tracks.len(), 1);
            let video = movie.video().unwrap();
            let boundary =
                mdcap_mux::movie::from_100ns(paused.elapsed_100ns as i64, video.timescale);
            assert!(
                video
                    .samples
                    .iter()
                    .any(|sample| sample.time == boundary && sample.key)
            );
            check_duration(&clip, done.durable.end_100ns);
        }
        recorder.assert_pause_counters(1, !discard);
    }
}

#[repr(transparent)]
#[derive(Clone)]
struct PolicyConfig(windows::core::IUnknown);

#[repr(C)]
struct PolicyConfigVtable {
    unknown: windows::core::IUnknown_Vtbl,
    unused: [unsafe extern "system" fn(); 10],
    set_default: unsafe extern "system" fn(
        *mut core::ffi::c_void,
        windows::core::PCWSTR,
        ERole,
    ) -> windows::core::HRESULT,
}

// SAFETY: IPolicyConfig vtable and IID, as published in the community PolicyConfig.h.
// https://github.com/LizardByte/Sunshine/blob/master/src/platform/windows/PolicyConfig.h
unsafe impl windows::core::Interface for PolicyConfig {
    type Vtable = PolicyConfigVtable;
    const IID: windows::core::GUID =
        windows::core::GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
}

struct DefaultRender {
    policy: PolicyConfig,
    original: Vec<u16>,
    enumerator: IMMDeviceEnumerator,
    replacement: Option<Vec<u16>>,
}

impl DefaultRender {
    fn select(&self, id: &[u16]) -> windows::core::Result<()> {
        use windows::core::{Interface, PCWSTR};
        assert_eq!(id.last(), Some(&0));
        unsafe {
            (self.policy.vtable().set_default)(self.policy.as_raw(), PCWSTR(id.as_ptr()), eConsole)
                .ok()
        }
    }

    fn switch(&mut self, id: &[u16]) -> windows::core::Result<()> {
        let current = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole)? };
        if endpoint_id(&current) != self.original {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "The console endpoint changed before the fixture's switch",
            ));
        }
        if let Some(path) = std::env::var_os("MDCAP_RENDER_SWITCH_JOURNAL") {
            use std::io::Write;

            let original = String::from_utf16_lossy(&self.original[..self.original.len() - 1]);
            let replacement = String::from_utf16_lossy(&id[..id.len() - 1]);
            let mut journal = std::fs::File::create(path).expect("open the audio switch journal");
            writeln!(journal, "{original}\n{replacement}").expect("record the audio switch");
            journal
                .sync_all()
                .expect("flush the audio switch before changing the console default");
        }
        self.replacement = Some(id.to_vec());
        self.select(id)
    }
}

impl Drop for DefaultRender {
    fn drop(&mut self) {
        // Restore only if the console is still using the endpoint this test selected.
        if let Some(replacement) = &self.replacement
            && let Ok(current) =
                unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            && endpoint_id(&current) == *replacement
            && let Err(error) = self.select(&self.original)
        {
            eprintln!("could not restore the original console default: {error}");
        }
    }
}

fn endpoint_id(device: &IMMDevice) -> Vec<u16> {
    unsafe {
        let id = device.GetId().unwrap();
        let mut owned = id.as_wide().to_vec();
        owned.push(0);
        CoTaskMemFree(Some(id.0.cast()));
        owned
    }
}

fn endpoint_mix(device: &IMMDevice) -> windows::core::Result<(u32, u16)> {
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let ptr = client.GetMixFormat()?;
        let format = ptr.read_unaligned();
        CoTaskMemFree(Some(ptr.cast()));
        Ok((format.nSamplesPerSec, format.nChannels))
    }
}

fn endpoint_friendly_name(device: &IMMDevice) -> windows::core::Result<String> {
    use windows::Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc},
    };
    // SAFETY: The property and the string returned by the conversion have separate owners.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ)?;
        let mut value = store.GetValue(&PKEY_Device_FriendlyName)?;
        let name = PropVariantToStringAlloc(&value);
        let cleared = PropVariantClear(&mut value);
        let name = name?;
        let owned = String::from_utf16_lossy(name.as_wide());
        CoTaskMemFree(Some(name.0.cast()));
        cleared?;
        Ok(owned)
    }
}

fn check_r17_render_reference(
    name: &str,
    endpoint_id: &str,
    virtual_endpoint_id: Option<&str>,
    tap_offset: f64,
    clip_error_against_loopback: f64,
) -> Result<(), String> {
    if virtual_endpoint_id.is_some_and(|id| endpoint_id.eq_ignore_ascii_case(id)) {
        println!(
            "REVIEW: virtual endpoint, render timing unverifiable ({name}, {tap_offset:+.3} ms)"
        );
        return Ok(());
    }
    if tap_offset.abs() > 20.0 {
        return Err(format!(
            "R17 endpoint {name:?}: render and loopback differ by {tap_offset:+.3} ms"
        ));
    }
    // The clip error subtracts the loopback click time relative to the flash.
    // Adding loopback minus render changes the reference to the render clock.
    let clip_error_against_render = clip_error_against_loopback + tap_offset;
    if clip_error_against_render.abs() > 20.0 {
        return Err(format!(
            "R17 endpoint {name:?}: clip A/V error against render {clip_error_against_render:+.3} ms"
        ));
    }
    Ok(())
}

#[test]
fn r17_checks_signed_clip_error_against_hardware_render_clock() {
    let check = |tap, clip| check_r17_render_reference("Speakers", "hardware-id", None, tap, clip);
    assert!(check(16.0, 4.0).is_ok());
    assert!(check(16.0, -10.0).is_ok());
    assert!(check(-16.0, 10.0).is_ok());
    assert!(check(16.0, 10.0).unwrap_err().contains("+26.000 ms"));
    assert!(check(-16.0, -10.0).unwrap_err().contains("-26.000 ms"));
    assert!(check(20.01, -10.0).is_err());
}

#[test]
fn r17_exempts_only_the_explicit_endpoint_id() {
    let check = |name, id, exempt| check_r17_render_reference(name, id, exempt, 90.0, 0.0);
    assert!(check("USB Cable Speakers", "physical-id", None).is_err());
    assert!(check("CABLE Input", "physical-id", Some("virtual-id")).is_err());
    assert!(check("Renamed Speakers", "virtual-id", Some("VIRTUAL-ID")).is_ok());
}

#[test]
#[ignore = "requires two active render devices, FFmpeg and a Windows desktop with hardware H.264"]
fn live_r17_default_render_change_keeps_one_track() {
    assert!(
        Path::new(media_tool("ffmpeg.exe").get_program()).is_file(),
        "FFmpeg is required to verify the post-switch click"
    );
    for take in 1..=3 {
        live_r17_switch(take);
    }
}

/// The loopback stamp of the click in a tap's packets stamped within half a second of
/// `near`, or `None` if the tap did not capture it.
fn tapped_click(entries: &[mdcap_audio::Entry], rate: u32, near: i64) -> Option<i64> {
    let mut pcm = Vec::new();
    let mut stamps = Vec::new();
    for entry in entries {
        if let mdcap_audio::Entry::Packet(packet) = entry
            && let Some(stamp) = packet.qpc
            && (stamp as i64 - near).abs() <= 5_000_000
        {
            stamps.push((pcm.len(), stamp as i64));
            pcm.extend(
                packet
                    .samples
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[l, r]| ((l + r) * 16_384.0) as i16),
            );
        }
    }
    let click = click_onset(&pcm, rate)?.sample;
    let &(first, stamp) = stamps.iter().rev().find(|&&(first, _)| first <= click)?;
    Some(stamp + to_100ns((click - first) as u64, rate))
}

#[test]
fn a_tapped_click_is_found_only_near_its_time_and_by_its_own_stamp() {
    let packet = |qpc, samples| {
        mdcap_audio::Entry::Packet(mdcap_audio::Packet {
            frames: 480,
            device_frame: 0,
            qpc: Some(qpc),
            discontinuity: false,
            silent: false,
            samples,
        })
    };
    let click: Vec<f32> = (0..480)
        .flat_map(|i| {
            let sample = if i >= 100 {
                0.3 * click_wave(f64::from(i - 100) / f64::from(RATE)) as f32
            } else {
                0.0
            };
            [sample; 2]
        })
        .collect();
    let entries = [
        packet(50_000_000, vec![0.0; 960]),
        packet(50_100_000, click),
        packet(50_200_000, vec![0.0; 960]),
    ];
    assert_eq!(
        tapped_click(&entries, RATE, 50_000_000),
        Some(50_100_000 + to_100ns(100, RATE))
    );
    assert_eq!(tapped_click(&entries, RATE, 90_000_000), None);
}

fn loopback_click_qpc(entries: Vec<mdcap_audio::Entry>, rate: u32) -> i64 {
    let mut pcm = Vec::new();
    let mut stamps = Vec::new();
    for entry in entries {
        if let mdcap_audio::Entry::Packet(packet) = entry {
            stamps.push((pcm.len(), packet.qpc));
            pcm.extend(
                packet
                    .samples
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[l, r]| ((l + r) * 16_384.0) as i16),
            );
        }
    }
    let click = click_onset(&pcm, rate)
        .expect("the replacement endpoint's loopback click")
        .sample;
    let &(first, stamp) = stamps
        .iter()
        .rev()
        .find(|&&(first, _)| first <= click)
        .unwrap();
    stamp.expect("the loopback click packet needs a usable QPC stamp") as i64
        + to_100ns((click - first) as u64, rate)
}

#[test]
fn loopback_click_uses_its_own_packet_stamp_and_mix_rate() {
    let rate = 44_100;
    let packet = |qpc, samples| {
        mdcap_audio::Entry::Packet(mdcap_audio::Packet {
            frames: 441,
            device_frame: 0,
            qpc: Some(qpc),
            discontinuity: false,
            silent: false,
            samples,
        })
    };
    let samples = (0..441)
        .flat_map(|i| {
            let sample = if i >= 60 {
                0.3 * click_wave(f64::from(i - 60) / f64::from(rate)) as f32
            } else {
                0.0
            };
            [sample; 2]
        })
        .collect();
    let entries = vec![
        packet(1_000_000, vec![0.0; 882]),
        packet(2_000_000, samples),
    ];
    assert_eq!(
        loopback_click_qpc(entries, rate),
        2_000_000 + to_100ns(60, rate)
    );
}

fn live_r17_switch(take: u32) {
    let _apartment = mdcap_media::sound::Apartment::enter().unwrap();
    let (mut default, other, other_name, enumerator, old_mix, new_mix) = unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        let current = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .unwrap();
        let original = endpoint_id(&current);
        let old_mix = endpoint_mix(&current).unwrap();
        let endpoints = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .unwrap();
        let requested = std::env::var("MDCAP_R17_RENDER_ID").ok();
        let (other, replacement, new_mix) = (0..endpoints.GetCount().unwrap())
            .filter_map(|i| {
                let device = endpoints.Item(i).unwrap();
                let id = endpoint_id(&device);
                (id != original
                    && requested.as_ref().is_none_or(|wanted| {
                        String::from_utf16_lossy(&id[..id.len() - 1]).eq_ignore_ascii_case(wanted)
                    }))
                .then(|| endpoint_mix(&device).ok().map(|mix| (id, device, mix)))
                .flatten()
            })
            .max_by_key(|(_, _, (rate, channels))| (*rate != old_mix.0, *channels != old_mix.1))
            .expect("a second active render endpoint with an available mix format");
        let clsid = windows::core::GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
        let policy = CoCreateInstance(&clsid, None, CLSCTX_ALL).expect("IPolicyConfig");
        (
            DefaultRender {
                policy,
                original,
                enumerator: enumerator.clone(),
                replacement: None,
            },
            other,
            endpoint_friendly_name(&replacement)
                .expect("replacement render endpoint friendly name"),
            enumerator,
            old_mix,
            new_mix,
        )
    };
    let other_id = String::from_utf16_lossy(&other[..other.len() - 1]);
    let virtual_endpoint_id = std::env::var("MDCAP_R17_RENDER_ID").ok();
    println!("R17 switch {take}: replacement render endpoint {other_name:?}, ID {other_id:?}");
    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    let window = TestWindow::open(display.rect.x + 40, display.rect.y + 40, true);
    let mut recorder = Recorder::spawn_logged();
    let old_signal = Click::start_on(true, Some(default.original.clone()));
    let selection = recorder.arm(display.id, None);
    accept_sound(&mut recorder, selection, Sound::System);
    let before = recorder.until(|s| s.durable.fragments >= 2 && s.sound_level.is_some());
    assert!(before.sound_warning.is_none());
    // Both endpoints play a low tone across the switch. The new one also plays the
    // reference click after the recorder has observed the change.
    let click = Click::start_on(true, Some(other.clone()));
    default.switch(&other).expect("switch the console default");
    let current = || unsafe {
        endpoint_id(
            &enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .unwrap(),
        )
    };
    assert_eq!(current(), other);
    // This client follows the same endpoint, with its own packets and no recorder clock fit.
    let tap = mdcap_audio::Loopback::start(mdcap_audio::Source::System)
        .unwrap()
        .expect("independent loopback on the replacement endpoint");
    let rate = tap.sample_rate();
    assert_eq!(rate, new_mix.0);
    let ring = tap.ring();
    let changed = recorder.until(|s| s.sound_warning.is_some());
    assert_eq!(changed.phase, Phase::Running);
    let recovered = recorder
        .until(|s| s.sound_warning.is_some() && s.sound_level.is_some_and(|level| level > 0));
    assert_eq!(recovered.phase, Phase::Running);
    let probe = FlashProbe::start(display.rect.x + 132, display.rect.y + 132);
    let mut reference = click.flash(&window, probe);
    drop(old_signal);
    recorder.until(|s| s.durable.end_100ns > changed.elapsed_100ns + 10_000_000);
    let period = tap.device_period();
    let allowance = tap.delivery_latency();
    assert_eq!(tap.stop().unwrap().dropped_frames, 0);
    let entries = ring.take();
    let first = entries.iter().find_map(|entry| match entry {
        mdcap_audio::Entry::Packet(packet) => packet.qpc,
        _ => None,
    });
    let tap_click = loopback_click_qpc(entries, rate);
    let tap_offset = (tap_click - reference.click) as f64 / 10_000.0;
    println!(
        "R17 independent loopback: period {period:?}, delivery bound {allowance:?}, \
         first usable packet QPC {first:?}, click offset from render clock {tap_offset:+.3} ms"
    );
    reference.loopback_click = Some(tap_click);
    recorder.request(Command::SetDesired {
        selection,
        desired: DesiredState::Stopped,
    });
    recorder.until(|s| s.phase == Phase::Finished);
    let original = default.original.clone();
    drop(default);
    assert_eq!(current(), original);

    recorder.assert_pause_counters(0, true);
    let log = recorder.log();
    println!("{log}");
    assert!(
        log.contains(&format!("loopback endpoint 0 opened at {} Hz", old_mix.0)),
        "{log}"
    );
    assert!(
        log.contains(&format!("loopback endpoint 1 opened at {} Hz", new_mix.0)),
        "{log}"
    );
    assert!(log.contains("2 clock segments"), "{log}");
    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
    assert_eq!(
        movie
            .tracks
            .iter()
            .filter(|t| t.kind == Kind::Audio)
            .count(),
        1
    );
    let audio = audio_track(&movie);
    assert_eq!(audio.timescale, RATE);
    let asc = mdcap_mux::aac::config_from_entry(&audio.entry).unwrap();
    assert_eq!(mdcap_mux::aac::parse_config(&asc).unwrap().channels, 2);
    assert!(
        audio
            .samples
            .iter()
            .enumerate()
            .all(|(i, p)| p.time == i as u64 * 1024 && p.duration == 1024)
    );
    assert!(
        movie
            .video()
            .unwrap()
            .end_100ns()
            .abs_diff(audio.end_100ns())
            <= 60
    );
    let since_switch = mdcap_mux::movie::from_100ns(changed.elapsed_100ns as i64, RATE);
    let clip_error_against_loopback = check_av(
        &clip,
        &movie,
        140,
        Some(true),
        since_switch,
        &reference,
        &format!("R17 switch {take}, {old_mix:?} to {new_mix:?}"),
    );
    check_r17_render_reference(
        &other_name,
        &other_id,
        virtual_endpoint_id.as_deref(),
        tap_offset,
        clip_error_against_loopback,
    )
    .unwrap_or_else(|error| panic!("{error}"));
}

const APPLICATION_TONE_DESCENDANT: &str = "MDCAP_M3_TONE_DESCENDANT";
/// The renderer's second tone, which it keeps playing after its root has exited.
const SURVIVOR_TONE: (f64, f64) = (400.0, 2_500.0);
/// How long the renderer outlives its root.
const SURVIVOR_TAIL: Duration = Duration::from_millis(1_500);

/// The selected root process and, below it, the renderer that makes all the sound. The
/// root relays the test's commands and exits on "exit" without waiting, so the renderer
/// survives it and is still audible in the system mix.
#[test]
#[ignore = "child of the application loopback isolation test"]
fn live_application_tone_helper() {
    use std::{io::Write, process::Stdio};

    if std::env::var_os(APPLICATION_TONE_DESCENDANT).is_none() {
        let mut renderer = Process::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "audio::live_application_tone_helper",
                "--nocapture",
            ])
            .env(APPLICATION_TONE_DESCENDANT, "1")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut relay = renderer.stdin.take().unwrap();
        for line in io::stdin().lines().map_while(Result::ok) {
            if line.trim() == "exit" {
                // The relay pipe closes with this process: the renderer's cue.
                std::process::exit(0);
            }
            writeln!(relay, "{line}").unwrap();
            relay.flush().unwrap();
        }
        // The test went away without asking for the exit: leave no renderer behind.
        let _ = renderer.kill();
        let _ = renderer.wait();
        return;
    }

    let click = Click::start(true);
    println!("application-tone ready {}", std::process::id());
    io::stdout().flush().unwrap();
    let mut command = String::new();
    io::stdin().read_line(&mut command).unwrap();
    assert_eq!(command.trim(), "click");
    click.trigger.send(()).unwrap();
    println!(
        "application-tone {}",
        click.due.recv_timeout(TIMEOUT).unwrap()
    );
    io::stdout().flush().unwrap();
    println!("application-tone {}", click.render.join().unwrap().unwrap());
    // A marker on each side of the root's exit: this tone starts while the root runs and
    // continues after it is gone.
    let survivor = Click::with_tone(Some(SURVIVOR_TONE), None);
    println!("application-tone survivor");
    io::stdout().flush().unwrap();
    while io::stdin()
        .read_line(&mut command)
        .is_ok_and(|read| read > 0)
    {
        command.clear();
    }
    thread::sleep(SURVIVOR_TAIL);
    drop(survivor);
}

/// The holes the recorder logged for its application sound: (start in seconds of the
/// track, length in ms), from `… N holes (F frames) [1.234 s: 56.7 ms] [2.000 s: 8.0 ms], …`.
fn logged_holes(line: &str) -> Vec<(f64, f64)> {
    line.split('[')
        .skip(1)
        .filter_map(|hole| {
            let (start, rest) = hole.split_once(" s: ")?;
            let (length, _) = rest.split_once(" ms]")?;
            Some((start.parse().ok()?, length.parse().ok()?))
        })
        .collect()
}

#[test]
fn the_recorders_hole_log_is_read_back() {
    let line = "record: application sound delivered -0.5 to +25.3 ms after the stamped \
                packet end, window 210 ms; 480 frames placed, 2 holes (3233 frames) \
                [1.234 s: 56.7 ms] [2.000 s: 10.6 ms], 0 frames trimmed";
    assert_eq!(logged_holes(line), [(1.234, 56.7), (2.0, 10.6)]);
    assert!(logged_holes("record: 0 holes (0 frames), 0 frames trimmed").is_empty());
}

fn tone_amplitude(samples: impl IntoIterator<Item = f64>, rate: u32, frequency: f64) -> f64 {
    let mut cosine = 0.0;
    let mut sine = 0.0;
    let mut count = 0;
    for (index, sample) in samples.into_iter().enumerate() {
        let phase = std::f64::consts::TAU * frequency * index as f64 / f64::from(rate);
        cosine += sample * phase.cos();
        sine += sample * phase.sin();
        count += 1;
    }
    assert!(count > 0);
    2.0 * cosine.hypot(sine) / f64::from(count)
}

fn system_tone_window(
    entries: Vec<mdcap_audio::Entry>,
    rate: u32,
    start: i64,
    end: i64,
) -> Vec<f64> {
    let mut samples = Vec::new();
    for entry in entries {
        let mdcap_audio::Entry::Packet(packet) = entry else {
            continue;
        };
        let Some(stamp) = packet.qpc.map(|qpc| qpc as i64) else {
            continue;
        };
        let index = |qpc: i64| {
            ((i128::from(qpc - stamp) * i128::from(rate)).max(0) + 9_999_999) / 10_000_000
        };
        let frames = packet.samples.as_chunks::<2>().0;
        let first = (index(start) as usize).min(frames.len());
        let last = (index(end) as usize).min(frames.len());
        samples.extend(frames[first..last].iter().map(|frame| f64::from(frame[0])));
    }
    samples
}

fn post_exit_silence(
    pcm: &[i16],
    video_end: i64,
    audio_end: i64,
    video_tick: i64,
    exit: usize,
) -> bool {
    let block = to_100ns(mdcap_audio::AAC_BLOCK as u64, RATE);
    audio_end >= video_end - video_tick
        && audio_end <= video_end + block
        && pcm
            // From 50 ms after the exit: a cutoff more than that late must fail. An AAC
            // block that contains the cut can ring for up to 43 ms.
            .get(exit + 2_400..exit + 21_600)
            .is_some_and(|samples| samples.iter().all(|sample| sample.unsigned_abs() <= 2))
}

#[test]
fn matched_system_window_excludes_stale_interference() {
    let packet = |qpc, sample| {
        mdcap_audio::Entry::Packet(mdcap_audio::Packet {
            frames: 480,
            device_frame: 0,
            qpc: Some(qpc),
            discontinuity: false,
            silent: false,
            samples: vec![sample; 960],
        })
    };
    let samples = system_tone_window(
        vec![packet(100_000, 0.8), packet(700_000, 0.1)],
        RATE,
        750_000,
        780_000,
    );
    assert_eq!(samples, vec![f64::from(0.1f32); 144]);
}

#[test]
fn a_quiet_but_shortened_aac_track_cannot_pass_exit_validation() {
    let pcm = vec![0; 96_000];
    let video = to_100ns(96_000, RATE);
    assert!(post_exit_silence(&pcm, video, video, 111, 24_000));
    assert!(!post_exit_silence(
        &pcm[..48_000],
        video,
        to_100ns(48_000, RATE),
        111,
        24_000
    ));
    let mut contaminated = pcm.clone();
    contaminated[35_000] = 500;
    assert!(!post_exit_silence(&contaminated, video, video, 111, 24_000));
    // Sound 60 ms after the exit is a late cutoff; 40 ms after it is the cut's own block.
    let mut late = pcm.clone();
    late[24_000 + 2_880] = 500;
    assert!(!post_exit_silence(&late, video, video, 111, 24_000));
    let mut ringing = pcm;
    ringing[24_000 + 1_920] = 500;
    assert!(post_exit_silence(&ringing, video, video, 111, 24_000));
}

#[test]
#[ignore = "requires Windows desktop, process loopback, an audible render endpoint, hardware H.264 and FFmpeg"]
fn live_m3_application_loopback_isolation_sync_and_exit() {
    use std::{io::Write, process::Stdio};

    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    let window = TestWindow::open(display.rect.x + 40, display.rect.y + 40, true);
    let mut recorder = Recorder::spawn_logged();
    // This test process plays the interfering tone, outside the selected child's tree.
    let noise = Click::with_tone(Some((1_000.0, 2_500.0)), None);
    let system = mdcap_audio::Loopback::start(mdcap_audio::Source::System)
        .unwrap()
        .unwrap();
    let system_ring = system.ring();
    let system_rate = system.sample_rate();
    let mut helper = Process::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "audio::live_application_tone_helper",
            "--nocapture",
        ])
        .env_remove(APPLICATION_TONE_DESCENDANT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (send, signals) = mpsc::channel();
    let stdout = helper.stdout.take().unwrap();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some((_, value)) = line.split_once("application-tone ")
                && send.send(value.to_owned()).is_err()
            {
                break;
            }
        }
    });
    let signal = || signals.recv_timeout(TIMEOUT).expect("audio helper signal");
    let renderer: u32 = signal().strip_prefix("ready ").unwrap().parse().unwrap();
    assert_ne!(
        renderer,
        helper.id(),
        "a descendant must render the selected signal"
    );
    let identity = mdcap_audio::application_identity(helper.id()).unwrap();
    let tapped = identity.clone();
    let rendering_identity = mdcap_audio::application_identity(renderer).unwrap();
    assert!(
        mdcap_audio::application_sound_candidates()
            .unwrap()
            .contains(&rendering_identity)
    );
    let selection = recorder.arm(display.id, None);
    recorder.request(Command::AcceptApplication {
        selection,
        options: Options {
            frame_rate: FrameRate::Display,
            sound: Sound::Application(identity.process),
            countdown: false,
            ..Options::default()
        },
        executable: identity.executable,
    });
    let before = recorder.until(|status| status.durable.fragments >= 2);
    assert!(before.sound_warning.is_none(), "{:?}", before.sound_warning);
    system_ring.take();
    // The test's own process loopback on the same root. It is opened before the pause so
    // the time from the resume to the click is what it was without it.
    let own_tap =
        mdcap_audio::ApplicationLoopback::start(mdcap_audio::ApplicationTarget::Process {
            process: tapped.process,
            executable: Some(tapped.executable.clone()),
        });
    let own_tap_status = own_tap.wait_settled(Duration::from_secs(2));
    let paused = pause_checkpoint(&mut recorder, selection, &before);
    assert_eq!(paused.phase, Phase::Paused);
    thread::sleep(Duration::from_millis(600));
    desire(&mut recorder, selection, DesiredState::Running);
    recorder.until(|status| status.phase == Phase::Running);
    let probe = FlashProbe::start(display.rect.x + 132, display.rect.y + 132);
    writeln!(helper.stdin.as_mut().unwrap(), "click").unwrap();
    let mut reference = flash_reference(&window, probe, signal().parse().unwrap(), || {
        signal().parse().unwrap()
    });
    let process_click = tapped_click(&own_tap.ring().take(), RATE, reference.click);
    drop(own_tap);
    // The renderer now plays its second tone. Record it for a while as part of the
    // selected tree, then make the root exit while the renderer keeps playing.
    assert_eq!(signal(), "survivor");
    thread::sleep(Duration::from_millis(400));
    writeln!(helper.stdin.as_mut().unwrap(), "exit").unwrap();
    assert!(helper.wait().unwrap().success());
    let exit_clock = Clock::new().unwrap();
    let observed_exit = exit_clock.hundred_ns(0, exit_clock.now()) as i64;
    // Keep the system tap through the interval in which the clip must be silent.
    thread::sleep(Duration::from_millis(700));
    system.stop().unwrap();
    let tap = system_ring.take();
    // Three clocks saw the click: the renderer's own render clock, the system mix's
    // loopback stamps and the process loopback's stamps. The recorder sees only the last.
    // The first two differ by a constant of the endpoint (5 to 13 ms on the reference
    // desktop, about 17 ms on the laptop's Realtek output, 95 ms on a virtual cable),
    // and process loopback adds 2 to 9 ms that change from run to run. So the clip is
    // held tightly to the test's own process-loopback stamp, which is what the recorder
    // can follow. That tap runs the same capture code and reads the same Windows stamps
    // as the recorder, so two limits that do not depend on it bound a fault they would
    // share: the process stamp within 15 ms of the system mix's stamp, and the clip within
    // 40 ms of the render clock. Between 20 and 40 ms from the render clock is reported
    // for review: that much is the endpoint's and no recorder can remove it.
    let system_click = tapped_click(&tap, system_rate, reference.click);
    let ms = |stamp: Option<i64>| stamp.map(|stamp| (stamp - reference.click) as f64 / 10_000.0);
    println!(
        "application loopback: click against the render clock: system loopback {:+.3?} ms, \
         process loopback {:+.3?} ms (independent tap {:?})",
        ms(system_click),
        ms(process_click),
        own_tap_status.phase,
    );
    if let (Some(process), Some(system)) = (process_click, system_click) {
        let apart = (process - system) as f64 / 10_000.0;
        assert!(
            apart.abs() <= 15.0,
            "the process loopback stamp of the click is {apart:+.3} ms from the system mix's"
        );
    } else if system_click.is_none() {
        println!(
            "REVIEW: the system loopback tap did not capture the click; the process \
             loopback stamp could not be checked against it"
        );
    }
    let (loopback_click, tap_limit) = match (process_click, system_click) {
        (Some(process), _) => (process, TAP_LIMIT_MS),
        (None, Some(system)) => {
            println!(
                "REVIEW: the test's own process loopback ({:?}) did not capture the click; \
                 the clip is checked against the system loopback stamp at {AV_LIMIT_MS} ms",
                own_tap_status.phase
            );
            (system, AV_LIMIT_MS)
        }
        (None, None) => panic!("no independent loopback stamp of the click"),
    };
    let render_to_loopback = (loopback_click - reference.click) as f64 / 10_000.0;
    reference.loopback_click = Some(loopback_click);
    reference.limit_ms = tap_limit;
    // Compare the 200 ms between 300 and 100 ms before the same click.
    let control = system_tone_window(
        tap.clone(),
        system_rate,
        reference.click - 3_000_000,
        reference.click - 1_000_000,
    );
    assert!(control.len() >= system_rate as usize * 19 / 100);
    let system_included = tone_amplitude(control.iter().copied(), system_rate, 250.0);
    let system_interferer = tone_amplitude(control, system_rate, 1_000.0);
    assert!(
        system_included > 0.002 && system_interferer > 0.02,
        "both tones must be present in the matched system interval: {system_included}, {system_interferer}"
    );
    // The same interval after the exit that `post_exit_silence` examines in the clip:
    // the surviving renderer is audible in the system mix throughout it.
    let after_exit = system_tone_window(
        tap,
        system_rate,
        observed_exit + 500_000,
        observed_exit + 4_500_000,
    );
    assert!(after_exit.len() >= system_rate as usize * 39 / 100);
    let surviving = tone_amplitude(after_exit, system_rate, SURVIVOR_TONE.0);
    assert!(
        surviving > 0.02,
        "the renderer must still be audible after its root exited: {surviving}"
    );
    let exited = recorder.until(|status| {
        status
            .sound_warning
            .as_deref()
            .is_some_and(|warning| warning.contains("exited"))
    });
    assert_eq!(exited.phase, Phase::Running);
    assert!(exited.sound_warning.unwrap().contains("exited"));
    recorder.until(|status| status.durable.end_100ns > exited.elapsed_100ns + 10_000_000);
    desire(&mut recorder, selection, DesiredState::Stopped);
    recorder.until(|status| status.phase == Phase::Finished);
    drop(noise);

    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
    let mut holes = Vec::new();
    for line in recorder.log().lines() {
        if line.contains("application sound") {
            println!("{line}");
            holes.extend(logged_holes(line));
        }
    }
    // Asserts the clip's click against the independent loopback stamp.
    let against_loopback = check_av(
        &clip,
        &movie,
        140,
        Some(true),
        mdcap_mux::movie::from_100ns(paused.elapsed_100ns as i64, RATE),
        &reference,
        "application loopback after pause",
    );
    let against_render = against_loopback + render_to_loopback;
    println!(
        "application loopback after pause: error against the render clock {against_render:+.3} ms \
         (loopback stamps {render_to_loopback:+.3} ms from it)"
    );
    assert!(
        against_render.abs() <= 40.0,
        "application sound is {against_render:+.3} ms from the render clock"
    );
    if against_render.abs() > AV_LIMIT_MS {
        println!(
            "REVIEW: application sound is {against_render:+.3} ms from the render clock; \
             {render_to_loopback:+.3} ms of it is the endpoint's loopback stamp offset"
        );
    }
    let pcm = decoded_sound(&clip);
    let checkpoint = mdcap_mux::movie::from_100ns(paused.elapsed_100ns as i64, RATE) as usize;
    let click = checkpoint + click_onset(&pcm[checkpoint..], RATE).unwrap().sample;
    let segment = || {
        pcm[click - 14_400..click - 4_800]
            .iter()
            .copied()
            .map(f64::from)
    };
    let included = tone_amplitude(segment(), RATE, 250.0);
    let excluded = tone_amplitude(segment(), RATE, 1_000.0);
    assert!(
        included > 40.0 && excluded < included / 56.0,
        "included {included}, excluded {excluded}"
    );
    // The tone played through the pause, so the resumed span starts with it. A hole at
    // the resume (sound delivered while paused but stamped after the resume point, once
    // discarded) would show as a weaker tone in the first eighth of a second.
    let resumed = tone_amplitude(
        pcm[checkpoint + 1_200..checkpoint + 6_000]
            .iter()
            .copied()
            .map(f64::from),
        RATE,
        250.0,
    );
    assert!(
        resumed > included * 0.7,
        "the tone must continue from the resume: {resumed} against {included}"
    );
    // The level cannot show a short hole; the recorder's own log of its holes can. The
    // helper's change of renderer after the click makes a hole of its own, later.
    let resumed_at = paused.elapsed_100ns as f64 / 10_000_000.0;
    let at_resume: Vec<_> = holes
        .iter()
        .filter(|&&(start, _)| start > resumed_at - 0.005 && start < resumed_at + 0.2)
        .collect();
    assert!(
        at_resume.is_empty(),
        "silence was written within 200 ms of the resume at {resumed_at:.3} s: {at_resume:?}"
    );
    let exit_sample =
        click + mdcap_mux::movie::from_100ns(observed_exit - reference.click, RATE) as usize;
    // Before the exit the renderer's second tone is part of the selected tree's sound.
    let before_exit = tone_amplitude(
        // Up to 50 ms before the exit: a cutoff more than that early must fail.
        pcm[exit_sample - 12_000..exit_sample - 2_400]
            .iter()
            .copied()
            .map(f64::from),
        RATE,
        SURVIVOR_TONE.0,
    );
    assert!(
        before_exit > 400.0,
        "the renderer's tone must be recorded while its root runs: {before_exit}"
    );
    // After it, the renderer still plays (checked in the system mix above) and the clip
    // is silent: a surviving child is not recorded.
    let video = movie.video().unwrap();
    assert!(
        post_exit_silence(
            &pcm,
            video.end_100ns(),
            audio_track(&movie).end_100ns(),
            to_100ns(1, video.timescale),
            exit_sample,
        ),
        "AAC must run to the final video boundary with a quiet post-exit interval"
    );
    recorder.assert_pause_counters(1, true);
}

const REGION_WINDOW: &str = "MDCAP_M3_REGION_WINDOW";

/// A process with one topmost window at `x,y` that plays a tone of `frequency` until its
/// stdin closes. The region test starts two: the target and a decoy.
#[test]
#[ignore = "child of the region application sound test"]
fn live_region_window_helper() {
    use std::io::Write;

    let Ok(setup) = std::env::var(REGION_WINDOW) else {
        return;
    };
    let mut fields = setup.split(',');
    let mut field = || fields.next().unwrap();
    let (x, y): (i32, i32) = (field().parse().unwrap(), field().parse().unwrap());
    let frequency: f64 = field().parse().unwrap();
    let _window = TestWindow::open_as(x, y, true, windows::core::w!("M3 region sound target"));
    let tone = Click::with_tone(Some((frequency, 2_500.0)), None);
    println!("region-window ready");
    io::stdout().flush().unwrap();
    let mut line = String::new();
    while io::stdin().read_line(&mut line).is_ok_and(|read| read > 0) {
        line.clear();
    }
    drop(tone);
}

/// An application region take with no process named: the recorder chooses the owner of the
/// window under the region's centre, shows its name and records its sound, and not the
/// sound of a decoy whose window is in front of it elsewhere in the region.
#[test]
#[ignore = "requires Windows desktop, process loopback, an audible render endpoint, hardware H.264 and FFmpeg"]
fn live_m3_region_sound_follows_the_window_under_the_centre() {
    use std::process::Stdio;

    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    // The region is 1,000 px wide, 40 px into the display; region rects are local to it.
    // Its centre is at local x 540. The target's 400 px window spans 340 to 740 and holds
    // the centre. The decoy's window spans 740 to 1,140: inside the region, off its
    // centre, and created last, so it is the frontmost of the two.
    let region = Rect::new(40, 40, 1_000, 300);
    let helper = |x: i32, frequency: u32| {
        let mut child = Process::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "audio::live_region_window_helper",
                "--nocapture",
            ])
            .env(
                REGION_WINDOW,
                format!("{},{},{frequency}", display.rect.x + x, display.rect.y + 40),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // The helper is a libtest process: it writes its result lines when it ends. Its
        // stdout is read to the end, so the pipe stays open until then; a reader dropped
        // after the ready line made the helper fail with a broken pipe.
        let stdout = child.stdout.take().unwrap();
        let (ready, started) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.contains("region-window ready") {
                    let _ = ready.send(());
                }
            }
        });
        started
            .recv_timeout(TIMEOUT)
            .expect("the region window helper did not start");
        child
    };
    let mut target = helper(340, 250);
    let mut decoy = helper(740, 1_000);
    let chosen_identity = mdcap_audio::application_identity(target.id()).unwrap();
    let name = Path::new(&chosen_identity.executable)
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    // Both tones are in the system mix for the whole take.
    let system = mdcap_audio::Loopback::start(mdcap_audio::Source::System)
        .unwrap()
        .unwrap();
    let mut recorder = Recorder::spawn_logged();
    let selection = recorder.arm(display.id, Some(region));
    recorder.request(Command::Accept {
        selection,
        options: Options {
            frame_rate: FrameRate::Display,
            sound: Sound::RegionApplication,
            countdown: false,
            ..Options::default()
        },
    });
    let chosen = recorder
        .until(|status| status.sound_application.is_some() && status.durable.fragments >= 2);
    assert_eq!(chosen.sound_application.as_deref(), Some(name.as_str()));
    assert!(chosen.sound_warning.is_none(), "{:?}", chosen.sound_warning);
    recorder.until(|status| status.durable.end_100ns > chosen.elapsed_100ns + 15_000_000);
    let stopped = desire(&mut recorder, selection, DesiredState::Stopped);
    assert!(
        stopped.sound_warning.is_none(),
        "{:?}",
        stopped.sound_warning
    );
    let finished = recorder.until(|status| status.phase == Phase::Finished);
    assert!(
        finished.sound_warning.is_none(),
        "{:?}",
        finished.sound_warning
    );
    let system_rate = system.sample_rate();
    let system_ring = system.ring();
    system.stop().unwrap();
    let mix: Vec<f64> = system_ring
        .take()
        .into_iter()
        .filter_map(|entry| match entry {
            mdcap_audio::Entry::Packet(packet) => Some(packet),
            _ => None,
        })
        .flat_map(|packet| {
            packet
                .samples
                .as_chunks::<2>()
                .0
                .iter()
                .map(|frame| f64::from(frame[0]))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(mix.len() >= system_rate as usize);
    let half = &mix[mix.len() / 2 - system_rate as usize / 4..][..system_rate as usize / 2];
    let mixed_target = tone_amplitude(half.iter().copied(), system_rate, 250.0);
    let mixed_decoy = tone_amplitude(half.iter().copied(), system_rate, 1_000.0);
    assert!(
        mixed_target > 0.02 && mixed_decoy > 0.02,
        "both helpers must be audible in the system mix: {mixed_target}, {mixed_decoy}"
    );
    for child in [&mut target, &mut decoy] {
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }

    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
    let video = movie.video().unwrap();
    let audio = audio_track(&movie);
    let block = to_100ns(mdcap_audio::AAC_BLOCK as u64, RATE);
    assert!(
        audio.end_100ns() >= video.end_100ns() - to_100ns(1, video.timescale)
            && audio.end_100ns() <= video.end_100ns() + block,
        "AAC must run to the final video boundary"
    );
    let pcm = decoded_sound(&clip);
    // Half a second from the middle of the take.
    let middle = pcm.len() / 2;
    let segment = || {
        pcm[middle - 12_000..middle + 12_000]
            .iter()
            .copied()
            .map(f64::from)
    };
    let recorded = tone_amplitude(segment(), RATE, 250.0);
    let rejected = tone_amplitude(segment(), RATE, 1_000.0);
    assert!(
        recorded > 400.0 && rejected < recorded / 56.0,
        "the clip must hold the centre window's tone and not the decoy's: {recorded}, {rejected}"
    );
}

/// The default render endpoint changes during an application take. The application keeps
/// playing on its own endpoint and the track keeps its sound: either process loopback is
/// unaffected, or the capture is reactivated and says it was interrupted.
#[test]
#[ignore = "requires Windows desktop, process loopback, two audible render endpoints, hardware H.264 and FFmpeg"]
fn live_m3_application_sound_continues_across_a_default_render_change() {
    use mdcap_model::recording::APPLICATION_SOUND_INTERRUPTED;

    let _apartment = mdcap_media::sound::Apartment::enter().unwrap();
    let (mut default, other) = unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        let current = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .unwrap();
        let original = endpoint_id(&current);
        let endpoints = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .unwrap();
        let Some(other) = (0..endpoints.GetCount().unwrap())
            .map(|i| endpoint_id(&endpoints.Item(i).unwrap()))
            .find(|id| *id != original)
        else {
            // The batch runner reads this line and records the stage as skipped.
            println!("SKIP: a default render change needs a second active render endpoint");
            return;
        };
        let clsid = windows::core::GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
        let policy = CoCreateInstance(&clsid, None, CLSCTX_ALL).expect("IPolicyConfig");
        (
            DefaultRender {
                policy,
                original,
                enumerator,
                replacement: None,
            },
            other,
        )
    };
    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    // This process is the application. Its tone stays on the endpoint it opened.
    let tone = Click::with_tone(Some((250.0, 2_500.0)), Some(default.original.clone()));
    let identity = mdcap_audio::application_identity(std::process::id()).unwrap();
    let mut recorder = Recorder::spawn_logged();
    let selection = recorder.arm(display.id, None);
    recorder.request(Command::AcceptApplication {
        selection,
        options: Options {
            frame_rate: FrameRate::Display,
            sound: Sound::Application(identity.process),
            countdown: false,
            ..Options::default()
        },
        executable: identity.executable,
    });
    let before = recorder.until(|status| status.durable.fragments >= 2);
    assert!(before.sound_warning.is_none(), "{:?}", before.sound_warning);
    default.switch(&other).expect("switch the console default");
    let after =
        recorder.until(|status| status.durable.end_100ns > before.elapsed_100ns + 25_000_000);
    assert_eq!(after.phase, Phase::Running);
    desire(&mut recorder, selection, DesiredState::Stopped);
    let finished = recorder.until(|status| status.phase == Phase::Finished);
    drop(tone);
    drop(default);
    match finished.sound_warning.as_deref() {
        None => {}
        Some(warning) if warning.starts_with(APPLICATION_SOUND_INTERRUPTED) => {
            println!("REVIEW: process loopback was reactivated after the default change");
        }
        Some(warning) => panic!("application sound did not survive the change: {warning}"),
    }

    let clip = find_file(&recorder.root, CLIP_FILE).unwrap();
    let movie = read_index(&mut File::open(&clip).unwrap()).unwrap();
    let video = movie.video().unwrap();
    assert!(
        audio_track(&movie).end_100ns() >= video.end_100ns() - to_100ns(1, video.timescale),
        "AAC must run to the final video boundary"
    );
    let pcm = decoded_sound(&clip);
    // Half a second ending half a second before the end: well after the change.
    let recorded = tone_amplitude(
        pcm[pcm.len() - 48_000..pcm.len() - 24_000]
            .iter()
            .copied()
            .map(f64::from),
        RATE,
        250.0,
    );
    assert!(
        recorded > 400.0,
        "the application's tone must still be recorded after the change: {recorded}"
    );
}

/// The payload of a box directly inside a video sample entry.
fn entry_box<'a>(entry: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let mut rest = &entry[86..];
    while rest.len() >= 8 {
        let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        assert!(size >= 8 && size <= rest.len());
        let (child, tail) = rest.split_at(size);
        if &child[4..8] == kind {
            return Some(&child[8..]);
        }
        rest = tail;
    }
    None
}

/// The file's own statements of SDR colour, read without a player: the `colr` box says
/// sRGB transfer with BT.709 primaries and matrix in limited range, and the stored
/// parameter sets say the same (H.264, which the muxer writes) or nothing that differs.
fn check_sdr_signalling(entry: &[u8]) {
    use mdcap_mux::entry::Colour;
    let srgb = Colour::desktop_sdr();
    assert_eq!(
        entry_box(entry, b"colr"),
        Some(&b"nclx\0\x01\0\x0d\0\x01\0"[..]),
        "colr"
    );
    match &entry[4..8] {
        b"avc1" | b"avc3" => {
            let config = mdcap_mux::avc::DecoderConfig::from_entry(entry).unwrap();
            let sets = mdcap_mux::avc::access_unit(&config.parameter_sets).sps;
            assert!(!sets.is_empty());
            for sps in sets {
                assert_eq!(
                    mdcap_mux::avc::parse_sps(&sps).unwrap().colour,
                    Some(srgb),
                    "stored SPS VUI"
                );
            }
        }
        b"hvc1" => {
            // hvcC: 22 fixed bytes, then arrays of (type, count, (length, unit)...).
            let config = entry_box(entry, b"hvcC").expect("hvcC");
            let mut at = 23;
            let mut found = 0;
            for _ in 0..config[22] {
                let kind = config[at] & 0x3f;
                let count = u16::from_be_bytes([config[at + 1], config[at + 2]]);
                at += 3;
                for _ in 0..count {
                    let len = usize::from(u16::from_be_bytes([config[at], config[at + 1]]));
                    let unit = &config[at + 2..at + 2 + len];
                    at += 2 + len;
                    if kind == 33 {
                        let sps = mdcap_mux::hevc::parse_sps(unit).unwrap();
                        srgb.check_bitstream(sps.colour).expect("stored SPS VUI");
                        found += 1;
                    }
                }
            }
            assert!(found > 0, "hvcC holds no SPS");
        }
        b"av01" => {
            let config = entry_box(entry, b"av1C").expect("av1C");
            let obus = mdcap_mux::av1::obus(&config[4..]);
            let sequence = mdcap_mux::av1::parse_sequence_header(obus[0].payload).unwrap();
            srgb.check_bitstream(Some(sequence.colour))
                .expect("stored sequence header");
        }
        other => panic!("unexpected sample entry {other:?}"),
    }
}

/// Whether the adapter that captures `display` registers a hardware encoder for `codec`.
fn hardware_encoder(
    display: &mdcap_capture::Display,
    codec: mdcap_model::recording::Codec,
) -> bool {
    let source = WgcSource::prepare(SourceOptions {
        target: MediaTarget::Display(display.rect),
        pixel: Pixel::Fp16,
        pointer: false,
        hide_border: false,
    })
    .expect("capture source of the test display");
    mdcap_media::encoder::hardware_encoder_registered(source.device(), codec).unwrap()
}

fn check_codec(
    path: &Path,
    video: &mdcap_mux::movie::Track,
    codec: &str,
    entry: &[u8; 4],
    hdr: bool,
) {
    assert_eq!(&video.entry[4..8], entry);
    if !hdr {
        check_sdr_signalling(&video.entry);
    }
    let probe = media_tool("ffprobe.exe")
        .args(["-v", "error", "-select_streams", "v:0", "-count_frames", "-show_entries",
            "stream=codec_name,codec_tag_string,pix_fmt,color_range,color_space,color_transfer,color_primaries,nb_read_frames",
            "-of", "default=nw=1"])
        .arg(path).output().unwrap();
    assert!(
        probe.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let stream = checked(probe);
    let colour = if hdr {
        [
            "pix_fmt=yuv420p10le",
            "color_space=bt2020nc",
            "color_transfer=smpte2084",
            "color_primaries=bt2020",
        ]
    } else {
        [
            "pix_fmt=yuv420p",
            "color_space=bt709",
            "color_transfer=iec61966-2-1",
            "color_primaries=bt709",
        ]
    };
    for field in colour.into_iter().chain([
        "color_range=tv",
        &format!("codec_name={codec}"),
        &format!("codec_tag_string={}", std::str::from_utf8(entry).unwrap()),
        &format!("nb_read_frames={}", video.samples.len()),
    ]) {
        assert!(
            stream.lines().any(|line| line == field),
            "expected {field}: {stream}"
        );
    }
}

/// The hash of every decoded picture of the first video stream, in order. With `limit`,
/// decoding stops after that many pictures (a killed file ends in a torn fragment).
fn picture_hashes(path: &Path, limit: Option<usize>) -> Vec<String> {
    let mut ffmpeg = media_tool("ffmpeg.exe");
    ffmpeg
        .args(["-v", "error", "-xerror", "-threads", "1", "-i"])
        .arg(path)
        .args(["-map", "0:v:0"]);
    if let Some(limit) = limit {
        ffmpeg.args(["-frames:v", &limit.to_string()]);
    }
    let output = ffmpeg
        .args(["-fps_mode", "passthrough", "-f", "framehash", "-"])
        .output()
        .unwrap();
    checked(output)
        .lines()
        .filter(|line| line.starts_with("0,"))
        .map(|line| line.rsplit_once(',').unwrap().1.trim().to_owned())
        .collect()
}

fn live_codec(codec: mdcap_model::recording::Codec, ffmpeg_name: &str, entry: &[u8; 4]) {
    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0)
        .unwrap();
    // A machine without this hardware encoder has nothing to show for the row. The batch
    // reads this line and records the row as skipped.
    if !hardware_encoder(&display, codec) {
        println!(
            "SKIP: no hardware {} encoder on the capture adapter",
            codec.name()
        );
        return;
    }
    let window = TestWindow::open(display.rect.x + 40, display.rect.y + 40, true);
    let region = Rect::new(20, 20, 640, 480);
    let requested = (ffmpeg_name, entry);
    // Exercise the finished rewrite and a full minute followed by a hard process kill.
    for kill in [false, true] {
        let mut recorder = Recorder::spawn();
        let selection = recorder.arm(display.id, Some(region));
        recorder.accept_with(
            selection,
            Options {
                codec,
                countdown: false,
                cursor: false,
                sound: Sound::System,
                frame_rate: FrameRate::Fps60,
                ..Options::default()
            },
        );
        let started = recorder.until(|s| s.phase == Phase::Running);
        // An encoder that is there may still not start (a size or rate it refuses, a
        // first key the muxer cannot use). That is the fallback doing its work: the take
        // then has to be a whole H.264 take with the reason on the bar, checked below
        // exactly like a requested one, sound from the gate included.
        let (ffmpeg_name, entry) = match &started.video_warning {
            None => requested,
            Some(reason) => {
                assert_ne!(codec, mdcap_model::recording::Codec::H264, "{reason}");
                assert!(
                    reason.starts_with(codec.name()) && reason.ends_with("· H.264"),
                    "{reason}"
                );
                println!("REVIEW: {} did not start here: {reason}", codec.name());
                ("h264", b"avc3")
            }
        };
        recorder.until(|s| s.durable.fragments >= 2);
        for seconds in [10, 20, 30, 40, 50, 60]
            .into_iter()
            .take(if kill { 6 } else { 0 })
        {
            recorder.until(|s| s.elapsed_100ns >= seconds * 10_000_000);
        }
        let probe = FlashProbe::start(display.rect.x + 132, display.rect.y + 132);
        let reference = Click::start(false).flash(&window, probe);
        let after_flash = recorder.request(Command::Snapshot).elapsed_100ns;
        let durable = recorder.until(|s| s.durable.end_100ns > after_flash);
        let (path, movie) = if kill {
            recorder.child.kill().unwrap();
            recorder.child.wait().unwrap();
            let part = find_file(&recorder.root, PART_FILE).unwrap();
            let index = read_fragmented_index(&mut File::open(&part).unwrap()).unwrap();
            let video = index.movie.video().unwrap();
            assert!(index.whole_end >= durable.durable.bytes);
            assert!(video.end_100ns() >= 600_000_000);
            // Decode the original killed file up to the last complete fragment before repair.
            let killed = picture_hashes(&part, Some(video.samples.len()));
            assert_eq!(killed.len(), video.samples.len());
            let prefix = recorder.root.join("killed-prefix.mp4");
            io::copy(
                &mut File::open(&part).unwrap().take(index.whole_end),
                &mut File::create(&prefix).unwrap(),
            )
            .unwrap();
            // The prefix must decode before recovery, to the pictures of the killed file.
            // The recovered clip must keep that same end.
            assert!(picture_hashes(&prefix, None) == killed, "prefix pictures");
            check_codec(&prefix, video, ffmpeg_name, entry, false);
            check_av(
                &prefix,
                &index.movie,
                120,
                None,
                0,
                &reference,
                "killed prefix",
            );
            let report =
                recover_recordings(&recorder.root, &SystemFreeSpace, Instant::now() + TIMEOUT)
                    .unwrap();
            assert_eq!(report.recovered.len(), 1, "{report:?}");
            let path = find_file(&recorder.root, CLIP_FILE).unwrap();
            let movie = read_index(&mut File::open(&path).unwrap()).unwrap();
            assert_eq!(
                movie.video().unwrap().samples.len(),
                index.movie.video().unwrap().samples.len()
            );
            assert_eq!(
                movie.video().unwrap().end_100ns(),
                index.movie.video().unwrap().end_100ns()
            );
            // Recovery keeps every picture as it was: the same hashes in the same order.
            let recovered = picture_hashes(&path, None);
            assert_eq!(recovered.len(), killed.len());
            if let Some(at) = (0..killed.len()).find(|&at| recovered[at] != killed[at]) {
                panic!(
                    "picture {at} differs after recovery: {} before, {} after",
                    killed[at], recovered[at]
                );
            }
            (path, movie)
        } else {
            recorder.request(Command::SetDesired {
                selection,
                desired: DesiredState::Stopped,
            });
            recorder.until(|s| s.phase == Phase::Finished);
            let path = find_file(&recorder.root, CLIP_FILE).unwrap();
            let movie = read_index(&mut File::open(&path).unwrap()).unwrap();
            (path, movie)
        };
        check_codec(&path, movie.video().unwrap(), ffmpeg_name, entry, false);
        check_av(
            &path,
            &movie,
            120,
            None,
            0,
            &reference,
            if kill { "recovered" } else { "finished" },
        );
    }
}

#[test]
#[ignore = "laptop batch: desktop, audible endpoint, AV1 hardware MFT, FFmpeg and FFprobe"]
fn live_codec_av1() {
    live_codec(mdcap_model::recording::Codec::Av1, "av1", b"av01");
}

#[test]
#[ignore = "laptop batch: desktop, audible endpoint, HEVC hardware MFT, FFmpeg and FFprobe"]
fn live_codec_hevc() {
    live_codec(mdcap_model::recording::Codec::Hevc, "hevc", b"hvc1");
}

#[test]
#[ignore = "laptop batch: desktop, audible endpoint, H.264 hardware MFT, FFmpeg and FFprobe"]
fn live_codec_h264() {
    live_codec(mdcap_model::recording::Codec::H264, "h264", b"avc3");
}

#[test]
#[ignore = "reference hardware only: HDR enabled, HEVC Main10 and AV1 hardware MFTs, FFprobe"]
fn live_codec_hdr10() {
    use mdcap_model::recording::Codec;
    let (display, expected) = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .filter(|d| d.id != 0)
        .find_map(|d| {
            let source = WgcSource::prepare(SourceOptions {
                target: MediaTarget::Display(d.rect),
                pixel: Pixel::Fp16,
                pointer: false,
                hide_border: false,
            })
            .ok()?;
            source
                .hdr10_colour()
                .ok()
                .flatten()
                .map(|colour| (d, colour))
        })
        .expect("reference run requires an HDR display with mastering metadata");
    for (codec, ffmpeg_name, entry) in
        [(Codec::Hevc, "hevc", b"hvc1"), (Codec::Av1, "av1", b"av01")]
    {
        let mut recorder = Recorder::spawn();
        let selection = recorder.arm(display.id, Some(Rect::new(20, 20, 640, 480)));
        recorder.accept_with(
            selection,
            Options {
                codec,
                keep_hdr: true,
                countdown: false,
                cursor: false,
                ..Options::default()
            },
        );
        let durable = recorder.until(|s| s.durable.fragments >= 2);
        assert_eq!(durable.video_warning, None);
        recorder.request(Command::SetDesired {
            selection,
            desired: DesiredState::Stopped,
        });
        recorder.until(|s| s.phase == Phase::Finished);
        let path = find_file(&recorder.root, CLIP_FILE).unwrap();
        let movie = read_index(&mut File::open(&path).unwrap()).unwrap();
        let video = movie.video().unwrap();
        let payload = |kind: &[u8; 4]| {
            let mut rest = &video.entry[86..];
            while !rest.is_empty() {
                let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
                assert!(size >= 8);
                let (child, tail) = rest.split_at(size);
                if &child[4..8] == kind {
                    return &child[8..];
                }
                rest = tail;
            }
            panic!("missing MP4 box {}", std::str::from_utf8(kind).unwrap());
        };
        let mdcv = payload(b"mdcv");
        assert_eq!(mdcv.len(), 24);
        let xy = |offset| {
            (
                u16::from_be_bytes(mdcv[offset..offset + 2].try_into().unwrap()),
                u16::from_be_bytes(mdcv[offset + 2..offset + 4].try_into().unwrap()),
            )
        };
        let display = expected.mastering.unwrap();
        assert_eq!([xy(0), xy(4), xy(8)], display.primaries);
        assert_eq!(xy(12), display.white_point);
        assert_eq!(
            u32::from_be_bytes(mdcv[16..20].try_into().unwrap()),
            display.max_luminance
        );
        assert_eq!(
            u32::from_be_bytes(mdcv[20..24].try_into().unwrap()),
            display.min_luminance
        );
        assert_eq!(payload(b"clli"), [0, 0, 0, 0]);
        assert_eq!(payload(b"colr"), b"nclx\0\x09\0\x10\0\x09\0");
        check_codec(&path, video, ffmpeg_name, entry, true);
    }
}
