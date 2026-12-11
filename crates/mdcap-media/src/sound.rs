//! Preview sound at the system's edge: AAC-LC access units decoded to PCM by Media
//! Foundation's own decoder, and a WASAPI shared-mode render stream on the default output
//! whose device clock the editor's preview follows.
//!
//! Everything here runs on the one thread that made it (the editor's sound worker), in the
//! multithreaded apartment [`Apartment::enter`] joins. Nothing here depends on the
//! recorder's AAC encoder.
//!
//! Deliberately not here: when to play, which position, flushing on a seek, muting outside a
//! kept range and the preview clock. Those are the editor's (`mdcap-app`, `ui/sound.rs`).

use crate::decoder::MediaFoundation;
use std::{
    cell::Cell,
    marker::PhantomData,
    mem::ManuallyDrop,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, PROPERTYKEY, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::{
            Audio::{
                AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE, EDataFlow, ERole,
                IAudioClient, IAudioClock, IAudioRenderClient, IAudioStreamVolume,
                IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
                MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
            },
            MediaFoundation::*,
        },
        System::{
            Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance},
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
        },
    },
    core::{Error, PCWSTR, Result, implement},
};

/// COM (multithreaded) and Media Foundation for the calling thread, for as long as this
/// lives. Make it first on the sound thread and drop it last.
///
/// ```compile_fail
/// use mdcap_media::sound::Apartment;
/// let apartment = Apartment::enter().unwrap();
/// std::thread::spawn(move || drop(apartment));
/// ```
pub struct Apartment(#[allow(dead_code)] MediaFoundation, PhantomData<Rc<()>>);

impl Apartment {
    pub fn enter() -> Result<Self> {
        MediaFoundation::start().map(|mf| Self(mf, PhantomData))
    }
}

/// An auto-reset event another thread sets to wake the sound thread from [`wait`].
pub struct Wake(HANDLE);

// SAFETY: An event handle may be set and waited on from any thread.
unsafe impl Send for Wake {}
// SAFETY: As above; `SetEvent` is thread-safe.
unsafe impl Sync for Wake {}

impl Wake {
    pub fn new() -> Result<Self> {
        // SAFETY: An unnamed auto-reset event, closed in `drop`.
        unsafe { CreateEventW(None, false, false, None).map(Self) }
    }

    pub fn signal(&self) {
        // SAFETY: The handle is open while `self` lives.
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        // SAFETY: Owned since `new`.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Why [`wait`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Woken {
    /// [`Wake::signal`], or the default output changed (see [`DeviceWatch::changed`]).
    Wake,
    /// The render stream has room for more sound.
    Device,
    Timeout,
    /// The wait itself failed. Waiting again would only fail again: the caller stops.
    Failed,
}

/// Sleeps until `wake` is set, the device asks for sound (only when `render` is given) or
/// the timeout passes; `None` waits without one, which is how a paused preview sleeps.
pub fn wait(wake: &Wake, render: Option<&Render>, timeout: Option<Duration>) -> Woken {
    let handles: Vec<HANDLE> = [Some(wake.0), render.map(|r| r.event)]
        .into_iter()
        .flatten()
        .collect();
    let ms = timeout.map_or(INFINITE, |t| {
        u32::try_from(t.as_millis()).unwrap_or(INFINITE - 1)
    });
    // SAFETY: Both handles stay open for the call.
    let result = unsafe { WaitForMultipleObjects(&handles, false, ms) };
    if result == WAIT_OBJECT_0 {
        Woken::Wake
    } else if result.0 == WAIT_OBJECT_0.0 + 1 {
        Woken::Device
    } else if result == WAIT_TIMEOUT {
        Woken::Timeout
    } else {
        Woken::Failed
    }
}

/// Decoded sound: interleaved `f32` frames in the stream's own channel count, and the
/// recording time of the first frame (100 ns units).
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub pts: i64,
    pub samples: Vec<f32>,
}

fn pcm_output_score(output: &IMFMediaType, preferred: u32) -> Result<Option<(u32, bool)>> {
    // SAFETY: The attributes belong to the media type made by this thread's transform.
    unsafe {
        let subtype = output.GetGUID(&MF_MT_SUBTYPE)?;
        let float = subtype == MFAudioFormat_Float;
        if !float
            && !(subtype == MFAudioFormat_PCM
                && output.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) == Ok(16))
        {
            return Ok(None);
        }
        let Ok(channels) = output.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) else {
            return Ok(None);
        };
        if !(1..=u32::from(RENDER_CHANNELS)).contains(&channels) {
            return Ok(None);
        }
        let score = u32::from(channels == preferred) * 2 + u32::from(float);
        Ok(Some((score, float)))
    }
}

/// Media Foundation's AAC decoder for raw (unframed) AAC-LC access units, as an MP4 stores
/// them. Each access unit gives its block of PCM at once: the transform is synchronous.
pub struct AacDecoder {
    transform: IMFTransform,
    channels: u16,
    rate: u32,
    float: bool,
    capacity: u32,
    /// Where the next block starts, for an output the decoder left unstamped.
    next: Option<i64>,
}

impl AacDecoder {
    /// A decoder for the stream the AudioSpecificConfig `config` describes, which plays
    /// `rate` frames a second in `channels` channels (read from that same config). The PCM
    /// it gives may differ (the decoder may, for one, give stereo for mono): [`rate`] and
    /// [`channels`] say what comes out.
    ///
    /// [`rate`]: Self::rate
    /// [`channels`]: Self::channels
    pub fn new(config: &[u8], rate: u32, channels: u16) -> Result<Self> {
        // SAFETY: COM calls on an object this thread created.
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&CMSAACDecMFT, None, CLSCTX_INPROC_SERVER)?;
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(channels))?;
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            // Raw access units, no ADTS or LOAS framing.
            input.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            // HEAACWAVEINFO after its WAVEFORMATEX: payload type, profile (0xFE: none
            // given), struct type, two reserved fields; then the AudioSpecificConfig.
            let mut user = vec![0u8; 12];
            user[2..4].copy_from_slice(&0xFEu16.to_le_bytes());
            user.extend_from_slice(config);
            input.SetBlob(&MF_MT_USER_DATA, &user)?;
            transform.SetInputType(0, &input, 0)?;
            // Use the decoder's stereo fold-down for surround input. Prefer float
            // within the desired layout.
            let preferred = u32::from(channels.min(RENDER_CHANNELS));
            let mut best: Option<(u32, IMFMediaType, bool)> = None;
            for i in 0.. {
                let Ok(o) = transform.GetOutputAvailableType(0, i) else {
                    break;
                };
                let Some((score, float)) = pcm_output_score(&o, preferred)? else {
                    continue;
                };
                if best.as_ref().is_none_or(|(b, _, _)| score > *b) {
                    best = Some((score, o, float));
                }
            }
            let (_, output, is_float) = best.ok_or_else(|| {
                Error::new(
                    MF_E_INVALIDMEDIATYPE,
                    "The AAC decoder offers no PCM output",
                )
            })?;
            transform.SetOutputType(0, &output, 0)?;
            let set = transform.GetOutputCurrentType(0)?;
            let channels = u16::try_from(set.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?)
                .ok()
                .filter(|&c| c > 0)
                .ok_or_else(|| {
                    Error::new(MF_E_INVALIDMEDIATYPE, "The AAC decoder gives no channels")
                })?;
            let rate = set
                .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                .ok()
                .filter(|&r| r > 0)
                .ok_or_else(|| {
                    Error::new(MF_E_INVALIDMEDIATYPE, "The AAC decoder gives no rate")
                })?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let capacity = transform
                .GetOutputStreamInfo(0)?
                .cbSize
                .max(2048 * 4 * u32::from(channels.max(1)));
            Ok(Self {
                transform,
                channels,
                rate,
                float: is_float,
                capacity,
                next: None,
            })
        }
    }

    /// Channels of the PCM this decoder gives.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Frames a second of the PCM this decoder gives.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Drops everything the decoder holds, as after a seek: the next access unit starts a
    /// new run. Its first block lacks the previous unit's overlap, so callers decode one
    /// unit before the one they need and discard its sound.
    pub fn flush(&mut self) -> Result<()> {
        self.next = None;
        // SAFETY: A message to this thread's transform.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        }
    }

    /// Decodes one access unit whose first frame is at `pts` (100 ns) and which lasts
    /// `duration`. Returns the blocks that came out, each at the decoder's own time stamp
    /// (the input's, carried through). Media Foundation's decoder holds one unit back, so
    /// a unit's sound usually comes out with the next one; [`drain`](Self::drain) gives
    /// the last.
    pub fn decode(&mut self, unit: &[u8], pts: i64, duration: i64) -> Result<Vec<Block>> {
        self.next.get_or_insert(pts);
        // SAFETY: The buffer is locked only while copied; the sample is owned here.
        unsafe {
            let buffer = MFCreateMemoryBuffer(unit.len().max(1) as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(unit.as_ptr(), ptr, unit.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(unit.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(duration)?;
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        self.outputs()
    }

    /// The sound still held at the end of the stream. The decoder then starts a new run.
    pub fn drain(&mut self) -> Result<Vec<Block>> {
        // SAFETY: A message to this thread's transform.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        let blocks = self.outputs();
        self.next = None;
        // SAFETY: As above.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        blocks
    }

    fn outputs(&mut self) -> Result<Vec<Block>> {
        let mut blocks = Vec::new();
        // SAFETY: Buffers are locked only while copied; samples are owned here.
        unsafe {
            loop {
                let out = MFCreateSample()?;
                out.AddBuffer(&MFCreateMemoryBuffer(self.capacity)?)?;
                let mut data = MFT_OUTPUT_DATA_BUFFER {
                    pSample: ManuallyDrop::new(Some(out)),
                    ..Default::default()
                };
                let mut status = 0;
                let result =
                    self.transform
                        .ProcessOutput(0, std::slice::from_mut(&mut data), &mut status);
                let out = ManuallyDrop::take(&mut data.pSample);
                ManuallyDrop::drop(&mut data.pEvents);
                match result {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    r => r?,
                }
                let Some(out) = out else { break };
                let at = out.GetSampleTime().ok().or(self.next).unwrap_or_default();
                let contiguous = out.ConvertToContiguousBuffer()?;
                let (mut p, mut n) = (std::ptr::null_mut(), 0);
                contiguous.Lock(&mut p, None, Some(&mut n))?;
                let bytes = std::slice::from_raw_parts(p, n as usize);
                let samples: Vec<f32> = if self.float {
                    bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| f32::from_le_bytes(*c))
                        .collect()
                } else {
                    bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0)
                        .collect()
                };
                contiguous.Unlock()?;
                let frames = samples.len() / usize::from(self.channels.max(1));
                self.next = Some(at + (frames as i64 * 10_000_000) / i64::from(self.rate.max(1)));
                if !samples.is_empty() {
                    blocks.push(Block { pts: at, samples });
                }
            }
        }
        Ok(blocks)
    }
}

impl Drop for AacDecoder {
    fn drop(&mut self) {
        // SAFETY: Ends the stream this decoder began.
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

/// Channels the render stream takes: the preview always plays stereo; the audio engine
/// converts to the device's own layout and rate.
pub const RENDER_CHANNELS: u16 = 2;

#[implement(IMMNotificationClient)]
struct Notifications {
    changed: Arc<AtomicBool>,
    wake: Arc<Wake>,
}

impl IMMNotificationClient_Impl for Notifications_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eConsole {
            self.changed.store(true, Ordering::Release);
            self.wake.signal();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

/// Says when the default output for the console role changes. It lives as long as the sound
/// worker, apart from any stream, so a change that comes just after a stream failed (an
/// unplugged device reports both, in either order) is still seen. The system calls it on a
/// thread of its own: it only sets a flag and wakes the worker.
pub struct DeviceWatch {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    changed: Arc<AtomicBool>,
}

impl DeviceWatch {
    pub fn new(wake: Arc<Wake>) -> Result<Self> {
        // SAFETY: COM calls on objects this thread created.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let changed = Arc::new(AtomicBool::new(false));
            let client: IMMNotificationClient = Notifications {
                changed: Arc::clone(&changed),
                wake,
            }
            .into();
            enumerator.RegisterEndpointNotificationCallback(&client)?;
            Ok(Self {
                enumerator,
                client,
                changed,
            })
        }
    }

    /// Whether the default output changed since the last call.
    pub fn changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

impl Drop for DeviceWatch {
    fn drop(&mut self) {
        // SAFETY: Registered in `new`.
        unsafe {
            let _ = self
                .enumerator
                .UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

/// The COM side of a stream, released before its event is closed.
struct Stream {
    client: IAudioClient,
    render: IAudioRenderClient,
    clock: IAudioClock,
    volume: IAudioStreamVolume,
}

/// How long a halt holds the stream at zero volume before stopping it: about one engine
/// period, so the engine ramps the playing sound down instead of cutting it.
const FADE_OUT: Duration = Duration::from_millis(12);

/// A WASAPI shared-mode render stream on the default output, event driven, fed stereo
/// `f32` at the recording's own rate (the engine converts). Stopped until [`start`](Self::start).
pub struct Render {
    stream: Option<Stream>,
    event: HANDLE,
    buffer: u32,
    frequency: u64,
    qpc_frequency: i64,
    running: Cell<bool>,
}

impl Render {
    /// Opens the default output for `rate` frames a second.
    pub fn open(rate: u32) -> Result<Self> {
        // SAFETY: COM calls on objects this thread created; the event is closed in drop.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let block = RENDER_CHANNELS * 4;
            let format = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: RENDER_CHANNELS,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * u32::from(block),
                nBlockAlign: block,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                0,
                0,
                &format,
                None,
            )?;
            let event = CreateEventW(None, false, false, None)?;
            let opened = (|| -> Result<_> {
                client.SetEventHandle(event)?;
                let buffer = client.GetBufferSize()?;
                let render: IAudioRenderClient = client.GetService()?;
                let clock: IAudioClock = client.GetService()?;
                let volume: IAudioStreamVolume = client.GetService()?;
                let frequency = clock.GetFrequency()?;
                let mut qpc_frequency = 0;
                QueryPerformanceFrequency(&mut qpc_frequency)?;
                Ok((buffer, render, clock, volume, frequency, qpc_frequency))
            })();
            let (buffer, render, clock, volume, frequency, qpc_frequency) = match opened {
                Ok(parts) => parts,
                Err(error) => {
                    drop(client);
                    let _ = CloseHandle(event);
                    return Err(error);
                }
            };
            Ok(Self {
                stream: Some(Stream {
                    client,
                    render,
                    clock,
                    volume,
                }),
                event,
                buffer,
                frequency: frequency.max(1),
                qpc_frequency: qpc_frequency.max(1),
                running: Cell::new(false),
            })
        }
    }

    fn stream(&self) -> &Stream {
        self.stream.as_ref().expect("released only in drop")
    }

    /// Frames the stream can take now.
    pub fn free(&self) -> Result<u32> {
        // SAFETY: A query on this thread's client.
        let padding = unsafe { self.stream().client.GetCurrentPadding()? };
        Ok(self.buffer.saturating_sub(padding))
    }

    /// Frames still queued and not yet played.
    pub fn queued(&self) -> Result<u32> {
        // SAFETY: A query on this thread's client.
        unsafe { self.stream().client.GetCurrentPadding() }
    }

    /// Queues interleaved stereo frames; at most [`free`](Self::free) of them.
    /// If cancelled while getting or filling the buffer, releases it as silence.
    pub fn write(&self, stereo: &[f32], current: &dyn Fn() -> bool) -> Result<bool> {
        let frames = (stereo.len() / usize::from(RENDER_CHANNELS)) as u32;
        if frames == 0 {
            return Ok(current());
        }
        if !current() {
            return Ok(false);
        }
        let render = &self.stream().render;
        // SAFETY: The buffer holds `frames` stereo f32 frames until released.
        unsafe {
            let data = render.GetBuffer(frames)?;
            std::ptr::copy_nonoverlapping(
                stereo.as_ptr(),
                data.cast::<f32>(),
                frames as usize * usize::from(RENDER_CHANNELS),
            );
            let current = current();
            let flags = if current {
                0
            } else {
                AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
            };
            render.ReleaseBuffer(frames, flags)?;
            Ok(current)
        }
    }

    pub fn start(&self) -> Result<()> {
        // SAFETY: A call on this thread's client.
        unsafe { self.stream().client.Start()? };
        self.running.set(true);
        Ok(())
    }

    /// Stops the stream and drops everything queued, and the position starts again at 0:
    /// nothing written before this is heard after it. A playing stream is first turned
    /// down to silence for about one engine period, so it fades instead of clicking.
    pub fn halt(&self, fade: bool) -> Result<()> {
        let stream = self.stream();
        // SAFETY: Calls on this thread's client. Reset needs a stopped stream.
        unsafe {
            let silent = [0.0f32; RENDER_CHANNELS as usize];
            let faded = fade && self.running.get() && stream.volume.SetAllVolumes(&silent).is_ok();
            if faded {
                std::thread::sleep(FADE_OUT);
            }
            stream.client.Stop()?;
            self.running.set(false);
            stream.client.Reset()?;
            if faded {
                stream
                    .volume
                    .SetAllVolumes(&[1.0f32; RENDER_CHANNELS as usize])?;
            }
            Ok(())
        }
    }

    /// How much of the stream has been heard since the last [`halt`](Self::halt) (100 ns
    /// units), and the monotonic instant the device read that position.
    pub fn position(&self) -> Result<(i64, Instant)> {
        let (mut position, mut qpc) = (0u64, 0u64);
        // SAFETY: Fills two stack values.
        unsafe {
            self.stream()
                .clock
                .GetPosition(&mut position, Some(&mut qpc))?
        };
        let mut now_qpc = 0i64;
        // SAFETY: Fills a stack value.
        unsafe { QueryPerformanceCounter(&mut now_qpc)? };
        let now = Instant::now();
        let heard = (u128::from(position) * 10_000_000 / u128::from(self.frequency)) as i64;
        // The position's counter reading is in 100 ns units.
        let now_100ns = (i128::from(now_qpc) * 10_000_000 / i128::from(self.qpc_frequency)) as i64;
        let ago = Duration::from_nanos((now_100ns.saturating_sub(qpc as i64)).max(0) as u64 * 100);
        Ok((heard, now.checked_sub(ago).unwrap_or(now)))
    }
}

impl Drop for Render {
    fn drop(&mut self) {
        // SAFETY: The client stops and every interface on it is released before the event
        // it signals is closed.
        unsafe {
            if let Some(stream) = self.stream.take() {
                let _ = stream.client.Stop();
                drop(stream);
            }
            let _ = CloseHandle(self.event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_wait_consumes_a_wake_once_and_sleeps_without_a_timeout() {
        let wake = Wake::new().unwrap();
        wake.signal();
        assert_eq!(wait(&wake, None, Some(Duration::ZERO)), Woken::Wake);
        assert_eq!(wait(&wake, None, Some(Duration::ZERO)), Woken::Timeout);
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| wait(&wake, None, None));
            wake.signal();
            assert_eq!(worker.join().unwrap(), Woken::Wake);
        });
    }

    #[test]
    fn a_pcm_output_without_a_channel_count_is_skipped() {
        let _mf = Apartment::enter().unwrap();
        // SAFETY: The test creates and uses the media type in its own COM apartment.
        unsafe {
            let output = MFCreateMediaType().unwrap();
            output
                .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)
                .unwrap();
            assert_eq!(pcm_output_score(&output, 2).unwrap(), None);
            output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).unwrap();
            assert_eq!(pcm_output_score(&output, 2).unwrap(), Some((3, true)));
        }
    }

    /// Splits an ADTS stream into raw access units and the AudioSpecificConfig its first
    /// header implies (AAC-LC only).
    fn adts(bytes: &[u8]) -> (Vec<u8>, u32, u16, Vec<Vec<u8>>) {
        const RATES: [u32; 13] = [
            96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
        ];
        let mut units = Vec::new();
        let mut at = 0;
        let mut config = None;
        while at + 7 <= bytes.len() {
            let h = &bytes[at..];
            assert_eq!((h[0], h[1] & 0xf0), (0xff, 0xf0), "ADTS sync at {at}");
            let protection_absent = h[1] & 1 == 1;
            let profile = (h[2] >> 6) + 1;
            let rate_index = (h[2] >> 2) & 0xf;
            let channels = ((h[2] & 1) << 2) | (h[3] >> 6);
            let len =
                (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
            let header = if protection_absent { 7 } else { 9 };
            config.get_or_insert((profile, rate_index, channels));
            units.push(bytes[at + header..at + len].to_vec());
            at += len;
        }
        let (profile, rate_index, channels) = config.unwrap();
        assert_eq!(profile, 2, "AAC-LC");
        let asc = vec![
            (profile << 3) | (rate_index >> 1),
            ((rate_index & 1) << 7) | (channels << 3),
        ];
        (asc, RATES[rate_index as usize], u16::from(channels), units)
    }

    /// Rising zero crossings per second of one channel, over a window.
    fn frequency(channel: &[f32], rate: u32) -> f64 {
        let crossings = channel
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        crossings as f64 * f64::from(rate) / channel.len() as f64
    }

    #[test]
    fn aac_access_units_decode_to_the_tones_they_carry_and_a_flush_starts_again() {
        let (asc, rate, channels, units) =
            adts(include_bytes!("../tests/fixtures/sine-1k-500-48k.aac"));
        assert_eq!((rate, channels), (48_000, 2));
        let _mf = Apartment::enter().unwrap();
        let mut decoder = AacDecoder::new(&asc, rate, channels).unwrap();
        let unit = |i: usize| i as i64 * 1024 * 10_000_000 / i64::from(rate);
        let mut blocks = Vec::new();
        for (i, data) in units.iter().enumerate() {
            blocks.extend(
                decoder
                    .decode(data, unit(i), unit(i + 1) - unit(i))
                    .unwrap(),
            );
        }
        blocks.extend(decoder.drain().unwrap());
        // One block of 1024 frames per access unit, stamped with that unit's time (the
        // decoder holds one back; the drain gives the last).
        assert_eq!(
            blocks.iter().map(|b| b.pts).collect::<Vec<_>>(),
            (0..units.len()).map(unit).collect::<Vec<_>>()
        );
        assert!(blocks.iter().all(|b| b.samples.len() == 2048));
        let pcm: Vec<f32> = blocks.into_iter().flat_map(|b| b.samples).collect();
        assert!(pcm.iter().all(|s| s.is_finite()));
        // Past the encoder's priming and before its tail: 1 kHz at 0.5 left, 500 Hz at
        // 0.25 right.
        let steady = &pcm[2 * 2048..2 * 8192];
        let left: Vec<f32> = steady.iter().step_by(2).copied().collect();
        let right: Vec<f32> = steady.iter().skip(1).step_by(2).copied().collect();
        assert!(
            (frequency(&left, rate) - 1000.0).abs() < 15.0,
            "{}",
            frequency(&left, rate)
        );
        assert!(
            (frequency(&right, rate) - 500.0).abs() < 15.0,
            "{}",
            frequency(&right, rate)
        );
        let peak = |c: &[f32]| c.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((peak(&left) - 0.5).abs() < 0.05, "{}", peak(&left));
        assert!((peak(&right) - 0.25).abs() < 0.03, "{}", peak(&right));

        // After a flush, decoding resumes mid-stream: one unit of pre-roll, then the same
        // sound as the uninterrupted run (the overlap is rebuilt).
        decoder.flush().unwrap();
        let mut again = Vec::new();
        for (i, data) in units.iter().enumerate().take(8).skip(4) {
            for block in decoder
                .decode(data, unit(i), unit(i + 1) - unit(i))
                .unwrap()
            {
                assert!(block.pts >= unit(4));
                if block.pts >= unit(5) {
                    again.extend(block.samples);
                }
            }
        }
        assert_eq!(again.len(), 2 * 2048);
        let reference = &pcm[5 * 2048..7 * 2048];
        let error = again
            .iter()
            .zip(reference)
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        assert!(error < 1e-3, "resumed decode differs by {error}");
    }

    #[test]
    fn mono_at_44_1_khz_decodes_in_the_layout_the_decoder_reports() {
        let (asc, rate, channels, units) =
            adts(include_bytes!("../tests/fixtures/sine-1k-mono-44k.aac"));
        assert_eq!((rate, channels), (44_100, 1));
        let _mf = Apartment::enter().unwrap();
        let mut decoder = AacDecoder::new(&asc, rate, channels).unwrap();
        // The input's channel count is offered, and taken.
        assert_eq!((decoder.rate(), decoder.channels()), (44_100, 1));
        let unit = |i: usize| i as i64 * 1024 * 10_000_000 / i64::from(rate);
        let mut pcm = Vec::new();
        for (i, data) in units.iter().enumerate() {
            for block in decoder
                .decode(data, unit(i), unit(i + 1) - unit(i))
                .unwrap()
            {
                pcm.extend(block.samples);
            }
        }
        pcm.extend(decoder.drain().unwrap().into_iter().flat_map(|b| b.samples));
        assert_eq!(pcm.len(), units.len() * 1024);
        let steady = &pcm[2048..7168];
        assert!(
            (frequency(steady, rate) - 1000.0).abs() < 15.0,
            "{}",
            frequency(steady, rate)
        );
        let peak = steady.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.5).abs() < 0.05, "{peak}");
    }

    #[test]
    fn surround_center_reaches_both_stereo_channels() {
        // A 1 kHz tone on the 5.1 centre channel, with all five others silent.
        let (asc, rate, channels, units) =
            adts(include_bytes!("../tests/fixtures/sine-1k-center-48k.aac"));
        assert_eq!((rate, channels), (48_000, 6));
        let _mf = Apartment::enter().unwrap();
        let mut decoder = AacDecoder::new(&asc, rate, channels).unwrap();
        assert_eq!((decoder.rate(), decoder.channels()), (48_000, 2));
        let mut peak = [0.0f32; 2];
        for (i, data) in units.iter().enumerate() {
            let t = |unit: usize| unit as i64 * 1024 * 10_000_000 / i64::from(rate);
            for block in decoder.decode(data, t(i), t(i + 1) - t(i)).unwrap() {
                for [left, right] in block.samples.as_chunks::<2>().0 {
                    peak[0] = peak[0].max(left.abs());
                    peak[1] = peak[1].max(right.abs());
                }
            }
        }
        assert!(
            peak.into_iter().all(|amplitude| amplitude > 0.2),
            "{peak:?}"
        );
    }
}
