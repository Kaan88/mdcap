mod aac_pause;
mod capture;
mod encoder;
mod gpu;
mod hevc;
mod inventory;
mod key_probe;
mod mux_boxes;
mod mux_check;
mod mux_oracle;
mod mux_test;
mod muxed;
mod stats;
mod survival;
mod timing;
mod tone;
mod vlc;

use capture::Capture;
use encoder::{Encoder, Writer};
use gpu::{Converter, Gpu};
use stats::Stats;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::{
    core::*,
    Win32::{Media::MediaFoundation::*, System::WinRT::*},
};

pub fn fail(s: &str) -> Error {
    Error::new(HRESULT(0x80004005u32 as i32), s)
}
pub fn at<T>(r: Result<T>, label: &str) -> Result<T> {
    r.map_err(|e| Error::new(e.code(), format!("{label}: {e}")))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlStage {
    BeforeOutput,
    AfterOutput,
    AfterInput,
}

pub struct Config {
    codec_index: usize,
    fps: u32,
    seconds: u32,
    size: (u32, u32),
    synthetic: bool,
    mdcap: bool,
    variable: bool,
    offset: i64,
    tone: bool,
    level: Option<u32>,
    h264_profile: u32,
    probe_controls: Option<ControlStage>,
    low_latency: bool,
    force_keys: bool,
    arm_ms: Option<u32>,
    countdown_ms: u32,
    audio_delay_ms: u32,
}
impl Config {
    fn codec(&self) -> GUID {
        inventory::CODECS[self.codec_index].1
    }
    fn parse(args: &[String]) -> Result<Self> {
        let mut c = Self {
            codec_index: 0,
            fps: 143,
            seconds: 5,
            size: (0, 0),
            synthetic: false,
            mdcap: false,
            variable: false,
            offset: 0,
            tone: false,
            level: None,
            h264_profile: eAVEncH264VProfile_High.0 as u32,
            probe_controls: None,
            low_latency: true,
            force_keys: false,
            arm_ms: None,
            countdown_ms: 0,
            audio_delay_ms: 0,
        };
        let mut args = args.iter();
        while let Some(key) = args.next() {
            if key == "--synthetic" {
                c.synthetic = true;
                continue;
            }
            if key == "--variable" {
                c.variable = true;
                continue;
            }
            if key == "--tone" {
                c.tone = true;
                continue;
            }
            if key == "--force-keys" {
                c.force_keys = true;
                continue;
            }
            let value = args.next().ok_or_else(|| fail("option needs a value"))?;
            let num = || value.parse::<u32>().map_err(|_| fail("invalid integer"));
            match key.as_str() {
                "--codec" => {
                    c.codec_index = inventory::CODECS
                        .iter()
                        .position(|(s, _)| s == value)
                        .ok_or_else(|| fail("expected av1, hevc or h264"))?
                }
                "--mux" if value == "mdcap" => c.mdcap = true,
                "--offset-ms" => c.offset = num()? as i64 * 10_000,
                "--fps" => c.fps = num()?,
                "--seconds" => c.seconds = num()?,
                "--arm-ms" => c.arm_ms = Some(num()?),
                "--countdown-ms" => c.countdown_ms = num()?,
                "--audio-delay-ms" => c.audio_delay_ms = num()?,
                "--level" => c.level = Some(num()?),
                "--h264-profile" => {
                    c.h264_profile = match value.as_str() {
                        "main" => eAVEncH264VProfile_Main.0 as u32,
                        "high" => eAVEncH264VProfile_High.0 as u32,
                        _ => return Err(fail("expected H.264 profile main or high")),
                    }
                }
                "--probe-controls" => {
                    c.probe_controls = Some(match value.as_str() {
                        "before-output" => ControlStage::BeforeOutput,
                        "after-output" => ControlStage::AfterOutput,
                        "after-input" => ControlStage::AfterInput,
                        _ => {
                            return Err(fail("expected before-output, after-output or after-input"))
                        }
                    })
                }
                "--low-latency" => {
                    c.low_latency = match value.as_str() {
                        "on" => true,
                        "off" => false,
                        _ => return Err(fail("expected low-latency on or off")),
                    }
                }
                "--region" => {
                    let (w, h) = value.split_once('x').ok_or_else(|| fail("expected WxH"))?;
                    c.size = (
                        w.parse().map_err(|_| fail("width"))?,
                        h.parse().map_err(|_| fail("height"))?,
                    );
                    if c.size.0 == 0 || c.size.1 == 0 {
                        return Err(fail("zero extent"));
                    }
                }
                _ => return Err(fail("unknown option")),
            }
        }
        if c.fps == 0 || c.seconds == 0 || c.seconds > 600 {
            return Err(fail("expected positive fps and 1..600 seconds"));
        }
        if c.variable && !c.synthetic || c.tone && !c.mdcap {
            return Err(fail(
                "--variable requires --synthetic and --tone requires --mux mdcap",
            ));
        }
        if c.force_keys && !c.mdcap {
            return Err(fail("--force-keys requires --mux mdcap"));
        }
        if c.arm_ms.is_some() && c.synthetic
            || (c.arm_ms.is_some() || c.countdown_ms != 0 || c.audio_delay_ms != 0) && !c.force_keys
        {
            return Err(fail(
                "start timing options require --force-keys; --arm-ms uses live WGC",
            ));
        }
        Ok(c)
    }
}
fn out() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("out")
}
fn disk_bytes(dir: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for item in fs::read_dir(dir)? {
        let item = item?;
        let ty = item.file_type()?;
        if ty.is_dir() {
            total += disk_bytes(&item.path())?
        } else if ty.is_file() {
            total += item.metadata()?.len();
        }
    }
    Ok(total)
}
fn file_size(p: &Path) -> u64 {
    fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}
fn cleanup(p: &Path) -> Result<()> {
    if file_size(p) > 500_000_000 {
        fs::remove_file(p)?;
        println!("removed measured file over 500 MB");
    }
    Ok(())
}
unsafe fn record(mut c: Config) -> Result<()> {
    let mut requested = Instant::now();
    let mark = |label| -> Result<()> {
        if c.force_keys {
            println!("{label}_qpc_hns={}", stats::qpc_hns()?);
        }
        Ok(())
    };
    if c.arm_ms.is_none() {
        mark("start_request")?;
    }
    let g = at(Gpu::new(), "D3D11/Media Foundation device setup")?;
    let rect = g.display.DesktopCoordinates;
    if c.size == (0, 0) {
        c.size = (
            (rect.right - rect.left) as u32,
            (rect.bottom - rect.top) as u32,
        );
    }
    if !c.size.0.is_multiple_of(2)
        || !c.size.1.is_multiple_of(2)
        || c.size.0 > 16384
        || c.size.1 > 16384
    {
        return Err(fail("NV12 dimensions must be even and at most 16384"));
    }
    let codec = inventory::CODECS[c.codec_index].0;
    let source = if c.synthetic { "synthetic" } else { "wgc" };
    let path = out().join(format!(
        "{codec}-{source}-{}-{}-{}.mp4",
        c.fps,
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
    ));
    let baseline = disk_bytes(Path::new(env!("CARGO_MANIFEST_DIR")))?;
    if baseline > 2_900_000_000 {
        return Err(fail("disk budget"));
    }
    println!(
        "codec={codec} source={source} size={}x{} fps={} seconds={} level={:?}",
        c.size.0, c.size.1, c.fps, c.seconds, c.level
    );
    let mut cap = None;
    if let Some(ms) = c.arm_ms {
        let armed = at(Capture::new(&g, c.size), "armed WGC setup")?;
        mark("source_armed")?;
        let until = Instant::now() + Duration::from_millis(u64::from(ms));
        while Instant::now() < until {
            drop(
                armed.next(
                    until
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(20)),
                )?,
            );
        }
        cap = Some(armed);
        requested = Instant::now();
        mark("start_request")?;
    }
    let mut enc = at(Encoder::new(&c, &g), "encoder setup")?;
    let cv = at(
        Converter::new(&g, &c, &enc.input),
        "video processor / allocator setup",
    )?;
    let mut writer = Writer::new(&path, &c)?;
    at(enc.start(), "MFT streaming start")?;
    if !c.synthetic && cap.is_none() {
        cap = Some(at(Capture::new(&g, c.size), "WGC setup")?);
        mark("source_armed")?;
    }
    let mut stats = Stats::default();
    let init = Instant::now();
    while !enc.ready() {
        enc.pump(&mut writer, &mut stats)?;
        if init.elapsed() > Duration::from_secs(3) {
            return Err(fail("first NeedInput timeout"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    mark("first_input_credit")?;
    let countdown = requested + Duration::from_millis(u64::from(c.countdown_ms));
    while Instant::now() < countdown {
        let left = countdown.saturating_duration_since(Instant::now());
        if let Some(cap) = &cap {
            drop(cap.next(left.min(Duration::from_millis(20)))?);
        } else {
            std::thread::sleep(left);
        }
    }
    let gate = if c.force_keys { stats::qpc_hns()? } else { 0 };
    if c.force_keys {
        println!(
            "admission_gate_qpc_hns={gate} countdown_ms={}",
            c.countdown_ms
        );
    }
    let total = c.seconds as u64 * c.fps as u64;
    let tick = |n: u64| ((n as u128 * 10_000_000) / c.fps as u128) as i64;
    let mut slot = 0;
    let native_rate =
        inventory::active_hz(&g.display).is_some_and(|hz| c.fps.saturating_add(1) >= hz);
    let mut first_pts = None;
    let mut last_pts = None;
    let mut timer = timing::GpuTimer::new(&g)?;
    let cpu = stats::cpu(false)?;
    let mut previous_delivery = None;
    let wall = Instant::now();
    let duration = Duration::from_secs(c.seconds as u64);
    println!("READY {} {}", stats::qpc_hns()?, path.display());
    std::io::stdout().flush()?;
    let mut next_disk_check = Duration::from_secs(1);
    let result = (|| -> Result<()> {
        while wall.elapsed() < duration {
            if wall.elapsed() >= next_disk_check {
                if baseline + file_size(&path) > 2_900_000_000 {
                    return Err(fail("disk budget reached"));
                }
                next_disk_check += Duration::from_secs(1);
            }
            let (pts, frame_duration) = if let Some(cap) = &cap {
                let wait_ms = if enc.waiting() > 0 { 1 } else { 20 };
                let Some(f) = cap.next(
                    (duration - wall.elapsed().min(duration)).min(Duration::from_millis(wait_ms)),
                )?
                else {
                    enc.pump(&mut writer, &mut stats)?;
                    continue;
                };
                let t = Instant::now();
                let raw = f.SystemRelativeTime()?.Duration;
                if raw < gate {
                    continue;
                }
                stats.delivered += 1;
                if first_pts.is_none() {
                    mark("first_capture")?;
                }
                let stamp = raw - *first_pts.get_or_insert(raw);
                let age = stats::qpc_hns()? - raw;
                if age >= 0 {
                    stats
                        .capture_age
                        .push(Duration::from_nanos(age as u64 * 100));
                }
                // Assign compositor frames to requested cadence slots, preserving original PTS.
                let bucket = (stamp as i128 * c.fps as i128 + 5_000_000) / 10_000_000;
                if !native_rate && last_pts == Some(bucket) {
                    stats.throttle += 1;
                    continue;
                }
                last_pts = Some(bucket);
                let size = f.ContentSize()?;
                if size.Width < c.size.0 as i32 || size.Height < c.size.1 as i32 {
                    return Err(fail("display shrank below region"));
                }
                cv.copy(&g, &Capture::texture(&f)?);
                f.Close()?;
                stats.source.push(t.elapsed());
                (stamp, tick(1))
            } else {
                if slot == total {
                    std::thread::sleep(duration.saturating_sub(wall.elapsed()));
                    break;
                }
                let target =
                    Duration::from_nanos((slot as u128 * 1_000_000_000 / c.fps as u128) as u64);
                while enc.waiting() > 0 && wall.elapsed() < target {
                    enc.pump(&mut writer, &mut stats)?;
                    if enc.waiting() > 0 {
                        std::thread::sleep(
                            Duration::from_micros(250).min(target.saturating_sub(wall.elapsed())),
                        );
                    }
                }
                std::thread::sleep(target.saturating_sub(wall.elapsed()));
                let due = (wall.elapsed().as_nanos() * c.fps as u128 / 1_000_000_000)
                    .min(total as u128) as u64;
                stats.schedule += due.saturating_sub(slot);
                slot = due;
                if slot >= total {
                    break;
                }
                let key_probe_hold = c.force_keys
                    && slot >= u64::from(c.fps) * 7 / 4
                    && slot < u64::from(c.fps) * 9 / 4;
                if key_probe_hold || c.variable && slot % 3 == 2 {
                    slot += 1;
                    continue;
                }
                let t = Instant::now();
                if stats.delivered == 0 {
                    mark("first_capture")?;
                }
                cv.draw(&g, slot);
                stats.source.push(t.elapsed());
                stats.delivered += 1;
                slot += 1;
                (tick(slot - 1), tick(slot) - tick(slot - 1))
            };
            let arrival = Instant::now();
            if let Some(previous) = previous_delivery.replace(arrival) {
                stats.interval.push(arrival - previous);
            }
            enc.pump(&mut writer, &mut stats)?;
            if enc.waiting() >= 4 {
                stats.busy += 1;
                continue;
            }
            let t = Instant::now();
            let pair = timer.start()?;
            let converted = cv.convert();
            timer.end(pair);
            let sample = match converted {
                Ok(s) => s,
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => {
                    stats.surfaces += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            stats.convert.push(t.elapsed());
            let pts = pts + c.offset;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(frame_duration.max(1))?;
            enc.enqueue(sample, pts, &mut stats)?;
        }
        if c.synthetic {
            stats.schedule += total - slot;
        }
        drop(cap);
        enc.drain(&mut writer, &mut stats)?;
        enc.finish_key_probe();
        enc.check_timestamp_probe()?;
        writer.finish()
    })();
    let elapsed = wall.elapsed().as_secs_f64();
    let cpu_seconds = stats::cpu(false)? - cpu;
    let cpu_percent = cpu_seconds * 100. / elapsed;
    println!(
        "observed_wall_fps={:.3} outside_sync_mft_cpu_pct_core={:.2} sync_mft_caller_cpu_s={:.5}",
        enc.encoded as f64 / elapsed,
        (cpu_seconds - stats.encoder_caller_cpu).max(0.) * 100. / elapsed,
        stats.encoder_caller_cpu
    );
    let bytes = file_size(&path);
    println!(
        concat!("delivered={} submitted={} encoded={} written={} missed_schedule={} ",
                "dropped_rate_limit={} dropped_full_queue={} dropped_allocator={} missing_output={} ",
                "held_fps={:.3} wall_s={:.4} process_cpu_pct_core={:.2} bytes={} bytes_per_minute={:.0}"),
        stats.delivered, enc.submitted, enc.encoded, writer.written, stats.schedule, stats.throttle,
        stats.busy, stats.surfaces, enc.submitted.saturating_sub(enc.encoded),
        enc.encoded as f64/c.seconds as f64,elapsed,cpu_percent,bytes,bytes as f64*60./c.seconds as f64
    );
    stats.gpu_vp = timer.finish()?;
    stats.print();
    drop(writer);
    cleanup(&path)?;
    result
}
unsafe fn dispatch() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    const USAGE: &str = "list | verify NAME.mp4 | verify-paused PATH audio|silent | aac-pause-probe DIR | mux-test [--check RUN | --case CASE] | record or kill-test [--codec av1|hevc|h264] [--fps N] [--seconds S] [--synthetic] [--region WxH] [--level 60] [--mux mdcap] [--tone] [--variable] [--offset-ms N] [--h264-profile main|high] [--probe-controls before-output|after-output|after-input] [--low-latency on|off] [--force-keys] [--arm-ms N] [--countdown-ms N] [--audio-delay-ms N]";
    match args.first().map(String::as_str) {
        Some("aac-pause-probe") if args.len() == 2 => aac_pause::run(Path::new(&args[1])),
        Some("verify-paused") if args.len() == 3 => {
            let require_audio = match args[2].as_str() {
                "audio" => true,
                "silent" => false,
                _ => return Err(fail("verify-paused PATH audio|silent")),
            };
            let path = Path::new(&args[1]);
            let mf_video = survival::verify(path);
            println!("Media Foundation decoded video (frames, end seconds): {mf_video:?}");
            let mf_audio = if require_audio {
                Some(survival::verify_audio(path))
            } else {
                None
            };
            if let Some(result) = &mf_audio {
                println!("Media Foundation decoded audio (samples per channel): {result:?}");
            }
            let vlc = vlc::play(path, require_audio);
            println!("{vlc:?}");
            if mf_video?.0 == 0 || mf_audio.transpose()?.is_some_and(|n| n == 0) {
                return Err(fail("empty Media Foundation decode"));
            }
            vlc?;
            Ok(())
        }
        Some("mux-test") => mux_test::run(&args[1..]),
        Some("list") => inventory::list(),
        Some("record") => record(Config::parse(&args[1..])?),
        Some("verify") if args.len() == 2 => {
            let path = out().join(&args[1]);
            if !path.canonicalize()?.starts_with(out().canonicalize()?) {
                return Err(fail("verify expects a file in out"));
            }
            let (count, end) = survival::verify(&path)?;
            println!("decoded_frames={count} decoded_end_s={end:.5}");
            Ok(())
        }
        Some("kill-test") => survival::kill(&args[1..]),
        _ => Err(fail(USAGE)),
    }
}
fn main() {
    if std::env::args().any(|arg| arg == "--force-keys") {
        let launch = unsafe { stats::qpc_hns() };
        println!("process_entry_qpc_hns={launch:?}");
    }
    let result = unsafe {
        (|| -> Result<()> {
            RoInitialize(RO_INIT_MULTITHREADED)?;
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let result = dispatch();
            MFShutdown()?;
            RoUninitialize();
            result
        })()
    };
    if let Err(e) = result {
        eprintln!("ERROR {e}");
        std::process::exit(1);
    }
}
