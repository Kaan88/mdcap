use crate::{AudioResult, CHANNELS, Counters, Level, Packet, Placer, Ring, SAMPLE_RATE};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
            AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
            WAVEFORMATEX, eConsole, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
            },
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{CreateEventW, WaitForSingleObject},
        },
    },
    core::{Owned, PCWSTR},
};

static CLIENTS: AtomicUsize = AtomicUsize::new(0);

/// How many audio clients this process has created. Tests use it to show that "Off" opens
/// nothing.
pub fn clients_created() -> usize {
    CLIENTS.load(Ordering::SeqCst)
}

/// Where a recording's sound comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// No sound track: no thread, no audio client, no meter.
    Off,
    /// The mix of everything the default output plays.
    System,
}

/// A running capture. The sound arrives in `ring()` as 48 kHz stereo f32 with frame 0 at
/// `origin_qpc()`; `level()` is the meter for the bar.
pub struct Loopback {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<AudioResult<Counters>>,
    level: Arc<Level>,
    ring: Ring,
    origin: u64,
}

impl Loopback {
    /// `Ok(None)` for `Source::Off`, without touching the audio system.
    pub fn start(source: Source) -> AudioResult<Option<Loopback>> {
        if source == Source::Off {
            return Ok(None);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(Level::default());
        let ring = Ring::new(SAMPLE_RATE as usize * 10);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u64, String>>();
        let thread = {
            let (stop, level, ring) = (stop.clone(), level.clone(), ring.clone());
            std::thread::Builder::new()
                .name("mdcap-audio".into())
                .spawn(move || capture(&stop, &level, ring, ready_tx))?
        };
        match ready_rx.recv() {
            Ok(Ok(origin)) => Ok(Some(Loopback {
                stop,
                thread,
                level,
                ring,
                origin,
            })),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e.into())
            }
            Err(_) => Err(match thread.join() {
                Ok(Err(e)) => e,
                _ => "the audio thread ended before it started".into(),
            }),
        }
    }

    /// QPC (100 ns units) read just before the device started: frame 0 of the sound.
    pub fn origin_qpc(&self) -> u64 {
        self.origin
    }

    pub fn level(&self) -> Arc<Level> {
        self.level.clone()
    }

    pub fn ring(&self) -> Ring {
        self.ring.clone()
    }

    /// Stops, drains what was captured into the ring (also after a capture error, whose
    /// error is then returned) and reports the placement counters.
    pub fn stop(self) -> AudioResult<Counters> {
        self.stop.store(true, Ordering::SeqCst);
        self.thread
            .join()
            .map_err(|_| "the audio thread panicked")?
    }
}

fn qpc_100ns() -> windows::core::Result<u64> {
    unsafe {
        let (mut ticks, mut frequency) = (0i64, 0i64);
        QueryPerformanceFrequency(&mut frequency)?;
        QueryPerformanceCounter(&mut ticks)?;
        Ok(((ticks as i128 * 10_000_000) / frequency as i128) as u64)
    }
}

struct ComGuard;
impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn capture(
    stop: &AtomicBool,
    level: &Level,
    ring: Ring,
    ready: mpsc::Sender<Result<u64, String>>,
) -> AudioResult<Counters> {
    let setup = || -> AudioResult<_> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let guard = ComGuard;
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let endpoint = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
            CLIENTS.fetch_add(1, Ordering::SeqCst);
            // The engine converts whatever the device mixes to what we ask for.
            let fmt = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: CHANNELS as u16,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                2_000_000, // 200 ms
                0,
                &fmt,
                None,
            )?;
            let (mut period, mut _min) = (0i64, 0i64);
            client.GetDevicePeriod(Some(&mut period), None)?;
            let event = Owned::new(CreateEventW(None, false, false, PCWSTR::null())?);
            client.SetEventHandle(*event)?;
            let cap: IAudioCaptureClient = client.GetService()?;
            Ok((guard, client, cap, event, period))
        }
    };
    let (_guard, client, cap, event, period) = match setup() {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return Err(e);
        }
    };
    let period = Duration::from_nanos(period.max(1) as u64 * 100);

    // Frame 0 of the sound is the QPC reading just before Start.
    let origin = qpc_100ns()?;
    let sink_ring = ring.clone();
    let mut placer = Placer::new(
        move |s: &[f32]| {
            sink_ring.push(s);
            Ok(())
        },
        origin,
        SAMPLE_RATE as usize * 3600 * 24,
    );
    if let Err(e) = unsafe { client.Start() } {
        let _ = ready.send(Err(e.to_string()));
        return Err(e.into());
    }
    let _ = ready.send(Ok(origin));

    let run = (|| -> AudioResult<()> {
        let mut last_delivery = Instant::now();
        unsafe {
            while !stop.load(Ordering::SeqCst) {
                match WaitForSingleObject(*event, 100) {
                    WAIT_OBJECT_0 | WAIT_TIMEOUT => (),
                    _ => return Err(windows::core::Error::from_thread().into()),
                }
                while cap.GetNextPacketSize()? > 0 {
                    let (mut data, mut n, mut flags, mut pos, mut qpc) =
                        (std::ptr::null_mut(), 0, 0, 0u64, 0u64);
                    cap.GetBuffer(
                        &mut data,
                        &mut n,
                        &mut flags,
                        Some(&mut pos),
                        Some(&mut qpc),
                    )?;
                    if n == 0 {
                        break;
                    }
                    let flagged = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
                    let stamp = (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0)
                        .then_some((pos, qpc));
                    let pcm: Vec<f32> = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 {
                        (0..n as usize * CHANNELS)
                            .map(|i| data.cast::<f32>().add(i).read_unaligned())
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let release = cap.ReleaseBuffer(n);
                    level.feed(&pcm);
                    let now = Instant::now();
                    placer.push(Packet {
                        frames: n,
                        after_break: flagged || now.duration_since(last_delivery) > 2 * period,
                        stamp,
                        pcm,
                    })?;
                    last_delivery = now;
                    release?;
                }
            }
        }
        Ok(())
    })();
    let stopped = unsafe { client.Stop() }.map_err(Into::into);
    // Every exit drains what was accepted.
    let finished = placer.finish();
    run.and(stopped)?;
    finished?;
    Ok(placer.counters.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_creates_no_client_and_no_thread() {
        let before = clients_created();
        assert!(Loopback::start(Source::Off).unwrap().is_none());
        assert_eq!(clients_created(), before);
    }

    /// Opens the real loopback for a moment. Nothing is played and no setting is changed.
    /// A machine without an output device is skipped.
    #[test]
    fn system_loopback_starts_and_stops_quietly() {
        let Ok(Some(loopback)) = Loopback::start(Source::System) else {
            eprintln!("no output device; skipped");
            return;
        };
        assert!(clients_created() >= 1);
        assert!(loopback.origin_qpc() > 0);
        std::thread::sleep(Duration::from_millis(400));
        let ring = loopback.ring();
        let counters = loopback.stop().unwrap();
        let (start, samples) = ring.take();
        assert_eq!(start, 0);
        assert_eq!(samples.len() % CHANNELS, 0);
        assert_eq!(counters.gaps + counters.overlaps, 0);
    }
}
