extern crate self as windows_core;
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    mem::ManuallyDrop,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
pub use windows::core::*;
use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, WAIT_OBJECT_0},
    Media::Audio::*,
    System::{
        Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0},
            BLOB, CLSCTX_ALL, COINIT_MULTITHREADED,
        },
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        Threading::{CreateEventW, GetCurrentProcess, GetProcessTimes, WaitForSingleObject},
        Variant::VT_BLOB,
    },
};

type AppResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion {
    result: Arc<Mutex<Option<std::result::Result<usize, HRESULT>>>>,
}
impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        op: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        unsafe {
            let mut hr = HRESULT(0);
            let mut unknown = None;
            op.unwrap().GetActivateResult(&mut hr, &mut unknown)?;
            let value = if hr.is_err() {
                Err(hr)
            } else if let Some(u) = unknown {
                Ok(u.into_raw() as usize)
            } else {
                Err(HRESULT(0x80004003u32 as i32))
            };
            *self.result.lock().unwrap() = Some(value);
        }
        Ok(())
    }
}
fn device() -> AppResult<IAudioClient> {
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        Ok(e.GetDefaultAudioEndpoint(eRender, eConsole)?
            .Activate(CLSCTX_ALL, None)?)
    }
}
fn process(pid: u32, exclude: bool) -> AppResult<IAudioClient> {
    unsafe {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: if exclude {
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                    } else {
                        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                    },
                },
            },
        };
        let pv = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: std::mem::size_of_val(&params) as u32,
                            pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
                        },
                    },
                }),
            },
        });
        let state = Arc::new(Mutex::new(None));
        let handler: IActivateAudioInterfaceCompletionHandler = Completion {
            result: state.clone(),
        }
        .into();
        let _operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*pv),
            &handler,
        )?;
        let start = Instant::now();
        loop {
            if let Some(r) = state.lock().unwrap().take() {
                let raw = r.map_err(windows::core::Error::from)?;
                let u = IUnknown::from_raw(raw as *mut _);
                return Ok(u.cast()?);
            }
            if start.elapsed() > Duration::from_secs(5) {
                return Err("activation timed out".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
fn cpu() -> u64 {
    unsafe {
        let (mut a, mut b, mut c, mut d) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut c, &mut d).is_err() {
            return 0;
        }
        fn n(t: FILETIME) -> u64 {
            ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
        }
        n(c) + n(d)
    }
}
fn wav(path: &str, data: &[u8]) -> AppResult<()> {
    let mut f = BufWriter::new(File::create(path)?);
    let len = data.len() as u32;
    f.write_all(b"RIFF")?;
    f.write_all(&(36 + len).to_le_bytes())?;
    f.write_all(b"WAVEfmt ")?;
    f.write_all(&16u32.to_le_bytes())?;
    f.write_all(&1u16.to_le_bytes())?;
    f.write_all(&2u16.to_le_bytes())?;
    f.write_all(&48000u32.to_le_bytes())?;
    f.write_all(&192000u32.to_le_bytes())?;
    f.write_all(&4u16.to_le_bytes())?;
    f.write_all(&16u16.to_le_bytes())?;
    f.write_all(b"data")?;
    f.write_all(&len.to_le_bytes())?;
    f.write_all(data)?;
    Ok(())
}
fn capture(pid: Option<u32>, exclude: bool, seconds: f64) -> AppResult<()> {
    unsafe {
        let before = cpu();
        let c = match pid {
            Some(p) => process(p, exclude)?,
            None => device()?,
        };
        if pid.is_none() {
            let p = c.GetMixFormat()?;
            let mix = *p;
            let (ch, rate, bits, tag) = (
                mix.nChannels,
                mix.nSamplesPerSec,
                mix.wBitsPerSample,
                mix.wFormatTag,
            );
            println!("device mix format: tag={tag:#x} channels={ch} rate={rate} bits={bits}");
            CoTaskMemFree(Some(p.cast()));
        } else {
            println!("process virtual device: caller-selected format");
        }
        let fmt = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 2,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 192000,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        c.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            0,
            0,
            &fmt,
            None,
        )?;
        let event = CreateEventW(None, false, false, PCWSTR::null())?;
        c.SetEventHandle(event)?;
        let cap: IAudioCaptureClient = c.GetService()?;
        let (mut ticks, mut frequency) = (0i64, 0i64);
        QueryPerformanceFrequency(&mut frequency)?;
        QueryPerformanceCounter(&mut ticks)?;
        let base = ((ticks as i128 * 10_000_000) / frequency as i128) as u64;
        c.Start()?;
        let start = Instant::now();
        let mut out = Vec::new();
        let (mut packets, mut gaps, mut disc, mut errors, mut overlaps) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut first = None;
        while start.elapsed().as_secs_f64() < seconds {
            let remaining = (seconds - start.elapsed().as_secs_f64()).max(0.0);
            if WaitForSingleObject(event, (remaining * 1000.0).ceil().min(1000.0) as u32)
                != WAIT_OBJECT_0
            {
                continue;
            }
            while cap.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags, mut pos, mut qpc) =
                    (std::ptr::null_mut(), 0, 0, 0, 0);
                cap.GetBuffer(
                    &mut data,
                    &mut n,
                    &mut flags,
                    Some(&mut pos),
                    Some(&mut qpc),
                )?;
                packets += 1;
                if flags & 1 != 0 {
                    disc += 1
                }
                if flags & 4 != 0 {
                    errors += 1
                }
                let mut skip = 0usize;
                if flags & 4 == 0 {
                    first.get_or_insert(qpc);
                    let target = ((qpc.saturating_sub(base) as u128 * 48000 + 5_000_000)
                        / 10_000_000) as usize;
                    let current = out.len() / 4;
                    if target > current {
                        if target > ((seconds + 2.0) * 48000.0) as usize {
                            cap.ReleaseBuffer(n)?;
                            return Err("packet timestamp outside recording window".into());
                        }
                        gaps += (target - current) as u64;
                        out.resize(target * 4, 0);
                    } else {
                        skip = (current - target).min(n as usize);
                        overlaps += skip as u64;
                    }
                }
                let len = (n as usize - skip) * 4;
                if flags & 2 != 0 {
                    out.resize(out.len() + len, 0)
                } else {
                    out.extend_from_slice(std::slice::from_raw_parts(data.add(skip * 4), len))
                }
                cap.ReleaseBuffer(n)?;
            }
        }
        c.Stop()?;
        CloseHandle(event)?;
        let wall_seconds = start.elapsed().as_secs_f64();
        out.resize((seconds * 48000.0).round() as usize * 4, 0);
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("out");
        fs::create_dir_all(&dir)?;
        let path = dir.join(if pid.is_some() {
            "process.wav"
        } else {
            "system.wav"
        });
        wav(path.to_str().ok_or("output path is not Unicode")?, &out)?;
        fs::write(
            path.with_extension("meta"),
            format!("{base} {wall_seconds:.9} {packets} {gaps} {disc} {errors} {overlaps}\n"),
        )?;
        println!("{}: PCM 48000 Hz stereo 16-bit; packets={packets}, gap_frames={gaps}, discontinuities={disc}, timestamp_errors={errors}, first_qpc_100ns={first:?}, origin_qpc_100ns={base}, overlaps={overlaps}, wall={wall_seconds:.6}s, CPU {:.3} ms",path.display(), (cpu()-before) as f64/10000.0);
        Ok(())
    }
}
fn run() -> AppResult<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    }
    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str| -> Option<&str> {
        args.windows(2)
            .find(|x| x[0] == name)
            .map(|x| x[1].as_str())
    };
    let seconds = value("--seconds").unwrap_or("5").parse::<f64>()?;
    if !seconds.is_finite() || !(0.1..=3600.0).contains(&seconds) {
        return Err("seconds must be between 0.1 and 3600".into());
    }
    match args.get(1).map(String::as_str) { Some("system")=>capture(None,false,seconds),Some("process")=>capture(Some(value("--pid").ok_or("missing --pid")?.parse()?),args.iter().any(|s|s=="--exclude"),seconds), Some("tone") => tone(value("--hz").unwrap_or("440").parse()?, seconds, value("--volume").unwrap_or("0.05").parse()?), Some("selftest") => selftest(), _=>Err("Usage: system --seconds S | process --pid P --seconds S [--exclude] | tone --hz F --seconds S --volume V | selftest".into()) }
}
fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1)
    }
}

// IAudioClock correlates a render stream position with QPC in 100 ns units.
fn tone(hz: f64, seconds: f64, volume: f64) -> AppResult<()> {
    if !hz.is_finite()
        || !(20.0..=20000.0).contains(&hz)
        || !volume.is_finite()
        || !(0.0..=0.05).contains(&volume)
    {
        return Err("tone requires 20..20000 Hz and volume 0..0.05".into());
    }
    unsafe {
        let c = device()?;
        let fmt = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 2,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 192000,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        c.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            0,
            0,
            &fmt,
            None,
        )?;
        let event = CreateEventW(None, false, false, PCWSTR::null())?;
        c.SetEventHandle(event)?;
        let render: IAudioRenderClient = c.GetService()?;
        let clock: IAudioClock = c.GetService()?;
        let frequency = clock.GetFrequency()?;
        let capacity = c.GetBufferSize()?;
        let total = (seconds * 48000.0).round() as u64;
        let mut written = 0u64;
        let mut clicks = Vec::new();
        let mut next_log = 0usize;
        let write_frames =
            |count: u32, written: &mut u64, clicks: &mut Vec<u64>| -> AppResult<()> {
                let p = render.GetBuffer(count)? as *mut i16;
                for i in 0..count as u64 {
                    let frame = *written + i;
                    let sample = if frame >= total {
                        0.0
                    } else if frame % 48000 == 24000 {
                        clicks.push(frame);
                        volume
                    } else {
                        volume * (std::f64::consts::TAU * hz * frame as f64 / 48000.0).sin()
                    };
                    let v = (sample * 32767.0).round() as i16;
                    *p.add(i as usize * 2) = v;
                    *p.add(i as usize * 2 + 1) = v;
                }
                render.ReleaseBuffer(count, 0)?;
                *written += count as u64;
                Ok(())
            };
        write_frames(capacity, &mut written, &mut clicks)?;
        c.Start()?;
        loop {
            if WaitForSingleObject(event, 2000) != WAIT_OBJECT_0 {
                return Err("render event timeout".into());
            }
            let (mut pos, mut qpc) = (0u64, 0u64);
            clock.GetPosition(&mut pos, Some(&mut qpc))?;
            // Clock units may differ from sample frames; interpolate from the correlated pair.
            let played = pos as f64 * 48000.0 / frequency as f64;
            while next_log < clicks.len() && played >= clicks[next_log] as f64 {
                let click_qpc =
                    qpc as f64 + (clicks[next_log] as f64 - played) * 10_000_000.0 / 48000.0;
                println!("CLICK {} {:.0}", clicks[next_log], click_qpc);
                next_log += 1;
            }
            if played >= total as f64 {
                break;
            }
            let available = capacity - c.GetCurrentPadding()?;
            if available > 0 {
                write_frames(available, &mut written, &mut clicks)?;
            }
        }
        c.Stop()?;
        CloseHandle(event)?;
        println!("tone hz={hz} volume={volume} render_clock_frequency={frequency}");
        Ok(())
    }
}
fn read_samples(name: &str) -> AppResult<Vec<f64>> {
    let bytes = fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("out")
            .join(name),
    )?;
    if bytes.len() < 44 || (bytes.len() - 44) % 4 != 0 {
        return Err("invalid WAV".into());
    }
    Ok(bytes[44..]
        .chunks_exact(4)
        .map(|x| i16::from_le_bytes([x[0], x[1]]) as f64 / 32768.0)
        .collect())
}
fn level(samples: &[f64], hz: f64) -> f64 {
    let omega = std::f64::consts::TAU * hz / 48000.0;
    let coeff = 2.0 * omega.cos();
    let (mut a, mut b) = (0.0, 0.0);
    for &x in samples {
        let v = x + coeff * a - b;
        b = a;
        a = v;
    }
    let amplitude = 2.0 * (a * a + b * b - coeff * a * b).max(0.0).sqrt() / samples.len() as f64;
    20.0 * amplitude.max(1e-15).log10()
}
fn selftest() -> AppResult<()> {
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe()?;
    let launch = |hz: &str| -> AppResult<std::process::Child> {
        Ok(Command::new(&exe)
            .args(["tone", "--hz", hz, "--seconds", "5", "--volume", "0.05"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?)
    };
    let first = launch("440")?;
    let second = launch("1000")?;
    let pid = first.id();
    std::thread::sleep(Duration::from_millis(350));
    let p = std::thread::spawn(move || -> std::result::Result<(), String> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(|e| e.to_string())?;
        }
        capture(Some(pid), false, 4.0).map_err(|e| e.to_string())
    });
    let s = std::thread::spawn(move || -> std::result::Result<(), String> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(|e| e.to_string())?;
        }
        capture(None, false, 4.0).map_err(|e| e.to_string())
    });
    let pr = p.join().map_err(|_| "process capture thread panicked")?;
    let sr = s.join().map_err(|_| "system capture thread panicked")?;
    let a = first.wait_with_output()?;
    let b = second.wait_with_output()?;
    if !a.status.success() || !b.status.success() {
        return Err(format!(
            "tone child failed: {} {}",
            String::from_utf8_lossy(&a.stderr),
            String::from_utf8_lossy(&b.stderr)
        )
        .into());
    }
    pr.map_err(|e| format!("process capture: {e}"))?;
    sr.map_err(|e| format!("system capture: {e}"))?;
    let text = String::from_utf8(a.stdout)?;
    let outdir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("out");
    fs::write(outdir.join("tone440.log"), &text)?;
    fs::write(outdir.join("tone1000.log"), &b.stdout)?;
    let proc = read_samples("process.wav")?;
    let sys = read_samples("system.wav")?;
    let p440 = level(&proc, 440.0);
    let p1000 = level(&proc, 1000.0);
    let s440 = level(&sys, 440.0);
    let s1000 = level(&sys, 1000.0);
    println!("Goertzel peak dBFS: process 440={p440:.2} 1000={p1000:.2}; system 440={s440:.2} 1000={s1000:.2}; isolation={:.2} dB",p440-p1000);
    let meta = fs::read_to_string(outdir.join("process.meta"))?;
    let base = meta
        .split_whitespace()
        .next()
        .ok_or("missing origin")?
        .parse::<u64>()?;
    let mut offsets = Vec::new();
    for line in text.lines() {
        let x: Vec<_> = line.split_whitespace().collect();
        if x.len() != 3 || x[0] != "CLICK" {
            continue;
        }
        let q = x[2].parse::<u64>()?;
        if q < base {
            continue;
        }
        let predicted = ((q - base) as f64 * 48000.0 / 10_000_000.0).round() as isize;
        let lo = (predicted - 4800).max(1) as usize;
        let hi = (predicted + 4800).min(proc.len() as isize - 1) as usize;
        if lo >= hi {
            continue;
        }
        let i = (lo..hi)
            .max_by(|&i, &j| {
                (proc[i] - proc[i - 1])
                    .abs()
                    .total_cmp(&(proc[j] - proc[j - 1]).abs())
            })
            .unwrap();
        let strength = (proc[i] - proc[i - 1]).abs();
        if strength < 0.01 {
            println!("click qpc={q} not detected, peak difference={strength:.5}");
            continue;
        }
        let offset = ((base as f64 + i as f64 * 10_000_000.0 / 48000.0) - q as f64) / 10000.0;
        println!("click render_qpc_100ns={q} frame={i} offset_ms={offset:.3} peak_difference={strength:.5}");
        offsets.push(offset);
    }
    if offsets.len() < 2 {
        return Err(format!(
            "only {} clicks detected; cannot determine spread",
            offsets.len()
        )
        .into());
    }
    let mean = offsets.iter().sum::<f64>() / offsets.len() as f64;
    let min = offsets.iter().copied().fold(f64::INFINITY, f64::min);
    let max = offsets.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    println!(
        "clicks={} mean_offset_ms={mean:.3} min_ms={min:.3} max_ms={max:.3} spread_ms={:.3}",
        offsets.len(),
        max - min
    );
    let check_meta = |name: &str, frames: usize| -> AppResult<bool> {
        let m = fs::read_to_string(outdir.join(name))?;
        let fields: Vec<_> = m.split_whitespace().collect();
        let wall: f64 = fields[1].parse()?;
        let packets: u64 = fields[2].parse()?;
        let errors: u64 = fields[5].parse()?;
        let duration = frames as f64 / 48000.0;
        println!(
            "{name}: WAV={duration:.6}s wall={wall:.6}s difference_ms={:.3}",
            (wall - duration) * 1000.0
        );
        Ok(packets > 0 && errors == 0 && (wall - duration).abs() < 0.020)
    };
    let valid_process = check_meta("process.meta", proc.len())?;
    let valid_system = check_meta("system.meta", sys.len())?;
    let pass = valid_process
        && valid_system
        && s440 > -70.0
        && s1000 > -70.0
        && p440 - p1000 >= 60.0
        && max - min <= 20.0
        && min >= -20.0
        && max <= 20.0;
    println!("automated criteria: {}", if pass { "PASS" } else { "FAIL" });
    if !pass {
        return Err("selftest criteria failed".into());
    }

    Ok(())
}
