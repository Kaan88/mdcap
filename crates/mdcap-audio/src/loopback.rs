use crate::{
    AudioResult, CHANNELS, Counters, Entry, Level, MixFormat, Packet, Ring, Segmenter,
    to_stereo_f32,
};
use std::{
    sync::{
        Arc, Mutex, PoisonError,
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
            WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize,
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

/// A consumer that lags longer than this loses the oldest sound.
const RING_SECONDS: usize = 20;
/// Until the mix rate is known.
const RING_FRAMES: usize = RING_SECONDS * 48_000;

/// Runs when the capture thread ends by any road, a panic included: records the failure
/// and closes the ring so the consumer is woken and learns of it.
pub(super) struct EndGuard {
    pub(super) ring: Ring,
    pub(super) failure: Arc<Mutex<Option<String>>>,
}
impl Drop for EndGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut f = self.failure.lock().unwrap_or_else(PoisonError::into_inner);
            f.get_or_insert_with(|| "the audio thread panicked".to_string());
        }
        self.ring.close();
    }
}

/// Where a recording's sound comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// No sound track: no thread, no audio client, no meter.
    Off,
    /// The mix of everything the default output plays.
    System,
}

/// A running capture. Entries arrive in `ring()` as stereo f32 at `sample_rate()` (the
/// endpoint's mix rate, not resampled); frame 0 of the device clock was at `origin_qpc()`.
pub struct Loopback {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<AudioResult<Counters>>>,
    failure: Arc<Mutex<Option<String>>>,
    level: Arc<Level>,
    ring: Ring,
    origin: u64,
    rate: u32,
    delivery_latency: Duration,
    period: Duration,
}

type Ready = Result<(u64, u32, Duration, Duration), String>;

impl Loopback {
    /// `Ok(None)` for `Source::Off`, without touching the audio system.
    pub fn start(source: Source) -> AudioResult<Option<Loopback>> {
        if source == Source::Off {
            return Ok(None);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(Level::default());
        let failure = Arc::new(Mutex::new(None));
        let ring = Ring::new(RING_FRAMES);
        let (ready_tx, ready_rx) = mpsc::channel::<Ready>();
        let thread = {
            let (stop, level, ring, failure) =
                (stop.clone(), level.clone(), ring.clone(), failure.clone());
            std::thread::Builder::new()
                .name("mdcap-audio".into())
                .spawn(move || {
                    let _guard = EndGuard {
                        ring: ring.clone(),
                        failure: failure.clone(),
                    };
                    capture(&stop, &level, &ring, &failure, ready_tx)
                })?
        };
        match ready_rx.recv() {
            Ok(Ok((origin, rate, delivery_latency, period))) => Ok(Some(Loopback {
                stop,
                thread: Some(thread),
                failure,
                level,
                ring,
                origin,
                rate,
                delivery_latency,
                period,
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

    /// QPC (100 ns units) read just before the device started.
    pub fn origin_qpc(&self) -> u64 {
        self.origin
    }

    /// The sample rate of every packet: the endpoint's mix rate.
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// The longest a captured frame can wait before delivery: the whole endpoint buffer plus
    /// one device period. An upper bound; the recorder measures the actual delay.
    pub fn delivery_latency(&self) -> Duration {
        self.delivery_latency
    }

    /// The engine's device period, the spacing of capture events.
    pub fn device_period(&self) -> Duration {
        self.period
    }

    pub fn level(&self) -> Arc<Level> {
        self.level.clone()
    }

    pub fn ring(&self) -> Ring {
        self.ring.clone()
    }

    /// True once the capture thread has ended, whether stopped or failed (device
    /// invalidated, for one). The ring is closed at the same moment, which wakes `wait`.
    pub fn is_finished(&self) -> bool {
        self.ring.is_closed()
    }

    /// Why the capture ended, if it failed.
    pub fn failure(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Stops, leaves what was captured in the ring (also after a failure, whose error is
    /// then returned) and reports the counters.
    pub fn stop(self) -> AudioResult<Counters> {
        self.stop_report().0
    }

    /// Stops the capture and separately reports an error that interrupted packet delivery.
    pub fn stop_report(mut self) -> (AudioResult<Counters>, Option<String>) {
        self.stop.store(true, Ordering::SeqCst);
        let result = match self.thread.take() {
            Some(t) => t
                .join()
                .unwrap_or_else(|_| Err("the audio thread panicked".into())),
            None => Err("already stopped".into()),
        };
        (result, self.failure())
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub(super) fn qpc_100ns() -> windows::core::Result<u64> {
    unsafe {
        let (mut ticks, mut frequency) = (0i64, 0i64);
        QueryPerformanceFrequency(&mut frequency)?;
        QueryPerformanceCounter(&mut ticks)?;
        Ok(((ticks as i128 * 10_000_000) / frequency as i128) as u64)
    }
}

pub(super) struct ComGuard;

impl ComGuard {
    pub(super) fn enter() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

/// Reads the endpoint's mix format (WAVEFORMATEX or WAVEFORMATEXTENSIBLE).
unsafe fn mix_format(p: *const WAVEFORMATEX) -> MixFormat {
    unsafe {
        let f = p.read_unaligned();
        let (tag, channels, rate, bits) = (
            f.wFormatTag,
            f.nChannels,
            f.nSamplesPerSec,
            f.wBitsPerSample,
        );
        let (float, channel_mask) = if tag == 0xFFFE {
            // WAVE_FORMAT_EXTENSIBLE: the first GUID field is the format tag (1 PCM, 3 float).
            let e = p.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned();
            (e.SubFormat.data1 == 3, e.dwChannelMask)
        } else {
            (tag == 3, 0)
        };
        MixFormat {
            sample_rate: rate,
            channels,
            bits,
            float,
            channel_mask,
        }
    }
}

pub(super) struct Endpoint {
    pub(super) client: IAudioClient,
    cap: IAudioCaptureClient,
    pub(super) event: Owned<windows::Win32::Foundation::HANDLE>,
    pub(super) format: crate::EndpointFormat,
    mix: MixFormat,
    segmenter: Segmenter,
    last_delivery: Instant,
    process_loopback: bool,
    check_process_buffer: bool,
}

#[derive(Debug)]
pub(super) struct UnsupportedMixFormat(pub MixFormat);

impl std::fmt::Display for UnsupportedMixFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unsupported mix format {:?}", self.0)
    }
}

impl std::error::Error for UnsupportedMixFormat {}

const PROCESS_PERIOD: Duration = Duration::from_millis(10);
/// The delivery window of process loopback until the virtual device reports a usable
/// buffer size, and the largest window accepted from it.
pub const PROCESS_WINDOW: Duration = Duration::from_millis(210);
/// The smallest delivery window accepted from the virtual device.
pub const PROCESS_WINDOW_MIN: Duration = Duration::from_millis(60);

fn process_delivery_window(frames: u32, rate: u32) -> Option<Duration> {
    let window = Duration::from_secs_f64(f64::from(frames) / f64::from(rate)) + PROCESS_PERIOD;
    (PROCESS_WINDOW_MIN..=PROCESS_WINDOW)
        .contains(&window)
        .then_some(window)
}

/// Decides, packet by packet, what a capture may publish.
pub(super) trait PacketGate {
    fn admit(&mut self, packet: &mut Packet, rate: u32) -> Admit;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Admit {
    Publish,
    Drop,
    /// Nothing from here on is wanted: stop draining.
    End,
}

pub(super) fn clip_at(packet: &mut Packet, stamp: u64, cutoff: u64, rate: u32) {
    let frames = u128::from(cutoff.saturating_sub(stamp)) * u128::from(rate) / 10_000_000;
    packet.frames = frames.min(u128::from(packet.frames)) as u32;
    packet.samples.truncate(packet.frames as usize * CHANNELS);
}

impl Endpoint {
    pub(super) fn open(device: &windows::Win32::Media::Audio::IMMDevice) -> AudioResult<Self> {
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            CLIENTS.fetch_add(1, Ordering::SeqCst);
            // The mix format is used as it is: no conversion by the engine.
            let wf = client.GetMixFormat()?;
            let fmt = mix_format(wf);
            if !fmt.supported() {
                CoTaskMemFree(Some(wf.cast()));
                return Err(UnsupportedMixFormat(fmt).into());
            }
            let init = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                2_000_000, // 200 ms
                0,
                wf,
                None,
            );
            CoTaskMemFree(Some(wf.cast()));
            init?;
            let mut period = 0i64;
            client.GetDevicePeriod(Some(&mut period), None)?;
            let period = Duration::from_nanos(period.max(1) as u64 * 100);
            let delivery_latency = Duration::from_secs_f64(
                f64::from(client.GetBufferSize()?) / f64::from(fmt.sample_rate),
            ) + period;
            Self::from_client(client, fmt, period, delivery_latency)
        }
    }

    pub(super) fn open_process(client: IAudioClient) -> AudioResult<Self> {
        let rate = crate::RATE;
        let wf = WAVEFORMATEX {
            wFormatTag: 1, // PCM
            nChannels: 2,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mix = MixFormat {
            sample_rate: rate,
            channels: 2,
            bits: 16,
            float: false,
            channel_mask: 0,
        };
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                0,
                0,
                &wf,
                None,
            )?;
            // The virtual endpoint does not implement GetDevicePeriod.
            let mut endpoint = Self::from_client(client, mix, PROCESS_PERIOD, PROCESS_WINDOW)?;
            endpoint.process_loopback = true;
            endpoint.check_process_buffer = true;
            Ok(endpoint)
        }
    }

    fn from_client(
        client: IAudioClient,
        fmt: MixFormat,
        period: Duration,
        delivery_latency: Duration,
    ) -> AudioResult<Self> {
        unsafe {
            let event = Owned::new(CreateEventW(None, false, false, PCWSTR::null())?);
            client.SetEventHandle(*event)?;
            let cap: IAudioCaptureClient = client.GetService()?;
            Ok(Self {
                client,
                cap,
                event,
                format: crate::EndpointFormat {
                    rate: fmt.sample_rate,
                    period,
                    delivery_latency,
                },
                mix: fmt,
                segmenter: Segmenter::new(0, fmt.sample_rate),
                last_delivery: Instant::now(),
                process_loopback: false,
                check_process_buffer: false,
            })
        }
    }

    pub(super) fn start(&mut self, ring: &Ring) -> AudioResult<u64> {
        let origin = qpc_100ns()?;
        self.segmenter = Segmenter::new(origin, self.format.rate);
        ring.set_capacity(RING_SECONDS * self.format.rate as usize);
        unsafe { self.client.Start()? };
        Ok(origin)
    }

    /// Returns true once WASAPI has no queued packets.
    pub(super) fn drain(&mut self, level: &Level, ring: &Ring) -> windows::core::Result<bool> {
        self.drain_gated(level, ring, None)
    }

    /// Drains through `gate`, which sees every packet after it leaves WASAPI and before it
    /// is published. Returns true once nothing more is queued or the gate ended the capture.
    pub(super) fn drain_gated(
        &mut self,
        level: &Level,
        ring: &Ring,
        mut gate: Option<&mut dyn PacketGate>,
    ) -> windows::core::Result<bool> {
        let cap = &self.cap;
        unsafe {
            for _ in 0..64 {
                if cap.GetNextPacketSize()? == 0 {
                    return Ok(true);
                }
                let (mut data, mut n, mut flags, mut pos, mut qpc_stamp) =
                    (std::ptr::null_mut(), 0, 0, 0u64, 0u64);
                cap.GetBuffer(
                    &mut data,
                    &mut n,
                    &mut flags,
                    Some(&mut pos),
                    Some(&mut qpc_stamp),
                )?;
                if n == 0 {
                    return Ok(true);
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let samples = if silent {
                    vec![0.0; n as usize * CHANNELS]
                } else {
                    let bytes =
                        std::slice::from_raw_parts(data, n as usize * self.mix.frame_bytes());
                    to_stereo_f32(bytes, &self.mix)
                };
                let release = cap.ReleaseBuffer(n);
                if !self.process_loopback {
                    // As on main: the meter and the ring get a packet that was read even
                    // if releasing its buffer then fails.
                    level.feed(&samples);
                }
                let now = Instant::now();
                let late = now.duration_since(self.last_delivery) > 2 * self.format.period;
                self.last_delivery = now;
                let mut packet = Packet {
                    frames: n,
                    device_frame: pos,
                    // GetBuffer already converts the stamp to 100 ns units.
                    qpc: (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0)
                        .then_some(qpc_stamp),
                    discontinuity: flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0,
                    silent,
                    samples,
                };
                if self.process_loopback {
                    release?;
                    if let Some(gate) = gate.as_deref_mut() {
                        match gate.admit(&mut packet, self.format.rate) {
                            Admit::Publish => {}
                            Admit::Drop => continue,
                            Admit::End => return Ok(true),
                        }
                    }
                    level.feed(&packet.samples);
                    // The virtual device's positions are not used: the consumer places
                    // process sound by its stamps and frame count alone.
                    ring.push(Entry::Packet(packet));
                    if std::mem::take(&mut self.check_process_buffer)
                        && let Ok(frames) = self.client.GetBufferSize()
                        && let Some(window) = process_delivery_window(frames, self.format.rate)
                    {
                        ring.push(Entry::DeliveryLatency(window));
                    }
                    continue;
                }
                if let Some(reason) = self.segmenter.classify(&mut packet, late) {
                    ring.push(Entry::Break(reason));
                }
                ring.push(Entry::Packet(packet));
                release?;
            }
            // Keep draining even if the engine has not signaled again yet.
            windows::Win32::System::Threading::SetEvent(*self.event)?;
        }
        Ok(false)
    }

    pub(super) fn stop(&self) -> windows::core::Result<()> {
        unsafe { self.client.Stop() }
    }
}

fn capture(
    stop: &AtomicBool,
    level: &Level,
    ring: &Ring,
    failure: &Mutex<Option<String>>,
    ready: mpsc::Sender<Ready>,
) -> AudioResult<Counters> {
    let setup = || -> AudioResult<_> {
        let guard = ComGuard::enter()?;
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let mut endpoint = Endpoint::open(&device)?;
            let origin = endpoint.start(ring)?;
            Ok((guard, endpoint, origin))
        }
    };
    let (_guard, mut endpoint, origin) = match setup() {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return Err(e);
        }
    };
    let format = endpoint.format;
    let _ = ready.send(Ok((
        origin,
        format.rate,
        format.delivery_latency,
        format.period,
    )));

    let run = (|| -> AudioResult<()> {
        unsafe {
            loop {
                if !stop.load(Ordering::SeqCst) {
                    match WaitForSingleObject(*endpoint.event, 100) {
                        WAIT_OBJECT_0 | WAIT_TIMEOUT => (),
                        _ => return Err(windows::core::Error::from_thread().into()),
                    }
                }
                endpoint.drain(level, ring)?;
                if stop.load(Ordering::SeqCst) {
                    break;
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = &run {
        *failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error.to_string());
    }
    let stopped = endpoint.stop().map_err(Into::into);
    run.and(stopped)?;
    let mut counters = endpoint.segmenter.counters.clone();
    counters.dropped_frames = ring.dropped_frames();
    Ok(counters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_delivery_uses_a_provisional_window_and_rejects_bad_buffer_sizes() {
        assert_eq!(PROCESS_WINDOW, Duration::from_millis(210));
        assert_eq!(process_delivery_window(0, crate::RATE), None);
        assert_eq!(process_delivery_window(u32::MAX, crate::RATE), None);
        assert_eq!(
            process_delivery_window(crate::RATE / 10, crate::RATE),
            Some(Duration::from_millis(110))
        );
    }

    #[test]
    fn off_creates_no_client_and_no_thread() {
        let before = clients_created();
        assert!(Loopback::start(Source::Off).unwrap().is_none());
        assert_eq!(clients_created(), before);
    }

    /// Opens the real loopback for a moment. Nothing is played and no setting is changed.
    /// A machine without an output device is skipped. Only things that hold on any
    /// hardware are asserted. Capturing a real tone is a manual check (see the crate docs).
    #[test]
    fn system_loopback_starts_and_stops_quietly() {
        let Ok(Some(loopback)) = Loopback::start(Source::System) else {
            eprintln!("no output device; skipped");
            return;
        };
        assert!(clients_created() >= 1);
        assert!(loopback.origin_qpc() > 0);
        assert!(loopback.sample_rate() >= 8_000);
        assert!(!loopback.is_finished());
        let ring = loopback.ring();
        let first = ring.wait(Duration::from_millis(400));
        let counters = loopback.stop().unwrap();
        let mut all = first.entries;
        all.extend(ring.take());
        let packets = all.iter().filter(|e| matches!(e, Entry::Packet(_))).count() as u64;
        assert_eq!(packets, counters.packets);
        for e in &all {
            if let Entry::Packet(p) = e {
                assert_eq!(p.samples.len(), p.frames as usize * CHANNELS);
            }
        }
        assert!(ring.is_closed());
    }

    #[test]
    fn a_panic_in_the_capture_thread_closes_the_ring_and_sets_the_failure() {
        let ring = Ring::new(10);
        let failure = Arc::new(Mutex::new(None));
        let (r, f) = (ring.clone(), failure.clone());
        let t = std::thread::spawn(move || {
            let _guard = EndGuard {
                ring: r,
                failure: f,
            };
            panic!("boom");
        });
        assert!(t.join().is_err());
        assert!(ring.is_closed());
        assert!(failure.lock().unwrap().is_some());
    }

    #[test]
    fn dropping_a_running_capture_stops_it() {
        let Ok(Some(loopback)) = Loopback::start(Source::System) else {
            return;
        };
        let ring = loopback.ring();
        drop(loopback);
        assert!(ring.is_closed());
    }
}
