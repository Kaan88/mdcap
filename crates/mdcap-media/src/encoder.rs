//! The H.264 hardware Media Foundation transform on the capture adapter (step R8).
//!
//! [`Encoder`] wraps the adapter's asynchronous hardware H.264 MFT: High profile, the level
//! picked from the macroblock rate ([`level_for`]: 6.0 at 3440x1440 and 143 fps), low latency,
//! quality-based rate control (quality 70 with a 32 Mbit/s ceiling by default) and NV12 GPU
//! textures in. The transform hands out input credits (`METransformNeedInput`); [`Encoder::submit`]
//! spends one and says so when none is left, so the caller decides what to drop. A key frame is
//! forced on request for the picture it is asked with.
//!
//! Every output is checked for reordering: its decode time (when the encoder gives one) must
//! equal its presentation time, and presentation times must come out in submission order. The
//! muxer refuses reordered input, so a violation is an error here ([`EncoderError::Reordered`]),
//! not a silent fix. Outputs are Annex B byte streams, which `mdcap_mux::fragment::VideoSample`
//! takes; every key frame carries its SPS and PPS (in band, or prepended from the output type's
//! sequence header when the encoder left them out).
//!
//! Visible size: H.264 4:2:0 crops in units of two pixels, so the one padded pixel of an odd
//! region cannot be signalled in the SPS. The coded (even) size is what the stream says; the
//! encoder adds its own SPS cropping for macroblock padding, and [`EncoderOptions`] keeps the
//! visible size for a container-level answer later.
//!
//! The input texture is read by the encoder after `submit` returns. It must not be rewritten
//! until its output has come back (use a ring of textures at least as deep as the encoder's
//! credits plus what is in flight).

use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, IDXGIDevice,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CO_MTA_USAGE_COOKIE, CoDecrementMTAUsage, CoIncrementMTAUsage, CoTaskMemFree,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

/// The default quality (0 to 100) of the quality-based rate control.
pub const DEFAULT_QUALITY: u32 = 70;
/// The default bit-rate ceiling, in bits per second.
pub const DEFAULT_MAX_BITRATE: u32 = 32_000_000;

/// How an encoder is set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncoderOptions {
    /// Coded width of the NV12 input in pixels (even).
    pub width: u32,
    /// Coded height of the NV12 input in pixels (even).
    pub height: u32,
    /// The visible width (at most one pixel less than `width`). Not signalled in the SPS: see
    /// the module notes.
    pub visible_width: u32,
    /// The visible height (see `visible_width`).
    pub visible_height: u32,
    /// The highest picture rate, in pictures per second. It sets the level and the nominal rate
    /// of the media types; actual timestamps are the caller's (variable rate is fine).
    pub fps: u32,
    /// Quality of the quality-based rate control, 0 to 100.
    pub quality: u32,
    /// The bit-rate ceiling in bits per second.
    pub max_bitrate: u32,
    /// The longest run of pictures without a key frame the encoder chooses itself. Forced keys
    /// come on top of it.
    pub gop_frames: u32,
}

impl EncoderOptions {
    /// The defaults for a coded size and rate: quality 70, 32 Mbit/s ceiling, a natural key
    /// frame at least every ten seconds of pictures; visible size equal to the coded size.
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        Self {
            width,
            height,
            visible_width: width,
            visible_height: height,
            fps,
            quality: DEFAULT_QUALITY,
            max_bitrate: DEFAULT_MAX_BITRATE,
            gop_frames: fps.saturating_mul(10).max(1),
        }
    }
}

/// An encoder failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncoderError {
    /// The capture adapter has no hardware H.264 encoder. Shown to the user as is.
    NoEncoder,
    /// The size, rate or settings are beyond H.264 or were refused by the encoder.
    Unsupported(String),
    /// An output came out of order or with a decode time unlike its presentation time.
    Reordered {
        /// The output's presentation time (100 ns).
        time: i64,
        /// Its decode time, when the encoder gave one.
        decode_time: Option<i64>,
        /// The presentation time that was due next, if any.
        expected: Option<i64>,
    },
    /// Pictures submitted but never returned at the end of the stream.
    Lost(u64),
    /// The graphics device was removed or reset.
    DeviceLost,
    /// Anything else, with the failing stage in the text.
    Other(String),
}

impl fmt::Display for EncoderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoEncoder => {
                f.write_str("No hardware H.264 video encoder was found on this graphics adapter")
            }
            Self::Unsupported(t) => {
                write!(f, "The video encoder does not support this recording: {t}")
            }
            Self::Reordered {
                time,
                decode_time,
                expected,
            } => write!(
                f,
                "The video encoder reordered pictures (time {time}, decode time {decode_time:?}, expected {expected:?})"
            ),
            Self::Lost(n) => write!(f, "The video encoder lost {n} pictures"),
            Self::DeviceLost => f.write_str("The graphics device was lost"),
            Self::Other(t) => f.write_str(t),
        }
    }
}

impl std::error::Error for EncoderError {}

fn stage(what: &str) -> impl FnOnce(windows::core::Error) -> EncoderError + '_ {
    move |e| {
        if e.code() == DXGI_ERROR_DEVICE_REMOVED || e.code() == DXGI_ERROR_DEVICE_RESET {
            EncoderError::DeviceLost
        } else {
            EncoderError::Other(format!("{what}: {e}"))
        }
    }
}

/// One encoded picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedFrame {
    /// Annex B. A key frame starts with its SPS and PPS.
    pub data: Vec<u8>,
    /// Presentation time in 100 ns, as submitted. The decode time is the same.
    pub time: i64,
    /// Whether this is a key (IDR) frame.
    pub key: bool,
    /// Whether a key was asked for with this picture.
    pub key_requested: bool,
}

/// What [`Encoder::submit`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Submit {
    /// The picture went in.
    Accepted,
    /// The encoder has no input credit; the picture was not taken.
    NoCredit,
}

/// H.264 levels: `level_idc`, max macroblocks per second, max frame size in macroblocks, max
/// High-profile bit rate in bits per second (1.25 times the table's Baseline/Main value).
const LEVELS: [(u32, u64, u64, u64); 12] = [
    (30, 40_500, 1_620, 12_500_000),
    (31, 108_000, 3_600, 17_500_000),
    (32, 216_000, 5_120, 25_000_000),
    (40, 245_760, 8_192, 25_000_000),
    (41, 245_760, 8_192, 62_500_000),
    (42, 522_240, 8_704, 62_500_000),
    (50, 589_824, 22_080, 168_750_000),
    (51, 983_040, 36_864, 300_000_000),
    (52, 2_073_600, 36_864, 300_000_000),
    (60, 4_177_920, 139_264, 300_000_000),
    (61, 8_355_840, 139_264, 600_000_000),
    (62, 16_711_680, 139_264, 1_000_000_000),
];

/// The lowest H.264 level (as `level_idc`, e.g. 60 for 6.0) whose macroblock rate, frame size
/// and High-profile bit rate cover the recording, or `None` if none does. Levels below 3.0 are
/// never chosen.
pub fn level_for(width: u32, height: u32, fps: u32, max_bitrate: u32) -> Option<u32> {
    let mbs = u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16));
    let rate = mbs * u64::from(fps);
    LEVELS
        .iter()
        .find(|&&(_, max_rate, max_fs, max_br)| {
            rate <= max_rate && mbs <= max_fs && u64::from(max_bitrate) <= max_br
        })
        .map(|l| l.0)
}

struct InFlight {
    time: i64,
    key_requested: bool,
}

/// The adapter's hardware H.264 encoder. Use it from one thread.
pub struct Encoder {
    // Field order is drop order.
    mft: IMFTransform,
    activate: IMFActivate,
    events: IMFMediaEventGenerator,
    api: ICodecAPI,
    _manager: IMFDXGIDeviceManager,
    credits: u32,
    in_flight: VecDeque<InFlight>,
    last_time: Option<i64>,
    sequence_header: Vec<u8>,
    level: u32,
    frame_duration: i64,
    drained: bool,
    streaming: bool,
    submitted: u64,
    returned: u64,
    _mf: MfLife,
}

/// Media Foundation and the process's multithreaded apartment, held for the encoder's life.
struct MfLife(CO_MTA_USAGE_COOKIE);

impl MfLife {
    fn start() -> Result<Self, EncoderError> {
        // SAFETY: Plain process-wide start calls, balanced in Drop.
        unsafe {
            let cookie = CoIncrementMTAUsage().map_err(stage("COM apartment"))?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                let _ = CoDecrementMTAUsage(cookie);
                return Err(stage("Media Foundation start")(e));
            }
            Ok(Self(cookie))
        }
    }
}

impl Drop for MfLife {
    fn drop(&mut self) {
        // SAFETY: Balances `start`.
        unsafe {
            let _ = MFShutdown();
            let _ = CoDecrementMTAUsage(self.0);
        }
    }
}

/// The adapter of a D3D11 device.
fn adapter_luid(device: &ID3D11Device) -> Result<LUID, EncoderError> {
    // SAFETY: Read-only queries on a live device.
    unsafe {
        let dxgi: IDXGIDevice = device.cast().map_err(stage("DXGI device"))?;
        let adapter = dxgi.GetAdapter().map_err(stage("DXGI adapter"))?;
        Ok(adapter
            .GetDesc()
            .map_err(stage("Adapter description"))?
            .AdapterLuid)
    }
}

/// The hardware H.264 encoders of one adapter, best first. Media Foundation must be started.
fn hardware_h264(luid: LUID) -> Result<Vec<IMFActivate>, EncoderError> {
    // SAFETY: The array is owned here, its items taken and the array freed once.
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1).map_err(stage("Enumeration attributes"))?;
        let attrs = attrs.ok_or_else(|| EncoderError::Other("No enumeration attributes".into()))?;
        let bytes =
            std::slice::from_raw_parts((&luid as *const LUID).cast::<u8>(), size_of::<LUID>());
        attrs
            .SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes)
            .map_err(stage("Adapter filter"))?;
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let (mut array, mut count) = (std::ptr::null_mut(), 0u32);
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&output),
            &attrs,
            &mut array,
            &mut count,
        )
        .map_err(stage("Encoder enumeration"))?;
        let mut found = Vec::new();
        if !array.is_null() {
            for i in 0..count as usize {
                if let Some(a) = (*array.add(i)).take() {
                    found.push(a);
                }
            }
            CoTaskMemFree(Some(array.cast()));
        }
        Ok(found)
    }
}

fn video_type(o: &EncoderOptions, subtype: GUID) -> windows::core::Result<IMFMediaType> {
    // SAFETY: A new media type owned here.
    unsafe {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        ty.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(o.width) << 32) | u64::from(o.height),
        )?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(o.fps) << 32) | 1)?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        ty.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        ty.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(ty)
    }
}

fn set(api: &ICodecAPI, key: &GUID, value: VARIANT, name: &str) -> Result<(), EncoderError> {
    // SAFETY: The VARIANT outlives the call.
    unsafe { api.SetValue(key, &value) }
        .map_err(|e| EncoderError::Unsupported(format!("{name}: {e}")))
}

/// An output must be the next picture submitted, with its decode time (if any) equal to its
/// presentation time.
fn check_order(
    time: i64,
    decode_time: Option<i64>,
    expected: Option<i64>,
) -> Result<(), EncoderError> {
    if decode_time.is_some_and(|d| d != time) || expected != Some(time) {
        return Err(EncoderError::Reordered {
            time,
            decode_time,
            expected,
        });
    }
    Ok(())
}

/// Whether an Annex B stream holds an SPS (NAL type 7).
fn has_sps(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            if data[i + 3] & 0x1f == 7 {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

impl Encoder {
    /// Opens the hardware H.264 encoder of `device`'s adapter. The device must have been created
    /// with video support and multithread protection (as the capture source's is).
    pub fn new(device: &ID3D11Device, options: &EncoderOptions) -> Result<Self, EncoderError> {
        let o = options;
        if o.width == 0
            || o.height == 0
            || !o.width.is_multiple_of(2)
            || !o.height.is_multiple_of(2)
            || o.fps == 0
        {
            return Err(EncoderError::Unsupported(format!(
                "coded size {}x{} at {} fps (sizes must be even and nonzero)",
                o.width, o.height, o.fps
            )));
        }
        let level = level_for(o.width, o.height, o.fps, o.max_bitrate).ok_or_else(|| {
            EncoderError::Unsupported(format!(
                "{}x{} at {} fps is beyond every H.264 level",
                o.width, o.height, o.fps
            ))
        })?;
        let mf = MfLife::start()?;
        let activate = hardware_h264(adapter_luid(device)?)?
            .into_iter()
            .next()
            .ok_or(EncoderError::NoEncoder)?;
        // SAFETY: The transform and its interfaces are used by this encoder only.
        unsafe {
            let mft: IMFTransform = activate
                .ActivateObject()
                .map_err(stage("Activate encoder"))?;
            let shut = |e: EncoderError| {
                let _ = activate.ShutdownObject();
                e
            };
            let attrs = mft
                .GetAttributes()
                .map_err(stage("Encoder attributes"))
                .map_err(shut)?;
            attrs
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .map_err(stage("Async unlock"))
                .map_err(shut)?;
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)
                .map_err(stage("Device manager"))
                .map_err(shut)?;
            let manager = manager
                .ok_or_else(|| EncoderError::Other("No device manager".into()))
                .map_err(shut)?;
            manager
                .ResetDevice(device, token)
                .map_err(stage("Device manager reset"))
                .map_err(shut)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .map_err(stage("Attach device manager"))
                .map_err(shut)?;
            let api: ICodecAPI = mft.cast().map_err(stage("Codec API")).map_err(shut)?;
            let configure = || -> Result<(), EncoderError> {
                set(
                    &api,
                    &CODECAPI_AVEncCommonRateControlMode,
                    (eAVEncCommonRateControlMode_Quality.0 as u32).into(),
                    "quality rate control",
                )?;
                set(
                    &api,
                    &CODECAPI_AVEncCommonQuality,
                    o.quality.into(),
                    "quality",
                )?;
                set(
                    &api,
                    &CODECAPI_AVEncCommonMaxBitRate,
                    o.max_bitrate.into(),
                    "bit-rate ceiling",
                )?;
                // Low latency before the output type: set later it reads back disabled (S4).
                set(&api, &CODECAPI_AVLowLatencyMode, true.into(), "low latency")?;
                // NVIDIA refuses this (S4); no reordering is checked on every output instead.
                let _ = set(
                    &api,
                    &CODECAPI_AVEncMPVDefaultBPictureCount,
                    0u32.into(),
                    "B pictures",
                );
                set(
                    &api,
                    &CODECAPI_AVEncMPVGOPSize,
                    o.gop_frames.into(),
                    "GOP size",
                )?;
                let out = video_type(o, MFVideoFormat_H264).map_err(stage("Output type"))?;
                out.SetUINT32(&MF_MT_AVG_BITRATE, o.max_bitrate / 2)
                    .map_err(stage("Output type"))?;
                out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)
                    .map_err(stage("Output type"))?;
                out.SetUINT32(&MF_MT_MPEG2_LEVEL, level)
                    .map_err(stage("Output type"))?;
                mft.SetOutputType(0, &out, 0).map_err(|e| {
                    EncoderError::Unsupported(format!(
                        "H.264 High level {}.{} at {}x{} and {} fps: {e}",
                        level / 10,
                        level % 10,
                        o.width,
                        o.height,
                        o.fps
                    ))
                })?;
                let input = video_type(o, MFVideoFormat_NV12).map_err(stage("Input type"))?;
                mft.SetInputType(0, &input, 0)
                    .map_err(|e| EncoderError::Unsupported(format!("NV12 input: {e}")))?;
                Ok(())
            };
            configure().map_err(shut)?;
            let events: IMFMediaEventGenerator =
                mft.cast().map_err(stage("Encoder events")).map_err(shut)?;
            let mut encoder = Self {
                mft,
                activate: activate.clone(),
                events,
                api,
                _manager: manager,
                credits: 0,
                in_flight: VecDeque::new(),
                last_time: None,
                sequence_header: Vec::new(),
                level,
                frame_duration: 10_000_000 / i64::from(o.fps),
                drained: false,
                streaming: false,
                submitted: 0,
                returned: 0,
                _mf: mf,
            };
            encoder.read_sequence_header();
            encoder
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(stage("Begin streaming"))?;
            encoder
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(stage("Start of stream"))?;
            encoder.streaming = true;
            Ok(encoder)
        }
    }

    /// The H.264 level in use, as `level_idc` (60 is 6.0).
    pub fn level(&self) -> u32 {
        self.level
    }

    /// The SPS and PPS in Annex B from the negotiated output type (empty if the encoder gave
    /// none there; every key frame carries them anyway).
    pub fn sequence_header(&self) -> &[u8] {
        &self.sequence_header
    }

    /// Pictures submitted and not yet returned.
    pub fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    /// Input credits held: how many pictures [`Self::submit`] takes right now.
    pub fn credits(&self) -> u32 {
        self.credits
    }

    fn read_sequence_header(&mut self) {
        // SAFETY: Reads a blob into a buffer of its size.
        unsafe {
            let Ok(ty) = self.mft.GetOutputCurrentType(0) else {
                return;
            };
            let Ok(len) = ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
                return;
            };
            let mut buf = vec![0; len as usize];
            if ty
                .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None)
                .is_ok()
            {
                self.sequence_header = buf;
            }
        }
    }

    /// Submits one NV12 texture (of the coded size, on the encoder's device) with its time in
    /// 100 ns. Times must increase. With `force_key` this picture is encoded as a key frame.
    /// Events are taken first, so outputs that are ready come back in the vector either way.
    pub fn submit(
        &mut self,
        texture: &ID3D11Texture2D,
        time: i64,
        force_key: bool,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<Submit, EncoderError> {
        self.poll(out)?;
        if self.credits == 0 {
            return Ok(Submit::NoCredit);
        }
        if self.in_flight.back().is_some_and(|f| time <= f.time)
            || self.last_time.is_some_and(|t| time <= t)
        {
            return Err(EncoderError::Other(format!(
                "Picture time {time} does not increase"
            )));
        }
        // SAFETY: The sample holds its own reference to the texture.
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)
                .map_err(stage("Surface buffer"))?;
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                let len = b2.GetContiguousLength().map_err(stage("Surface length"))?;
                buffer
                    .SetCurrentLength(len)
                    .map_err(stage("Surface length"))?;
            }
            let sample = MFCreateSample().map_err(stage("Sample"))?;
            sample.AddBuffer(&buffer).map_err(stage("Sample buffer"))?;
            sample.SetSampleTime(time).map_err(stage("Sample time"))?;
            sample
                .SetSampleDuration(self.frame_duration)
                .map_err(stage("Sample duration"))?;
            if force_key {
                set(
                    &self.api,
                    &CODECAPI_AVEncVideoForceKeyFrame,
                    1u32.into(),
                    "forced key",
                )
                .map_err(|e| EncoderError::Other(e.to_string()))?;
            }
            self.mft
                .ProcessInput(0, &sample, 0)
                .map_err(stage("Encoder input"))?;
        }
        self.credits -= 1;
        self.submitted += 1;
        self.in_flight.push_back(InFlight {
            time,
            key_requested: force_key,
        });
        Ok(Submit::Accepted)
    }

    /// Takes the encoder's pending events without waiting: input credits and outputs.
    pub fn poll(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        loop {
            // SAFETY: Event queries on the encoder's own generator.
            let event = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(stage("Encoder event")(e)),
            };
            // SAFETY: As above.
            let (status, kind) = unsafe {
                (
                    event.GetStatus().map_err(stage("Event status"))?,
                    event.GetType().map_err(stage("Event type"))?,
                )
            };
            status.ok().map_err(stage("Encoder event status"))?;
            #[allow(non_upper_case_globals)] // SDK event identifiers
            match MF_EVENT_TYPE(kind as i32) {
                METransformNeedInput => self.credits += 1,
                METransformHaveOutput => self.output(out)?,
                METransformDrainComplete => self.drained = true,
                MEError => {
                    return Err(EncoderError::Other(
                        "The video encoder reported an error".into(),
                    ));
                }
                _ => {}
            }
        }
    }

    /// Polls until an input credit is held or `timeout` passes; true if one is held.
    pub fn wait_for_credit(
        &mut self,
        timeout: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<bool, EncoderError> {
        let until = Instant::now() + timeout;
        loop {
            self.poll(out)?;
            if self.credits > 0 {
                return Ok(true);
            }
            if Instant::now() >= until {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_micros(250));
        }
    }

    fn output(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        // SAFETY: The output buffer's sample and events are taken out of their ManuallyDrop
        // exactly once after the call.
        unsafe {
            let info = self
                .mft
                .GetOutputStreamInfo(0)
                .map_err(stage("Output info"))?;
            let mut b = MFT_OUTPUT_DATA_BUFFER::default();
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            if info.dwFlags & provides == 0 {
                let s = MFCreateSample().map_err(stage("Output sample"))?;
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize).map_err(stage("Output buffer"))?)
                    .map_err(stage("Output buffer"))?;
                b.pSample = std::mem::ManuallyDrop::new(Some(s));
            }
            let mut status = 0;
            let result = self
                .mft
                .ProcessOutput(0, std::slice::from_mut(&mut b), &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut b.pSample);
            std::mem::ManuallyDrop::drop(&mut b.pEvents);
            if let Err(e) = &result
                && e.code() == MF_E_TRANSFORM_STREAM_CHANGE
            {
                let ty = self
                    .mft
                    .GetOutputAvailableType(0, 0)
                    .map_err(stage("Stream change"))?;
                self.mft
                    .SetOutputType(0, &ty, 0)
                    .map_err(stage("Stream change"))?;
                self.read_sequence_header();
                return Ok(());
            }
            result.map_err(stage("Encoder output"))?;
            let Some(s) = sample else { return Ok(()) };
            let time = s.GetSampleTime().map_err(stage("Output time"))?;
            let decode_time = s
                .GetUINT64(&MFSampleExtension_DecodeTimestamp)
                .ok()
                .map(|d| d as i64);
            let expected = self.in_flight.front().map(|f| f.time);
            check_order(time, decode_time, expected)?;
            let flight = self.in_flight.pop_front().expect("checked above");
            self.last_time = Some(time);
            let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let buffer = s
                .ConvertToContiguousBuffer()
                .map_err(stage("Output bytes"))?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0;
            buffer
                .Lock(&mut ptr, None, Some(&mut len))
                .map_err(stage("Output lock"))?;
            let bytes = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            let _ = buffer.Unlock();
            let data = if key && !has_sps(&bytes) && !self.sequence_header.is_empty() {
                let mut d = self.sequence_header.clone();
                d.extend_from_slice(&bytes);
                d
            } else {
                bytes
            };
            self.returned += 1;
            out.push(EncodedFrame {
                data,
                time,
                key,
                key_requested: flight.key_requested,
            });
            Ok(())
        }
    }

    /// Ends the stream: every submitted picture comes back in `out`, then the encoder stops.
    /// Fails if pictures are missing after the drain or it takes longer than `timeout`.
    pub fn finish(
        &mut self,
        timeout: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<(), EncoderError> {
        if !self.streaming {
            return Ok(());
        }
        // SAFETY: Stream messages on the encoder's own transform.
        unsafe {
            self.mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
                .map_err(stage("End of stream"))?;
            self.mft
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .map_err(stage("Drain"))?;
        }
        let until = Instant::now() + timeout;
        while !self.drained {
            self.poll(out)?;
            if self.drained {
                break;
            }
            if Instant::now() >= until {
                return Err(EncoderError::Other(
                    "The video encoder did not finish in time".into(),
                ));
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        self.streaming = false;
        // SAFETY: As above.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
        if self.submitted != self.returned {
            return Err(EncoderError::Lost(self.submitted - self.returned));
        }
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: Releases the transform's resources; the interfaces drop after.
        unsafe {
            let _ = self.activate.ShutdownObject();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_follows_the_macroblock_rate() {
        // S4: 3440x1440 needs 6.0 at 143 fps; 5.2 holds 107 fps but not 108.
        assert_eq!(level_for(3440, 1440, 143, DEFAULT_MAX_BITRATE), Some(60));
        assert_eq!(level_for(3440, 1440, 107, DEFAULT_MAX_BITRATE), Some(52));
        assert_eq!(level_for(3440, 1440, 108, DEFAULT_MAX_BITRATE), Some(60));
        // 720p60 fits 3.2 by rate, but the 32 Mbit/s ceiling needs 4.1.
        assert_eq!(level_for(1280, 720, 60, DEFAULT_MAX_BITRATE), Some(41));
        assert_eq!(level_for(1280, 720, 60, 10_000_000), Some(32));
        assert_eq!(level_for(1920, 1080, 60, DEFAULT_MAX_BITRATE), Some(42));
        assert_eq!(level_for(3440, 1440, 864, DEFAULT_MAX_BITRATE), None);
        assert_eq!(level_for(9000, 9000, 1, DEFAULT_MAX_BITRATE), None);
    }

    #[test]
    fn sps_is_found_behind_either_start_code() {
        assert!(has_sps(&[0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68]));
        assert!(!has_sps(&[0, 0, 1, 0x65, 0x67, 0x67]));
        assert!(!has_sps(&[]));
    }
}

/// Checks on the real hardware encoder: a synthetic clip through the muxer and FFmpeg.
#[cfg(test)]
mod hardware_tests {
    use super::*;
    use mdcap_mux::entry::{Colour, ColourBoxes};
    use mdcap_mux::fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
    };
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

    const FFMPEG: &str = r"C:\Program Files\Shutter Encoder\app\Library\ffmpeg.exe";
    const FFPROBE: &str = r"C:\Program Files\Shutter Encoder\app\Library\ffprobe.exe";

    #[test]
    fn reordered_or_unequal_outputs_are_refused() {
        assert_eq!(check_order(10, Some(10), Some(10)), Ok(()));
        assert_eq!(check_order(10, None, Some(10)), Ok(()));
        assert!(matches!(
            check_order(10, Some(0), Some(10)),
            Err(EncoderError::Reordered { .. })
        ));
        assert!(matches!(
            check_order(20, None, Some(10)),
            Err(EncoderError::Reordered { .. })
        ));
        assert!(matches!(
            check_order(20, None, None),
            Err(EncoderError::Reordered { .. })
        ));
    }

    fn device(kind: D3D_DRIVER_TYPE) -> ID3D11Device {
        let mut dev = None;
        // SAFETY: Creates a device owned by the test.
        unsafe {
            D3D11CreateDevice(
                None,
                kind,
                HMODULE::default(),
                if kind == D3D_DRIVER_TYPE_WARP {
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT
                } else {
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT
                },
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                None,
            )
            .expect("D3D11 device");
            let dev = dev.unwrap();
            let _ = dev
                .cast::<ID3D11Multithread>()
                .unwrap()
                .SetMultithreadProtected(true);
            dev
        }
    }

    /// A synthetic NV12 picture: a ramp, a white bar moving with `n`, chroma tinted by `n`.
    fn picture(dev: &ID3D11Device, w: u32, h: u32, n: u32) -> ID3D11Texture2D {
        let (wu, hu) = (w as usize, h as usize);
        let mut px = vec![0u8; wu * hu * 3 / 2];
        for y in 0..hu {
            for x in 0..wu {
                let bar = (x as u32 / 8) % 160 == n % 160;
                px[y * wu + x] = if bar { 235 } else { 16 + ((x + y) % 200) as u8 };
            }
        }
        for v in px[wu * hu..].chunks_mut(2) {
            v[0] = (64 + n * 3 % 128) as u8;
            v[1] = (192 - n * 5 % 128) as u8;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: px.as_ptr().cast(),
            SysMemPitch: w,
            SysMemSlicePitch: 0,
        };
        let mut t = None;
        // SAFETY: `px` outlives the call and holds both planes at pitch `w`.
        unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut t)) }.expect("NV12 texture");
        t.unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("mdcap-r8");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// Decodes every picture with FFmpeg (any error fatal) and returns the decoded count.
    fn decoded_frames(path: &Path) -> usize {
        let out = Command::new(FFMPEG)
            .args(["-v", "error", "-xerror", "-err_detect", "explode", "-i"])
            .arg(path)
            .args(["-f", "framemd5", "-"])
            .output()
            .expect("run ffmpeg");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && err.trim().is_empty(),
            "ffmpeg: {err}"
        );
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .count()
    }

    /// The video packets as (pts, dts in 90 kHz, key).
    fn packets(path: &Path) -> Vec<(i64, i64, bool)> {
        let out = Command::new(FFPROBE)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v",
                "-show_entries",
                "packet=pts,dts,flags",
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .output()
            .expect("run ffprobe");
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let f: Vec<&str> = l.trim().split(',').collect();
                (
                    f[0].parse().unwrap(),
                    f[1].parse().unwrap(),
                    f[2].starts_with('K'),
                )
            })
            .collect()
    }

    fn stream_info(path: &Path) -> String {
        let out = Command::new(FFPROBE)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v",
                "-show_entries",
                "stream=profile,width,height,pix_fmt,level,has_b_frames",
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .output()
            .expect("run ffprobe");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn a_missing_encoder_or_impossible_settings_are_visible_errors() {
        let warp = device(D3D_DRIVER_TYPE_WARP);
        let e = Encoder::new(&warp, &EncoderOptions::new(1280, 720, 60))
            .err()
            .expect("WARP has no hardware encoder");
        assert_eq!(e, EncoderError::NoEncoder);
        assert!(e.to_string().contains("No hardware H.264"));
        let hw = device(D3D_DRIVER_TYPE_HARDWARE);
        let e = Encoder::new(&hw, &EncoderOptions::new(3440, 1440, 864))
            .err()
            .unwrap();
        assert!(matches!(e, EncoderError::Unsupported(_)), "{e}");
        let e = Encoder::new(&hw, &EncoderOptions::new(903, 336, 60))
            .err()
            .unwrap();
        assert!(matches!(e, EncoderError::Unsupported(_)), "{e}");
    }

    #[test]
    fn synthetic_720p60_encodes_muxes_and_decodes() {
        let (w, h, count) = (1280u32, 720u32, 120usize);
        let forced = [30usize, 75];
        let dev = device(D3D_DRIVER_TYPE_HARDWARE);
        let mut enc = Encoder::new(&dev, &EncoderOptions::new(w, h, 60)).expect("encoder");
        assert_eq!(enc.level(), 41);
        // Variable rate: a 60 fps grid with every fourth gap doubled.
        let mut times = Vec::new();
        let mut t = 1_000_000i64;
        for i in 0..count {
            times.push(t);
            t += if i % 4 == 3 { 333_334 } else { 166_667 };
        }
        let pictures: Vec<_> = (0..count).map(|n| picture(&dev, w, h, n as u32)).collect();
        let mut out = Vec::new();
        let mut sent_at = Vec::new();
        let mut arrived: Vec<Option<Instant>> = vec![None; count];
        let mark = |out: &[EncodedFrame], arrived: &mut Vec<Option<Instant>>| {
            for f in out {
                let i = times.iter().position(|&x| x == f.time).unwrap();
                arrived[i].get_or_insert_with(Instant::now);
            }
        };
        for n in 0..count {
            assert!(
                enc.wait_for_credit(Duration::from_secs(2), &mut out)
                    .unwrap()
            );
            mark(&out, &mut arrived);
            let r = enc
                .submit(&pictures[n], times[n], forced.contains(&n), &mut out)
                .unwrap();
            assert_eq!(r, Submit::Accepted);
            sent_at.push(Instant::now());
            // Pace near real time; poll so arrival times mean something.
            let until = Instant::now() + Duration::from_millis(8);
            while Instant::now() < until {
                enc.poll(&mut out).unwrap();
                mark(&out, &mut arrived);
                std::thread::sleep(Duration::from_micros(250));
            }
        }
        enc.finish(Duration::from_secs(5), &mut out).unwrap();
        mark(&out, &mut arrived);

        // Counts, order, timestamps, forced keys on the requested pictures.
        assert_eq!(out.len(), count);
        assert_eq!(out.iter().map(|f| f.time).collect::<Vec<_>>(), times);
        assert!(out[0].key);
        for &n in &forced {
            let f = &out[n];
            assert!(f.key && f.key_requested, "forced key {n} did not land");
            assert!(has_sps(&f.data), "key {n} lacks its SPS");
            let latency = arrived[n].unwrap() - sent_at[n];
            println!(
                "forced key at picture {n}: out {:.2} ms after submit",
                latency.as_secs_f64() * 1e3
            );
            assert!(latency < Duration::from_millis(50), "{latency:?}");
        }
        let keys: Vec<usize> = (0..count).filter(|&i| out[i].key).collect();
        println!(
            "keys at {keys:?}; sequence header {} bytes",
            enc.sequence_header().len()
        );

        // Mux into fragments of about a second.
        let format = VideoFormat {
            codec: Codec::H264,
            colour: ColourBoxes {
                colour: Some(Colour::bt709()),
                ..Default::default()
            },
        };
        let mut mux = FragmentWriter::new(format, None, Cutting::After(10_000_000)).unwrap();
        let mut fragmented = Vec::new();
        for f in &out {
            let bytes = mux
                .push_video(VideoSample {
                    data: &f.data,
                    time: f.time,
                    decode_time: Some(f.time),
                    key: f.key,
                    cut_here: false,
                })
                .unwrap();
            fragmented.extend_from_slice(&bytes);
        }
        // A kill here leaves the whole fragments written so far.
        let killed = fragmented.clone();
        fragmented.extend_from_slice(&mux.finish(Some(times[count - 1] + 166_667)));
        let rewrite = mdcap_mux::movie::progressive(mux.movie()).unwrap();
        let finished = rewrite.assemble(&fragmented).unwrap();
        let (pk, pf) = (scratch("killed.mp4"), scratch("finished.mp4"));
        std::fs::write(&pk, &killed).unwrap();
        std::fs::write(&pf, &finished).unwrap();

        let info = stream_info(&pf);
        println!("finished stream: {info}");
        assert_eq!(info, "High,1280,720,0,yuv420p,41");
        assert_eq!(decoded_frames(&pf), count);
        let p = packets(&pf);
        assert_eq!(p.len(), count);
        for (i, &(pts, dts, key)) in p.iter().enumerate() {
            let want = mdcap_mux::movie::from_100ns(times[i] - times[0], 90_000) as i64;
            assert!(
                (pts - p[0].0 - want).abs() <= 1,
                "picture {i}: {pts} vs {want}"
            );
            assert_eq!(pts, dts, "picture {i} reordered");
            assert_eq!(key, out[i].key, "picture {i} key flag");
        }

        // The killed clip: whole fragments only, decoding cleanly.
        let kept = decoded_frames(&pk);
        println!("killed clip decodes {kept} of {count} pictures");
        assert!(kept > 0 && kept < count);
        assert!(keys.contains(&kept), "killed clip should end before a key");
        assert_eq!(packets(&pk).len(), kept);
    }
}
