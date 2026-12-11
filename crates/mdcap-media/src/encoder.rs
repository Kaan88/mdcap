//! Hardware H.264, HEVC and AV1 Media Foundation transforms on the capture adapter.
//!
//! [`Encoder`] negotiates an asynchronous MFT with low latency, quality-based rate control and
//! NV12 or P010 input. H.264 uses High profile and the level picked from the macroblock rate
//! ([`level_for`]: 6.0 at 3440x1440 and 143 fps). The transform hands out input credits
//! (`METransformNeedInput`); [`Encoder::submit`]
//! spends one and says so when none is left, so the caller decides what to drop. A key request
//! uses `CODECAPI_AVEncVideoForceKeyFrame` immediately before `ProcessInput`, after earlier
//! pictures have left the queue. The output flags and [`Encoder::missed_keys`] report misses.
//!
//! Every output is checked for reordering: its decode time (when the encoder gives one) must
//! equal its presentation time, and presentation times must come out in submission order. The
//! muxer refuses reordered input, so a violation is an error here ([`EncoderError::Reordered`]),
//! not a silent fix. Outputs are Annex B access units or AV1 low-overhead temporal units.
//! Every key carries configuration in band, using the negotiated sequence header when needed.
//!
//! Visible size: H.264 4:2:0 crops in units of two pixels, so the one padded pixel of an odd
//! region cannot be signalled in the SPS. The coded (even) size is what the stream says; the
//! encoder adds its own SPS cropping for macroblock padding, and [`EncoderOptions`] keeps the
//! visible size for a container-level answer later.
//!
//! The encoder copies each input on the GPU into a bounded pool of tracked samples. The caller
//! can reuse its texture after submission. A pool surface becomes writable again when the MFT
//! releases its sample, independently of when the encoded output arrives.

use mdcap_model::recording::Codec;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, IDXGIAdapter, IDXGIDevice,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CO_MTA_USAGE_COOKIE, CoDecrementMTAUsage, CoIncrementMTAUsage, CoTaskMemFree,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

/// The default quality (0 to 100) of the quality-based rate control.
pub const DEFAULT_QUALITY: u32 = 70;
/// The default requested maximum bit rate, in bits per second.
pub const DEFAULT_MAX_BITRATE: u32 = 32_000_000;

// Bound GPU memory even when a transform advertises many credits or retains its input samples.
const INPUT_SAMPLES: u32 = 8;
// Give queued pictures time to clear without stalling the recording worker indefinitely.
const FORCE_KEY_WAIT: Duration = Duration::from_millis(50);

/// How an encoder is set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncoderOptions {
    pub codec: Codec,
    pub hdr10: bool,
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
    /// Requested maximum bit rate in bits per second. The MFT reports the configured value;
    /// enforcement in quality mode depends on its rate-control implementation.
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
            codec: Codec::H264,
            hdr10: false,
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
    NoEncoder(Codec),
    Bitstream(mdcap_mux::Error),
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
    /// The graphics device became unavailable.
    DeviceLost,
    /// Neither the key frame nor the negotiated header supplied the required parameter sets.
    MissingParameterSets(i64),
    /// Anything else, with the failing stage in the text.
    Other(String),
}

impl fmt::Display for EncoderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoEncoder(codec) => {
                write!(
                    f,
                    "No hardware {} video encoder was found on this graphics adapter",
                    codec.name()
                )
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
            Self::MissingParameterSets(time) => {
                write!(
                    f,
                    "The video encoder did not supply the codec headers for the key at {time} (100 ns)"
                )
            }
            Self::Bitstream(error) => error.fmt(f),
            Self::Other(t) => f.write_str(t),
        }
    }
}

impl std::error::Error for EncoderError {}

fn stage(what: &str) -> impl FnOnce(windows::core::Error) -> EncoderError + '_ {
    move |e| contextual_error(what, e, EncoderError::Other)
}

fn unsupported(what: &str) -> impl FnOnce(windows::core::Error) -> EncoderError + '_ {
    move |e| contextual_error(what, e, EncoderError::Unsupported)
}

fn contextual_error(
    what: &str,
    error: windows::core::Error,
    describe: impl FnOnce(String) -> EncoderError,
) -> EncoderError {
    if matches!(
        error.code(),
        DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET
    ) {
        EncoderError::DeviceLost
    } else {
        describe(format!("{what}: {error}"))
    }
}

fn optional_attribute<T>(
    name: &str,
    read: windows::core::Result<T>,
) -> Result<Option<T>, EncoderError> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.code() == MF_E_ATTRIBUTENOTFOUND => Ok(None),
        Err(e) => Err(stage(name)(e)),
    }
}

fn device_removed(device: &ID3D11Device) -> bool {
    // SAFETY: A read-only query on a device we hold.
    unsafe { device.GetDeviceRemovedReason() }.is_err()
}

fn classify_failure(error: EncoderError, removed: bool) -> EncoderError {
    if removed {
        EncoderError::DeviceLost
    } else {
        error
    }
}

/// One encoded picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedFrame {
    /// Annex B. A key frame carries its SPS and PPS before its picture data.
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
    /// The MFT has not supplied an input credit.
    NoCredit,
    /// The MFT still holds all tracked input surfaces.
    NoSurface,
    /// Earlier pictures have not drained far enough to safely request a key.
    KeyWait,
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

/// The lowest H.264 level (as `level_idc`, e.g. 60 for 6.0) whose macroblock rate, frame size,
/// dimensions and High-profile bit rate cover the recording. Levels start at 3.0.
pub fn level_for(width: u32, height: u32, fps: u32, max_bitrate: u32) -> Option<u32> {
    let w = u64::from(width.div_ceil(16));
    let h = u64::from(height.div_ceil(16));
    let mbs = w * h;
    let rate = mbs.checked_mul(u64::from(fps))?;
    // Annex A.3.1 bounds each dimension in macroblocks by sqrt(8 * MaxFS).
    let longest = w.max(h);
    LEVELS
        .iter()
        .find(|&&(_, max_rate, max_fs, max_br)| {
            rate <= max_rate
                && mbs <= max_fs
                && longest * longest <= 8 * max_fs
                && u64::from(max_bitrate) <= max_br
        })
        .map(|l| l.0)
}

#[derive(Clone, Copy)]
enum OutputFormat {
    H264(Option<u32>),
    Hevc { hdr10: bool },
    Av1 { hdr10: bool, clean: bool },
}

struct InFlight {
    time: i64,
    key_requested: bool,
}

#[derive(Default)]
struct InputQueue {
    credits: u32,
    frames: VecDeque<InFlight>,
    last_time: Option<i64>,
    missed_keys: u64,
}

impl InputQueue {
    fn submit(
        &mut self,
        time: i64,
        duration: i64,
        force_key: bool,
        reserve: impl FnOnce() -> Result<Option<IMFSample>, EncoderError>,
        send: impl FnOnce(&IMFSample) -> Result<(), EncoderError>,
    ) -> Result<Submit, EncoderError> {
        if force_key && !self.frames.is_empty() {
            return Ok(Submit::KeyWait);
        }
        if self.credits == 0 {
            return Ok(Submit::NoCredit);
        }
        let Some(sample) = reserve()? else {
            return Ok(Submit::NoSurface);
        };
        let previous = self.frames.back().map(|f| f.time).or(self.last_time);
        if previous.is_some_and(|t| time <= t) {
            return Err(EncoderError::Other(format!(
                "Picture time {time} does not increase"
            )));
        }
        // SAFETY: The sample is exclusively held here until it is passed to the transform.
        unsafe {
            sample.SetSampleTime(time).map_err(stage("Sample time"))?;
            sample
                .SetSampleDuration(duration)
                .map_err(stage("Sample duration"))?;
        }
        send(&sample)?;
        self.credits -= 1;
        self.frames.push_back(InFlight {
            time,
            key_requested: force_key,
        });
        Ok(Submit::Accepted)
    }

    fn receive(
        &mut self,
        bytes: Vec<u8>,
        time: i64,
        decode_time: Option<i64>,
        header: &[u8],
        format: OutputFormat,
    ) -> Result<EncodedFrame, EncoderError> {
        check_order(time, decode_time, self.frames.front().map(|f| f.time))?;
        let key_requested = self.frames.front().expect("checked above").key_requested;
        let (data, key) = packet(format, bytes, header, time)?;
        self.missed_keys += u64::from(key_requested && !key);
        self.frames.pop_front();
        self.last_time = Some(time);
        Ok(EncodedFrame {
            data,
            time,
            key,
            key_requested,
        })
    }
}

struct InputSamples {
    allocator: IMFVideoSampleAllocatorEx,
    callback: IMFVideoSampleAllocatorCallback,
}

#[derive(PartialEq, Eq)]
enum StreamState {
    Running,
    Draining,
    Drained,
    Finished,
    Failed(EncoderError),
}

impl InputSamples {
    fn new(
        manager: &IMFDXGIDeviceManager,
        input: &IMFMediaType,
        count: u32,
    ) -> windows::core::Result<Self> {
        // SAFETY: The allocator owns the pool. Both interfaces and its manager remain live.
        unsafe {
            let mut allocator = None::<IMFVideoSampleAllocatorEx>;
            MFCreateVideoSampleAllocatorEx(
                &IMFVideoSampleAllocatorEx::IID,
                (&raw mut allocator).cast(),
            )?;
            let allocator = allocator.ok_or_else(|| {
                windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)
            })?;
            allocator.SetDirectXManager(manager)?;
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.ok_or_else(|| {
                windows::core::Error::from_hresult(windows::Win32::Foundation::E_POINTER)
            })?;
            attrs.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32)?;
            attrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_SHADER_RESOURCE.0 as u32)?;
            allocator.InitializeSampleAllocatorEx(count, count, &attrs, input)?;
            let callback = allocator.cast()?;
            Ok(Self {
                allocator,
                callback,
            })
        }
    }

    fn reserve(&self) -> Result<Option<IMFSample>, EncoderError> {
        // SAFETY: The allocator hands out a sample only after all previous owners release it.
        match unsafe { self.allocator.AllocateSample() } {
            Ok(sample) => Ok(Some(sample)),
            Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => Ok(None),
            Err(e) => Err(stage("Reserve input sample")(e)),
        }
    }

    fn free_count(&self) -> Result<i32, EncoderError> {
        // SAFETY: Read-only query on the live allocator.
        unsafe { self.callback.GetFreeSampleCount() }.map_err(stage("Input sample count"))
    }
}

/// The adapter's hardware video encoder. Use it from one thread.
pub struct Encoder {
    // Field order is drop order.
    mft: IMFTransform,
    activate: IMFActivate,
    events: IMFMediaEventGenerator,
    api: ICodecAPI,
    input: InputSamples,
    _manager: IMFDXGIDeviceManager,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    options: EncoderOptions,
    queue: InputQueue,
    sequence_header: Vec<u8>,
    level: u32,
    verify_key_sps: bool,
    nominal_duration: i64,
    state: StreamState,
    _mf: Rc<MfLife>,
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

fn adapter(device: &ID3D11Device) -> Result<IDXGIAdapter, EncoderError> {
    // SAFETY: Read-only queries on a live device.
    unsafe {
        let dxgi: IDXGIDevice = device.cast().map_err(stage("DXGI device"))?;
        dxgi.GetAdapter().map_err(stage("DXGI adapter"))
    }
}

pub(crate) fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
        Codec::Av1 => MFVideoFormat_AV1,
    }
}

type AdapterCodec = (u32, i32, i64, Codec);
static CAPABILITIES: LazyLock<Mutex<HashMap<AdapterCodec, bool>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn adapter_codec(
    adapter: &IDXGIAdapter,
    codec: Codec,
) -> Result<(LUID, Option<AdapterCodec>), EncoderError> {
    // SAFETY: Read-only queries on the capture adapter. WDDM reports its package version
    // through IDXGIDevice. Without a version, enumerate without caching.
    unsafe {
        let luid = adapter
            .GetDesc()
            .map_err(stage("Adapter description"))?
            .AdapterLuid;
        let key = adapter
            .CheckInterfaceSupport(&IDXGIDevice::IID)
            .ok()
            .map(|version| (luid.LowPart, luid.HighPart, version, codec));
        Ok((luid, key))
    }
}

fn cached_capability(key: Option<AdapterCodec>) -> Option<bool> {
    key.and_then(|key| {
        CAPABILITIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied()
    })
}

fn cache_capability(key: Option<AdapterCodec>, found: bool) {
    if let Some(key) = key {
        CAPABILITIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, found);
    }
}

/// Hardware registration on this adapter. Raster, rate, input depth and streaming
/// are negotiated with a fresh transform when opening a recording.
pub fn probe_encoder(device: &ID3D11Device, codec: Codec) -> Result<bool, EncoderError> {
    let (luid, key) = adapter_codec(&adapter(device)?, codec)?;
    if let Some(found) = cached_capability(key) {
        return Ok(found);
    }
    let _mf = MfLife::start()?;
    let found = !hardware_encoders(luid, codec)?.is_empty();
    cache_capability(key, found);
    Ok(found)
}

/// The hardware encoders of one adapter, best first. Media Foundation must be started.
fn hardware_encoders(luid: LUID, codec: Codec) -> Result<Vec<IMFActivate>, EncoderError> {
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
            guidSubtype: subtype(codec),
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

/// How the SDR transfer function is asked of the transform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColourRequest {
    /// The file's own signalling in the media types and the codec controls.
    Signalled,
    /// The media types of the H.264-only recorder: BT.709 transfer and no codec transfer
    /// control. The NV12 samples are the same. The muxer writes the H.264 colour description.
    Legacy,
}

/// H.264 SDR is never lost to a driver that refuses the sRGB hint: it is then negotiated
/// exactly as before the hint existed.
fn colour_requests(o: &EncoderOptions) -> &'static [ColourRequest] {
    if o.codec == Codec::H264 && !o.hdr10 {
        &[ColourRequest::Signalled, ColourRequest::Legacy]
    } else {
        &[ColourRequest::Signalled]
    }
}

/// Tries each request on a fresh transform. Device loss ends the attempts. Otherwise the
/// error of the last request is the one reported.
fn negotiate<T>(
    requests: &[ColourRequest],
    mut attempt: impl FnMut(ColourRequest) -> Result<T, EncoderError>,
) -> Result<T, EncoderError> {
    let mut failure = EncoderError::Other("No colour request".into());
    for &request in requests {
        match attempt(request) {
            Ok(opened) => return Ok(opened),
            Err(EncoderError::DeviceLost) => return Err(EncoderError::DeviceLost),
            Err(error) => {
                eprintln!("encoder: {request:?} colour negotiation failed: {error}");
                failure = error;
            }
        }
    }
    Err(failure)
}

fn transfer_function(o: &EncoderOptions, colour: ColourRequest) -> MFVideoTransferFunction {
    match (o.hdr10, colour) {
        (true, _) => MFVideoTransFunc_2084,
        (false, ColourRequest::Signalled) => MFVideoTransFunc_sRGB,
        (false, ColourRequest::Legacy) => MFVideoTransFunc_709,
    }
}

fn video_type(
    o: &EncoderOptions,
    subtype: GUID,
    colour: ColourRequest,
) -> windows::core::Result<IMFMediaType> {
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
        let (matrix, primaries) = if o.hdr10 {
            (MFVideoTransferMatrix_BT2020_10, MFVideoPrimaries_BT2020)
        } else {
            (MFVideoTransferMatrix_BT709, MFVideoPrimaries_BT709)
        };
        let transfer = transfer_function(o, colour);
        ty.SetUINT32(&MF_MT_YUV_MATRIX, matrix.0 as u32)?;
        ty.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries.0 as u32)?;
        ty.SetUINT32(&MF_MT_TRANSFER_FUNCTION, transfer.0 as u32)?;
        ty.SetUINT32(
            &MF_MT_VIDEO_CHROMA_SITING,
            MFVideoChromaSubsampling_MPEG2.0 as u32,
        )?;
        Ok(ty)
    }
}

fn set(api: &ICodecAPI, key: &GUID, value: VARIANT, name: &str) -> Result<(), EncoderError> {
    // SAFETY: The VARIANT outlives the call.
    unsafe { api.SetValue(key, &value) }.map_err(unsupported(name))
}

fn verify_setting<T>(
    name: &str,
    expected: T,
    read: windows::core::Result<T>,
) -> Result<(), EncoderError>
where
    T: fmt::Debug + PartialEq,
{
    let actual = read.map_err(|e| unsupported(&format!("{name} readback"))(e))?;
    if actual != expected {
        return Err(EncoderError::Unsupported(format!(
            "{name} readback was {actual:?}, expected {expected:?}"
        )));
    }
    Ok(())
}

fn codec_settings(o: &EncoderOptions) -> [(GUID, u32, &str); 4] {
    [
        (
            CODECAPI_AVEncCommonRateControlMode,
            eAVEncCommonRateControlMode_Quality.0 as u32,
            "quality rate control",
        ),
        (CODECAPI_AVEncCommonQuality, o.quality, "quality"),
        (
            CODECAPI_AVEncCommonMaxBitRate,
            o.max_bitrate,
            "maximum bit rate",
        ),
        (CODECAPI_AVEncMPVGOPSize, o.gop_frames, "GOP size"),
    ]
}

fn verify_codec_settings(
    options: &EncoderOptions,
    mut read: impl FnMut(&GUID) -> windows::core::Result<VARIANT>,
) -> Result<(), EncoderError> {
    verify_setting(
        "low latency",
        true,
        read(&CODECAPI_AVLowLatencyMode).and_then(|v| bool::try_from(&v)),
    )?;
    for (key, value, name) in codec_settings(options) {
        verify_setting(name, value, read(&key).and_then(|v| u32::try_from(&v)))?;
    }
    Ok(())
}

fn verify_output_type(
    ty: &IMFMediaType,
    o: &EncoderOptions,
    level: u32,
) -> Result<(), EncoderError> {
    // SAFETY: Read-only queries on a live negotiated media type.
    unsafe {
        verify_setting(
            "output major type",
            MFMediaType_Video,
            ty.GetGUID(&MF_MT_MAJOR_TYPE),
        )?;
        verify_setting(
            "output subtype",
            subtype(o.codec),
            ty.GetGUID(&MF_MT_SUBTYPE),
        )?;
        verify_setting(
            "coded frame size",
            (o.width, o.height),
            ty.GetUINT64(&MF_MT_FRAME_SIZE)
                .map(|packed| ((packed >> 32) as u32, packed as u32)),
        )?;
        if o.codec != Codec::H264 {
            return Ok(());
        }
        let profile = optional_attribute("H.264 profile", ty.GetUINT32(&MF_MT_MPEG2_PROFILE))?;
        let actual_level = optional_attribute("H.264 level", ty.GetUINT32(&MF_MT_MPEG2_LEVEL))?;
        verify_h264_format(profile, actual_level, level)
    }
}

fn verify_h264_format(
    profile: Option<u32>,
    level: Option<u32>,
    minimum: u32,
) -> Result<(), EncoderError> {
    if let Some(profile) = profile {
        verify_setting(
            "H.264 profile",
            eAVEncH264VProfile_High.0 as u32,
            Ok(profile),
        )?;
    }
    if let Some(level) = level
        && level < minimum
    {
        return Err(EncoderError::Unsupported(format!(
            "H.264 level {level} is below the required {minimum}"
        )));
    }
    Ok(())
}

fn validate_options(o: &EncoderOptions) -> Result<u32, EncoderError> {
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
    if !o
        .width
        .checked_sub(o.visible_width)
        .is_some_and(|pad| pad <= 1)
        || !o
            .height
            .checked_sub(o.visible_height)
            .is_some_and(|pad| pad <= 1)
    {
        return Err(EncoderError::Unsupported(format!(
            "visible size {}x{} cannot be padded to coded size {}x{} by at most one pixel per edge",
            o.visible_width, o.visible_height, o.width, o.height
        )));
    }
    if o.codec != Codec::H264 {
        return Ok(0);
    }
    if o.hdr10 {
        return Err(EncoderError::Unsupported("H.264 requires SDR input".into()));
    }
    level_for(o.width, o.height, o.fps, o.max_bitrate).ok_or_else(|| {
        EncoderError::Unsupported(format!(
            "{}x{} at {} fps is beyond every H.264 level",
            o.width, o.height, o.fps
        ))
    })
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

fn has_nal(data: &[u8], kind: u8) -> bool {
    data.windows(4)
        .any(|n| n[..3] == [0, 0, 1] && n[3] & 0x1f == kind)
}

fn annex_b_nals(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let start = |bytes: &[u8]| bytes.windows(3).position(|code| code == [0, 0, 1]);
    let mut rest = start(data).map_or(&[][..], |i| &data[i + 3..]);
    std::iter::from_fn(move || {
        while !rest.is_empty() {
            let next = start(rest);
            let mut nal = &rest[..next.unwrap_or(rest.len())];
            rest = next.map_or(&[][..], |i| &rest[i + 3..]);
            while let Some((&0, trimmed)) = nal.split_last() {
                nal = trimmed;
            }
            if !nal.is_empty() {
                return Some(nal);
            }
        }
        None
    })
}

fn parameter_sets(data: &[u8]) -> (Option<&[u8]>, Option<&[u8]>) {
    let (mut sps, mut pps) = (None, None);
    for nal in annex_b_nals(data) {
        match nal[0] & 0x1f {
            7 if nal.len() >= 5 => {
                sps.get_or_insert(nal);
            }
            8 if nal.len() >= 2 => {
                pps.get_or_insert(nal);
            }
            1..=5 => break,
            _ => {}
        }
    }
    (sps, pps)
}

fn read_parameter_id(data: &[u8], offset: &mut u32) -> Option<u32> {
    // The SPS id and the two PPS ids fit in the first 32 bits of their respective fields.
    let mut bytes = [0; 4];
    let len = data.len().min(bytes.len());
    bytes[..len].copy_from_slice(&data[..len]);
    let bits = u32::from_be_bytes(bytes).checked_shl(*offset)?;
    let width = 2 * bits.leading_zeros() + 1;
    if *offset + width > len as u32 * 8 {
        return None;
    }
    *offset += width;
    Some((bits >> (32 - width)) - 1)
}

fn parameter_sets_match(sps: &[u8], pps: &[u8]) -> bool {
    // The SPS id follows profile, constraints and level. The PPS begins with its own id
    // followed by the referenced SPS id. These bounded ids need no emulation-prevention bytes.
    let sps_id = read_parameter_id(&sps[4..], &mut 0).filter(|&id| id <= 31);
    let mut offset = 0;
    let pps_id = read_parameter_id(&pps[1..], &mut offset);
    pps_id.is_some_and(|id| id <= 255)
        && sps_id.is_some_and(|id| read_parameter_id(&pps[1..], &mut offset) == Some(id))
}

fn complete_key(bytes: Vec<u8>, header: &[u8], time: i64) -> Result<Vec<u8>, EncoderError> {
    let (inline_sps, inline_pps) = parameter_sets(&bytes);
    let (header_sps, header_pps) = parameter_sets(header);
    let (Some(sps), Some(pps)) = (inline_sps.or(header_sps), inline_pps.or(header_pps)) else {
        return Err(EncoderError::MissingParameterSets(time));
    };
    if !parameter_sets_match(sps, pps) {
        return Err(EncoderError::MissingParameterSets(time));
    }
    if inline_sps.is_some() && inline_pps.is_some() {
        return Ok(bytes);
    }
    let mut complete = Vec::with_capacity(8 + sps.len() + pps.len() + bytes.len());
    for nal in [sps, pps]
        .into_iter()
        .chain(annex_b_nals(&bytes).filter(|nal| !matches!(nal[0] & 0x1f, 7 | 8)))
    {
        complete.extend_from_slice(&[0, 0, 0, 1]);
        complete.extend_from_slice(nal);
    }
    Ok(complete)
}

fn packet(
    format: OutputFormat,
    bytes: Vec<u8>,
    header: &[u8],
    time: i64,
) -> Result<(Vec<u8>, bool), EncoderError> {
    match format {
        OutputFormat::H264(level) if has_nal(&bytes, 5) => {
            let data = complete_key(bytes, header, time)?;
            if let Some(level) = level {
                let (sps, _) = parameter_sets(&data);
                let sps = sps.ok_or(EncoderError::MissingParameterSets(time))?;
                if matches!(sps[1], 44 | 66 | 77 | 88 | 100 | 110 | 122 | 244) {
                    verify_h264_format(Some(u32::from(sps[1])), Some(u32::from(sps[3])), level)?;
                }
                // For an extension profile, keep relying on media-type negotiation. The
                // muxer preserves the original SPS when its colour edit cannot be verified.
            }
            Ok((data, true))
        }
        OutputFormat::Hevc { hdr10 }
            if annex_b_nals(&bytes).any(|nal| matches!(hevc_kind(nal), 16..=20)) =>
        {
            hevc_key(bytes, header, hdr10).map(|bytes| (bytes, true))
        }
        OutputFormat::Av1 { hdr10, clean } => {
            let obus = mdcap_mux::av1::checked_obus(&bytes).map_err(EncoderError::Bitstream)?;
            if clean {
                av1_key(&obus, &bytes, header, time, hdr10)
            } else {
                Ok((bytes, false))
            }
        }
        _ => Ok((bytes, false)),
    }
}

fn hevc_kind(nal: &[u8]) -> u8 {
    (nal[0] >> 1) & 0x3f
}

fn hevc_key(bytes: Vec<u8>, header: &[u8], hdr10: bool) -> Result<Vec<u8>, EncoderError> {
    use mdcap_mux::hevc;
    // An IDR or BLA is a closed random-access point. CRA can have leading pictures and
    // cannot serve as a checkpoint for this recorder's decode-order contract.
    let mut sets = hevc::ParameterSets::default();
    sets.merge(header).map_err(EncoderError::Bitstream)?;
    sets.merge(&bytes).map_err(EncoderError::Bitstream)?;
    let info = sets.active_sps(&bytes).map_err(EncoderError::Bitstream)?;
    let (depth, colour) = if hdr10 {
        (10, mdcap_mux::entry::Colour::hdr10())
    } else {
        (8, mdcap_mux::entry::Colour::desktop_sdr())
    };
    sets.check_colour(colour).map_err(EncoderError::Bitstream)?;
    if (hdr10 && info.profile_byte & 0x1f != 2)
        || info.chroma_format != 1
        || info.bit_depth_luma != depth
        || info.bit_depth_chroma != depth
    {
        return Err(EncoderError::Unsupported(format!(
            "HEVC did not emit {depth}-bit 4:2:0 in the requested profile"
        )));
    }
    let mut complete = Vec::with_capacity(bytes.len() + header.len());
    for nal in sets
        .nals()
        .chain(annex_b_nals(&bytes).filter(|nal| !matches!(hevc_kind(nal), 32..=34)))
    {
        complete.extend_from_slice(&[0, 0, 0, 1]);
        complete.extend_from_slice(nal);
    }
    Ok(complete)
}

fn av1_key(
    obus: &[mdcap_mux::av1::Obu<'_>],
    bytes: &[u8],
    header: &[u8],
    time: i64,
    hdr10: bool,
) -> Result<(Vec<u8>, bool), EncoderError> {
    use mdcap_mux::av1;
    let inline = obus
        .iter()
        .take_while(|obu| !matches!(obu.kind, 3 | 6))
        .find(|obu| obu.kind == av1::OBU_SEQUENCE_HEADER);
    let sequence = if let Some(inline) = inline {
        *inline
    } else {
        av1::checked_obus(header)
            .map_err(EncoderError::Bitstream)?
            .into_iter()
            .find(|obu| obu.kind == av1::OBU_SEQUENCE_HEADER)
            .ok_or(EncoderError::MissingParameterSets(time))?
    };
    let info = av1::parse_sequence_header(sequence.payload)
        .map_err(|e| EncoderError::Unsupported(e.to_string()))?;
    // A clean point is a key for the recorder only as a whole, shown key frame. One that
    // is cut short is an error and never a sample.
    if !av1::key_frame(obus, sequence.payload).map_err(EncoderError::Bitstream)? {
        return Ok((bytes.to_vec(), false));
    }
    if info.profile != 0
        || info.high_bitdepth != hdr10
        || info.twelve_bit
        || info.monochrome
        || !info.subsampling_x
        || !info.subsampling_y
    {
        return Err(EncoderError::Unsupported(
            "AV1 did not emit Main profile 4:2:0 at the requested bit depth".into(),
        ));
    }
    if inline.is_some() {
        return Ok((bytes.to_vec(), true));
    }
    let mut complete = av1::temporal_unit(sequence.whole).sample;
    complete.extend_from_slice(bytes);
    Ok((complete, true))
}

fn wait_until(
    timeout: Duration,
    mut ready: impl FnMut() -> Result<bool, EncoderError>,
) -> Result<bool, EncoderError> {
    let start = Instant::now();
    loop {
        if ready()? {
            return Ok(true);
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(remaining.min(Duration::from_micros(250)));
    }
}

fn check_drain(pending: usize) -> Result<(), EncoderError> {
    if pending != 0 {
        return Err(EncoderError::Lost(pending as u64));
    }
    Ok(())
}

impl Encoder {
    /// Opens a hardware encoder of `device`'s adapter. The device must have been created
    /// with video support and multithread protection (as the capture source's is).
    pub fn new(device: &ID3D11Device, options: &EncoderOptions) -> Result<Self, EncoderError> {
        let level = validate_options(options)?;
        Self::open(device, options, level).map_err(|e| classify_failure(e, device_removed(device)))
    }

    fn open(device: &ID3D11Device, o: &EncoderOptions, level: u32) -> Result<Self, EncoderError> {
        let (luid, key) = adapter_codec(&adapter(device)?, o.codec)?;
        if cached_capability(key) == Some(false) {
            return Err(EncoderError::NoEncoder(o.codec));
        }
        let mf = Rc::new(MfLife::start()?);
        let candidates = hardware_encoders(luid, o.codec)?;
        cache_capability(key, !candidates.is_empty());
        let mut failure = EncoderError::NoEncoder(o.codec);
        for activate in candidates {
            let opened = negotiate(colour_requests(o), |colour| {
                Self::activate(device, o, level, activate.clone(), mf.clone(), colour)
                    .map_err(|error| classify_failure(error, device_removed(device)))
            });
            match opened {
                Ok(encoder) => return Ok(encoder),
                Err(error) => failure = error,
            }
            if failure == EncoderError::DeviceLost {
                break;
            }
        }
        Err(failure)
    }

    fn activate(
        device: &ID3D11Device,
        o: &EncoderOptions,
        level: u32,
        activate: IMFActivate,
        mf: Rc<MfLife>,
        colour: ColourRequest,
    ) -> Result<Self, EncoderError> {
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
            let configure = || -> Result<InputSamples, EncoderError> {
                if !o.hdr10 && colour == ColourRequest::Signalled {
                    // Some encoders expose transfer controls in addition to the media type.
                    // The emitted SPS or sequence header is still checked against the file.
                    let srgb = eAVEncVideoColorTransferFunction_22_8bit_sRGB.0 as u32;
                    for key in [
                        CODECAPI_AVEncVideoInputColorTransferFunction,
                        CODECAPI_AVEncVideoOutputColorTransferFunction,
                    ] {
                        if let Err(error) = set(&api, &key, srgb.into(), "sRGB transfer")
                            && classify_failure(error, device_removed(device))
                                == EncoderError::DeviceLost
                        {
                            return Err(EncoderError::DeviceLost);
                        }
                    }
                }
                for (key, value, name) in codec_settings(o) {
                    set(&api, &key, value.into(), name)?;
                }
                // Low latency before the output type: set later it reads back disabled (S4).
                set(&api, &CODECAPI_AVLowLatencyMode, true.into(), "low latency")?;
                // NVIDIA refuses this (S4); no reordering is checked on every output instead.
                if let Err(e) = set(
                    &api,
                    &CODECAPI_AVEncMPVDefaultBPictureCount,
                    0u32.into(),
                    "B pictures",
                ) && classify_failure(e, device_removed(device)) == EncoderError::DeviceLost
                {
                    return Err(EncoderError::DeviceLost);
                }
                let out = video_type(o, subtype(o.codec), colour).map_err(stage("Output type"))?;
                out.SetUINT32(&MF_MT_AVG_BITRATE, o.max_bitrate / 2)
                    .map_err(stage("Output type"))?;
                let profile = match (o.codec, o.hdr10) {
                    (Codec::H264, _) => Some(eAVEncH264VProfile_High.0),
                    (Codec::Hevc, true) => Some(eAVEncH265VProfile_Main_420_10.0),
                    (Codec::Av1, true) => Some(eAVEncAV1VProfile_Main_420_10.0),
                    _ => None,
                };
                if let Some(profile) = profile {
                    out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)
                        .map_err(stage("Output profile"))?;
                }
                if o.codec == Codec::H264 {
                    out.SetUINT32(&MF_MT_MPEG2_LEVEL, level)
                        .map_err(stage("Output level"))?;
                }
                let format = if o.codec == Codec::H264 {
                    format!(
                        "H.264 High level {}.{} at {}x{} and {} fps",
                        level / 10,
                        level % 10,
                        o.width,
                        o.height,
                        o.fps
                    )
                } else {
                    format!(
                        "{} {}-bit at {}x{} and {} fps",
                        o.codec.name(),
                        if o.hdr10 { 10 } else { 8 },
                        o.width,
                        o.height,
                        o.fps
                    )
                };
                mft.SetOutputType(0, &out, 0)
                    .map_err(unsupported(&format))?;
                let (subtype, name) = if o.hdr10 {
                    (MFVideoFormat_P010, "P010")
                } else {
                    (MFVideoFormat_NV12, "NV12")
                };
                let input = video_type(o, subtype, colour).map_err(stage("Input type"))?;
                mft.SetInputType(0, &input, 0).map_err(unsupported(name))?;
                InputSamples::new(&manager, &input, INPUT_SAMPLES)
                    .map_err(stage("Input sample pool"))
            };
            let input = configure().map_err(shut)?;
            let context = device
                .GetImmediateContext()
                .map_err(stage("Input copy context"))
                .map_err(shut)?;
            let events: IMFMediaEventGenerator =
                mft.cast().map_err(stage("Encoder events")).map_err(shut)?;
            let mut encoder = Self {
                mft,
                activate: activate.clone(),
                events,
                api,
                input,
                _manager: manager,
                device: device.clone(),
                context,
                options: *o,
                queue: InputQueue::default(),
                sequence_header: Vec::new(),
                level,
                verify_key_sps: true,
                nominal_duration: 10_000_000 / i64::from(o.fps),
                state: StreamState::Running,
                _mf: mf,
            };
            encoder.refresh_output_contract()?;
            encoder
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(stage("Begin streaming"))?;
            encoder
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(stage("Start of stream"))?;
            Ok(encoder)
        }
    }

    /// The minimum H.264 level requested, as `level_idc` (60 is 6.0).
    pub fn level(&self) -> u32 {
        self.level
    }

    /// The Annex B parameter sets or AV1 sequence OBU from the negotiated output type (empty when absent).
    pub fn sequence_header(&self) -> &[u8] {
        &self.sequence_header
    }

    /// Pictures submitted and not yet returned.
    pub fn in_flight(&self) -> usize {
        self.queue.frames.len()
    }

    /// Accepted key requests whose output was an ordinary picture. The caller can retry on a
    /// later picture when an output has `key_requested == true` and `key == false`.
    pub fn missed_keys(&self) -> u64 {
        self.queue.missed_keys
    }

    /// MFT input credits held. Submission also requires a free tracked input sample.
    pub fn credits(&self) -> u32 {
        self.queue.credits
    }

    fn refresh_output_contract(&mut self) -> Result<(), EncoderError> {
        // SAFETY: Reads a blob into a buffer of its size.
        unsafe {
            let ty = self
                .mft
                .GetOutputCurrentType(0)
                .map_err(stage("Current output type"))?;
            verify_output_type(&ty, &self.options, self.level)?;
            verify_codec_settings(&self.options, |key| self.api.GetValue(key))?;
            // Confirm the first key's bitstream even if the driver omitted profile or level.
            self.verify_key_sps = true;
            let len = optional_attribute(
                "Sequence header size",
                ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER),
            )?
            .unwrap_or(0);
            self.sequence_header.resize(len as usize, 0);
            if len != 0 {
                ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut self.sequence_header, None)
                    .map_err(stage("Sequence header"))?;
            }
        }
        Ok(())
    }

    fn run<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<T, EncoderError>,
    ) -> Result<T, EncoderError> {
        if let StreamState::Failed(error) = &self.state {
            return Err(error.clone());
        }
        operation(self).map_err(|error| {
            let error = classify_failure(error, device_removed(&self.device));
            self.queue.credits = 0;
            self.state = StreamState::Failed(error.clone());
            error
        })
    }

    /// Submits one NV12 texture (of the coded size, on the encoder's device) with its time in
    /// 100 ns. Times must increase. With `force_key` this picture requests an IDR after earlier
    /// pictures have returned. If that wait times out, the picture is rejected with `KeyWait`.
    /// The MFT receives a nominal duration based on the configured rate. The muxer uses the
    /// submitted timestamps to derive actual durations.
    /// Events are taken first, so outputs that are ready come back in the vector either way.
    pub fn submit(
        &mut self,
        texture: &ID3D11Texture2D,
        time: i64,
        force_key: bool,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<Submit, EncoderError> {
        self.submit_with_key_wait(texture, time, force_key, FORCE_KEY_WAIT, out)
    }

    /// Like `submit`, with a caller-supplied budget for waiting on earlier pictures.
    pub fn submit_with_key_wait(
        &mut self,
        texture: &ID3D11Texture2D,
        time: i64,
        force_key: bool,
        wait: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<Submit, EncoderError> {
        self.run(|enc| {
            enc.poll_events(out)?;
            if force_key
                && enc.in_flight() > 0
                && (wait.is_zero()
                    || !wait_until(wait, || {
                        enc.poll_events(out)?;
                        Ok(enc.in_flight() == 0)
                    })?)
            {
                return Ok(Submit::KeyWait);
            }
            enc.submit_ready(texture, time, force_key)
        })
    }

    fn submit_ready(
        &mut self,
        texture: &ID3D11Texture2D,
        time: i64,
        force_key: bool,
    ) -> Result<Submit, EncoderError> {
        if self.state != StreamState::Running {
            return Ok(Submit::NoCredit);
        }
        self.queue.submit(
            time,
            self.nominal_duration,
            force_key,
            || self.input.reserve(),
            |sample| {
                let size = (self.options.width, self.options.height);
                let format = if self.options.hdr10 {
                    DXGI_FORMAT_P010
                } else {
                    DXGI_FORMAT_NV12
                };
                Self::copy_input(&self.device, &self.context, size, format, texture, sample)?;
                if force_key {
                    // The codec control targets the next ProcessInput. Keep the calls together.
                    set(
                        &self.api,
                        &CODECAPI_AVEncVideoForceKeyFrame,
                        1u32.into(),
                        "forced key",
                    )?;
                }
                // SAFETY: The sample is live through the call. The transform retains it as needed.
                unsafe { self.mft.ProcessInput(0, sample, 0) }.map_err(stage("Encoder input"))
            },
        )
    }

    fn copy_input(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        size: (u32, u32),
        format: DXGI_FORMAT,
        texture: &ID3D11Texture2D,
        sample: &IMFSample,
    ) -> Result<(), EncoderError> {
        // SAFETY: The source and destination are live. The immediate context orders the GPU
        // copy before any later command that reuses the caller's texture on the same device.
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if (desc.Width, desc.Height) != size
                || desc.Format != format
                || desc.SampleDesc.Count != 1
                || &texture.GetDevice().map_err(stage("Input texture device"))? != device
            {
                return Err(EncoderError::Unsupported(format!(
                    "input must be a {}x{} {} texture on the encoder's device",
                    size.0,
                    size.1,
                    if format == DXGI_FORMAT_P010 {
                        "P010"
                    } else {
                        "NV12"
                    }
                )));
            }
            let buffer = sample.GetBufferByIndex(0).map_err(stage("Input buffer"))?;
            let surface: IMFDXGIBuffer = buffer.cast().map_err(stage("Input surface buffer"))?;
            let mut dest = None::<ID3D11Texture2D>;
            surface
                .GetResource(&ID3D11Texture2D::IID, (&raw mut dest).cast())
                .map_err(stage("Input surface"))?;
            let dest = dest.ok_or_else(|| EncoderError::Other("No input surface".into()))?;
            let subresource = surface
                .GetSubresourceIndex()
                .map_err(stage("Input subresource"))?;
            let buffer2d: IMF2DBuffer = buffer.cast().map_err(stage("Input 2D buffer"))?;
            let len = buffer2d
                .GetContiguousLength()
                .map_err(stage("Surface length"))?;
            buffer
                .SetCurrentLength(len)
                .map_err(stage("Surface length"))?;
            context.CopySubresourceRegion(&dest, subresource, 0, 0, 0, texture, 0, None);
        }
        Ok(())
    }

    /// Takes the encoder's pending events without waiting: input credits and outputs.
    pub fn poll(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        self.run(|enc| enc.poll_events(out))
    }

    fn poll_events(&mut self, out: &mut Vec<EncodedFrame>) -> Result<(), EncoderError> {
        if !matches!(self.state, StreamState::Running | StreamState::Draining) {
            return Ok(());
        }
        loop {
            // SAFETY: Event queries on the encoder's own generator.
            let event = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    return if device_removed(&self.device) {
                        Err(EncoderError::DeviceLost)
                    } else {
                        Ok(())
                    };
                }
                Err(e) => return Err(stage("Encoder event")(e)),
            };
            // SAFETY: The event is live while its status and type are read.
            let kind = unsafe {
                event
                    .GetStatus()
                    .map_err(stage("Event status"))?
                    .ok()
                    .map_err(stage("Encoder event status"))?;
                event.GetType().map_err(stage("Event type"))?
            };
            #[allow(non_upper_case_globals)] // SDK event identifiers
            match MF_EVENT_TYPE(kind as i32) {
                METransformNeedInput if self.state == StreamState::Running => {
                    self.queue.credits += 1
                }
                METransformHaveOutput => self.output(out)?,
                METransformDrainComplete if self.state == StreamState::Draining => {
                    self.state = StreamState::Drained;
                    return Ok(());
                }
                MEError => {
                    return Err(EncoderError::Other(
                        "The video encoder reported an error".into(),
                    ));
                }
                _ => {}
            }
        }
    }

    /// Polls until an input credit and surface are available or `timeout` passes.
    pub fn wait_for_credit(
        &mut self,
        timeout: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<bool, EncoderError> {
        self.run(|enc| {
            if enc.state != StreamState::Running {
                return Ok(false);
            }
            wait_until(timeout, || {
                enc.poll_events(out)?;
                Ok(enc.credits() > 0 && enc.input.free_count()? > 0)
            })
        })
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
                self.refresh_output_contract()?;
                return Ok(());
            }
            result.map_err(stage("Encoder output"))?;
            let Some(s) = sample else { return Ok(()) };
            let time = s.GetSampleTime().map_err(stage("Output time"))?;
            let decode_time = optional_attribute(
                "Output decode time",
                s.GetUINT64(&MFSampleExtension_DecodeTimestamp),
            )?
            .map(|d| d as i64);
            let buffer = s
                .ConvertToContiguousBuffer()
                .map_err(stage("Output bytes"))?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0;
            buffer
                .Lock(&mut ptr, None, Some(&mut len))
                .map_err(stage("Output lock"))?;
            let bytes = if len == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(ptr, len as usize).to_vec()
            };
            buffer.Unlock().map_err(stage("Output unlock"))?;
            let format = match self.options.codec {
                Codec::H264 => OutputFormat::H264(self.verify_key_sps.then_some(self.level)),
                Codec::Hevc => OutputFormat::Hevc {
                    hdr10: self.options.hdr10,
                },
                Codec::Av1 => OutputFormat::Av1 {
                    hdr10: self.options.hdr10,
                    clean: optional_attribute(
                        "Output clean point",
                        s.GetUINT32(&MFSampleExtension_CleanPoint),
                    )?
                    .is_some_and(|value| value != 0),
                },
            };
            let frame =
                self.queue
                    .receive(bytes, time, decode_time, &self.sequence_header, format)?;
            if frame.key {
                self.verify_key_sps = false;
            }
            out.push(frame);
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
        self.run(|enc| enc.finish_stream(timeout, out))
    }

    fn finish_stream(
        &mut self,
        timeout: Duration,
        out: &mut Vec<EncodedFrame>,
    ) -> Result<(), EncoderError> {
        if self.state == StreamState::Finished {
            return Ok(());
        }
        self.state = StreamState::Draining;
        self.queue.credits = 0;
        // SAFETY: Stream messages on the encoder's own transform.
        unsafe {
            self.mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
                .map_err(stage("End of stream"))?;
            self.mft
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .map_err(stage("Drain"))?;
        }
        let start = Instant::now();
        while self.state != StreamState::Drained {
            self.poll_events(out)?;
            if self.state == StreamState::Drained {
                break;
            }
            if start.elapsed() >= timeout {
                return Err(EncoderError::Other(
                    "The video encoder did not finish in time".into(),
                ));
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        // SAFETY: As above.
        unsafe {
            self.mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)
                .map_err(stage("End streaming"))?;
        }
        check_drain(self.in_flight())?;
        self.state = StreamState::Finished;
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
    fn a_driver_refusing_the_srgb_hint_gets_the_h264_types_of_the_first_recorder() {
        let h264 = EncoderOptions::new(640, 480, 60);
        // Refuses every media type that carries the sRGB transfer, as Astra's H3 describes.
        let refuse_srgb = |tried: &mut Vec<u32>, o: &EncoderOptions, colour| {
            let transfer = transfer_function(o, colour);
            tried.push(transfer.0 as u32);
            if transfer == MFVideoTransFunc_sRGB {
                Err(EncoderError::Unsupported("sRGB media type".into()))
            } else {
                Ok(transfer)
            }
        };
        let mut tried = Vec::new();
        assert_eq!(
            negotiate(colour_requests(&h264), |colour| refuse_srgb(
                &mut tried, &h264, colour
            )),
            Ok(MFVideoTransFunc_709)
        );
        assert_eq!(
            tried,
            [
                MFVideoTransFunc_sRGB.0 as u32,
                MFVideoTransFunc_709.0 as u32
            ]
        );
        // The retry is the type of the H.264-only recorder: nothing else differs.
        for kind in [MFVideoFormat_H264, MFVideoFormat_NV12] {
            let legacy = video_type(&h264, kind, ColourRequest::Legacy).unwrap();
            let hinted = video_type(&h264, kind, ColourRequest::Signalled).unwrap();
            // SAFETY: Read-only queries on media types owned here.
            unsafe {
                assert_eq!(
                    legacy.GetUINT32(&MF_MT_TRANSFER_FUNCTION).unwrap(),
                    MFVideoTransFunc_709.0 as u32
                );
                assert_eq!(
                    legacy.GetUINT32(&MF_MT_VIDEO_PRIMARIES).unwrap(),
                    MFVideoPrimaries_BT709.0 as u32
                );
                assert_eq!(
                    legacy.GetUINT32(&MF_MT_YUV_MATRIX).unwrap(),
                    MFVideoTransferMatrix_BT709.0 as u32
                );
                assert_eq!(
                    legacy.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap(),
                    MFNominalRange_16_235.0 as u32
                );
                hinted
                    .SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)
                    .unwrap();
                assert!(
                    legacy
                        .Compare(&hinted, MF_ATTRIBUTES_MATCH_ALL_ITEMS)
                        .unwrap()
                        .as_bool()
                );
            }
        }
        // A request that works is used as is, and device loss is not retried.
        let mut calls = 0;
        assert_eq!(
            negotiate(colour_requests(&h264), |colour| {
                calls += 1;
                Ok(colour)
            }),
            Ok(ColourRequest::Signalled)
        );
        assert_eq!(
            negotiate(colour_requests(&h264), |_| {
                calls += 1;
                Err::<(), _>(EncoderError::DeviceLost)
            }),
            Err(EncoderError::DeviceLost)
        );
        assert_eq!(calls, 2);
        // AV1, HEVC and HDR have no second request: their refusal is the caller's fallback.
        for (codec, hdr10) in [
            (Codec::Av1, false),
            (Codec::Hevc, false),
            (Codec::Hevc, true),
        ] {
            let options = EncoderOptions {
                codec,
                hdr10,
                ..h264
            };
            let mut tried = Vec::new();
            let refused = negotiate(colour_requests(&options), |colour| {
                tried.push(colour);
                Err::<(), _>(EncoderError::Unsupported("refused".into()))
            });
            assert_eq!(refused, Err(EncoderError::Unsupported("refused".into())));
            assert_eq!(tried, [ColourRequest::Signalled]);
        }
    }

    #[test]
    fn s4_keys_use_inline_or_negotiated_headers() {
        use mdcap_mux::{av1, hevc};

        let hevc_frame = include_bytes!("../../mdcap-mux/tests/fixtures/s4-nvidia-hevc-key.hevc");
        let boundary = hevc_frame
            .windows(6)
            .position(|bytes| bytes == [0, 0, 0, 1, 0x26, 1])
            .unwrap();
        let (header, picture) = hevc_frame.split_at(boundary);
        let format = OutputFormat::Hevc { hdr10: false };
        let (complete, key) = packet(format, picture.to_vec(), header, 0).unwrap();
        assert!(key);
        assert_eq!(hevc::access_unit(&complete), hevc::access_unit(hevc_frame));
        assert_eq!(
            packet(format, picture.to_vec(), &[], 0),
            Err(EncoderError::Bitstream(mdcap_mux::Error::BadCodecHeader(
                "HEVC slice or parameter set references an undefined ID"
            )))
        );

        let av1_frame = include_bytes!("../../mdcap-mux/tests/fixtures/s4-nvidia-av1-key.obu");
        let format = OutputFormat::Av1 {
            hdr10: false,
            clean: true,
        };
        let unit = av1::temporal_unit(av1_frame);
        let header = unit.sequence_header.as_ref().unwrap();
        let (complete, key) =
            packet(format, unit.sample[header.len()..].to_vec(), header, 0).unwrap();
        assert!(key);
        assert_eq!(av1::temporal_unit(&complete), unit);
        assert_eq!(
            packet(format, av1_frame.to_vec(), &[], 0).unwrap(),
            (av1_frame.to_vec(), true)
        );
    }

    #[test]
    fn hevc_repeated_pps_does_not_hide_another_negotiated_id() {
        let frame = include_bytes!("../../mdcap-mux/tests/fixtures/s4-nvidia-hevc-key.hevc");
        let pps1 = [0, 0, 0, 1, 0x44, 1, 0x58];
        let (completed, key) = packet(
            OutputFormat::Hevc { hdr10: false },
            frame.to_vec(),
            &pps1,
            0,
        )
        .unwrap();
        assert!(key);
        let sets = mdcap_mux::hevc::access_unit(&completed);
        assert_eq!(sets.pps.len(), 2);
        assert_eq!(sets.pps[1], pps1[4..]);
        let conflict = [0, 0, 0, 1, 0x44, 1, 0xc0];
        assert!(matches!(
            packet(
                OutputFormat::Hevc { hdr10: false },
                frame.to_vec(),
                &conflict,
                0
            ),
            Err(EncoderError::Bitstream(mdcap_mux::Error::BadCodecHeader(
                "conflicting HEVC parameter set ID"
            )))
        ));
    }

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
    fn each_macroblock_dimension_must_fit_the_level() {
        assert_eq!(level_for(4096, 64, 60, 10_000_000), Some(40));
        assert_eq!(level_for(4097, 64, 60, 10_000_000), Some(42));
        assert_eq!(level_for(5120, 64, 60, 10_000_000), Some(50));
        assert_eq!(level_for(64, 5120, 60, 10_000_000), Some(50));
    }

    #[test]
    fn sps_is_found_behind_either_start_code() {
        assert!(has_nal(&[0, 0, 0, 1, 0x67, 1], 7));
        assert!(has_nal(&[0, 0, 1, 0x67, 1], 7));
        assert!(!has_nal(&[0, 0, 1, 0x65, 0x67, 0x67], 7));
        assert!(!has_nal(&[], 7));
    }

    #[test]
    fn keys_need_both_parameter_sets_before_the_picture() {
        let sps = [0, 0, 0, 1, 0x67, 100, 0, 41, 0xac];
        let pps = [0, 0, 1, 0x68, 0xce, 0x3c];
        let idr = [0, 0, 1, 0x65, 0x88];
        let header = [&sps[..], &pps[..]].concat();
        let complete = [&header[..], &idr[..]].concat();
        assert_eq!(complete_key(complete.clone(), &[], 42), Ok(complete));
        for key in [
            [&sps[..], &idr[..]].concat(),
            [&pps[..], &idr[..]].concat(),
            idr.to_vec(),
        ] {
            let filled = complete_key(key.clone(), &header, 42).unwrap();
            assert_eq!(parameter_sets(&filled), (Some(&sps[4..]), Some(&pps[3..])));
            assert_eq!(annex_b_nals(&filled).count(), 3);
            assert_eq!(
                complete_key(key, &[], 42),
                Err(EncoderError::MissingParameterSets(42))
            );
        }
        let truncated_pps = [0, 0, 1, 0x68];
        assert_eq!(
            complete_key(idr.to_vec(), &[&sps[..], &truncated_pps[..]].concat(), 42),
            Err(EncoderError::MissingParameterSets(42))
        );
        let late_pps = [&sps[..], &idr[..], &pps[..]].concat();
        assert_eq!(
            complete_key(late_pps, &[], 42),
            Err(EncoderError::MissingParameterSets(42))
        );
        let different_sps_pps = [0, 0, 1, 0x68, 0xa8];
        let mismatched = [&sps[..], &different_sps_pps[..], &idr[..]].concat();
        assert_eq!(
            complete_key(mismatched, &header, 42),
            Err(EncoderError::MissingParameterSets(42))
        );
    }

    #[test]
    fn rejects_visible_dimensions_outside_the_coded_padding() {
        let coded = EncoderOptions::new(1280, 720, 60);
        for (visible_width, visible_height) in [(1280, 720), (1279, 720), (1280, 719), (1279, 719)]
        {
            assert_eq!(
                validate_options(&EncoderOptions {
                    visible_width,
                    visible_height,
                    ..coded
                }),
                Ok(41)
            );
        }
        for (visible_width, visible_height) in
            [(1281, 720), (1280, 721), (0, 720), (1280, 718), (1278, 720)]
        {
            assert!(matches!(
                validate_options(&EncoderOptions { visible_width, visible_height, ..coded }),
                Err(EncoderError::Unsupported(s)) if s.contains("visible size")
            ));
        }
    }

    #[test]
    fn a_removed_device_overrides_a_generic_mft_error() {
        let error = EncoderError::Other("Encoder output: E_FAIL".into());
        assert_eq!(
            classify_failure(error.clone(), true),
            EncoderError::DeviceLost
        );
        assert_eq!(classify_failure(error.clone(), false), error);
    }

    #[test]
    fn setting_and_optional_metadata_errors_preserve_device_loss() {
        use windows::core::Error;

        for code in [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET] {
            assert_eq!(
                unsupported("output type")(Error::from_hresult(code)),
                EncoderError::DeviceLost
            );
            assert_eq!(
                verify_setting("low latency", true, Err(Error::from_hresult(code))),
                Err(EncoderError::DeviceLost)
            );
            assert_eq!(
                optional_attribute::<u64>("Output decode time", Err(Error::from_hresult(code))),
                Err(EncoderError::DeviceLost)
            );
        }
        assert_eq!(
            optional_attribute::<u64>(
                "Output decode time",
                Err(Error::from_hresult(MF_E_ATTRIBUTENOTFOUND))
            ),
            Ok(None)
        );
        assert!(matches!(
            optional_attribute::<u64>("Output decode time", Err(Error::from_hresult(MF_E_INVALIDTYPE))),
            Err(EncoderError::Other(s)) if s.contains("Output decode time")
        ));
    }

    #[test]
    fn reports_pictures_left_over_at_drain() {
        assert_eq!(check_drain(0), Ok(()));
        assert_eq!(check_drain(2), Err(EncoderError::Lost(2)));
    }

    #[test]
    fn a_missed_key_is_returned_and_can_be_retried_on_the_next_picture() {
        let _mf = MfLife::start().unwrap();
        let mut queue = InputQueue {
            credits: 3,
            ..Default::default()
        };
        queue.submit(42, 1, true, test_sample, |_| Ok(())).unwrap();
        let ordinary = vec![0, 0, 1, 0x61, 0x88];
        let missed = queue
            .receive(
                ordinary.clone(),
                42,
                Some(42),
                &[],
                OutputFormat::H264(None),
            )
            .unwrap();
        assert_eq!(
            missed,
            EncodedFrame {
                data: ordinary.clone(),
                time: 42,
                key: false,
                key_requested: true
            }
        );
        assert_eq!(queue.missed_keys, 1);
        assert_eq!(queue.last_time, Some(42));
        assert_eq!(
            queue.submit(43, 1, true, test_sample, |_| Ok(())),
            Ok(Submit::Accepted)
        );
        let retried = queue
            .receive(test_idr(100, 41), 43, None, &[], OutputFormat::H264(None))
            .unwrap();
        assert!(retried.key && retried.key_requested);
        queue.submit(44, 1, false, test_sample, |_| Ok(())).unwrap();
        queue
            .receive(ordinary, 44, None, &[], OutputFormat::H264(None))
            .unwrap();
        assert_eq!(queue.missed_keys, 1);
        assert!(queue.frames.is_empty());
    }

    fn test_sample() -> Result<Option<IMFSample>, EncoderError> {
        // SAFETY: Test callers hold an active Media Foundation session.
        unsafe { MFCreateSample() }
            .map(Some)
            .map_err(stage("Test sample"))
    }

    fn test_idr(profile: u8, level: u8) -> Vec<u8> {
        vec![
            0, 0, 1, 0x67, profile, 0, level, 0xac, 0, 0, 1, 0x68, 0xce, 0, 0, 1, 0x65, 0x88,
        ]
    }

    #[test]
    fn forced_input_leaves_the_output_picture_type_attribute_unset() {
        let _mf = MfLife::start().unwrap();
        let mut queue = InputQueue {
            credits: 1,
            ..Default::default()
        };
        queue
            .submit(0, 1, true, test_sample, |sample| {
                // SAFETY: Read-only query on the live sample submitted to the fixture.
                assert_eq!(
                    unsafe { sample.GetUINT32(&MFSampleExtension_VideoEncodePictureType) }
                        .unwrap_err()
                        .code(),
                    MF_E_ATTRIBUTENOTFOUND
                );
                Ok(())
            })
            .unwrap();
        assert!(queue.frames[0].key_requested);
    }

    #[test]
    fn a_forced_input_waits_for_earlier_pictures_even_with_credit() {
        let _mf = MfLife::start().unwrap();
        let mut queue = InputQueue::default();
        assert_eq!(
            queue.submit(0, 1, false, || panic!("no credit"), |_| panic!("no sample")),
            Ok(Submit::NoCredit)
        );
        queue.credits = 4;
        assert_eq!(
            queue.submit(0, 1, true, || Ok(None), |_| panic!("pool exhausted")),
            Ok(Submit::NoSurface)
        );
        assert_eq!(queue.credits, 4);

        let mut mft_inputs = Vec::new();
        for i in 0..3 {
            assert_eq!(
                queue.submit(i, 1, false, test_sample, |sample| {
                    mft_inputs.push(sample.clone());
                    Ok(())
                }),
                Ok(Submit::Accepted)
            );
        }
        assert_eq!(queue.frames.len(), 3);
        assert_eq!(queue.credits, 1);

        for (i, (frame, sample)) in queue.frames.iter().zip(&mft_inputs).enumerate() {
            // SAFETY: The simulated transform still holds each of its input samples.
            unsafe {
                assert_eq!(sample.GetSampleTime().unwrap(), i as i64);
                assert_eq!(frame.time, i as i64);
            }
        }
        assert_eq!(
            queue.submit(3, 1, true, test_sample, |_| panic!("older pictures queued")),
            Ok(Submit::KeyWait)
        );
        assert_eq!(
            wait_until(Duration::ZERO, || Ok(queue.frames.is_empty())),
            Ok(false)
        );
        assert_eq!(queue.credits, 1);
        assert_eq!(
            wait_until(FORCE_KEY_WAIT, || {
                if let Some(frame) = queue.frames.front() {
                    queue.receive(
                        vec![0, 0, 1, 0x61],
                        frame.time,
                        None,
                        &[],
                        OutputFormat::H264(None),
                    )?;
                }
                Ok(queue.frames.is_empty())
            }),
            Ok(true)
        );
        assert_eq!(
            queue.submit(3, 1, true, test_sample, |_| Ok(())),
            Ok(Submit::Accepted)
        );
        assert!(queue.frames[0].key_requested);
    }

    #[test]
    fn reports_settings_that_differ_from_their_readback() {
        assert_eq!(verify_setting("low latency", true, Ok(true)), Ok(()));
        assert!(matches!(
            verify_setting("low latency", true, Ok(false)),
            Err(EncoderError::Unsupported(s)) if s.contains("low latency") && s.contains("false")
        ));
        assert!(matches!(
            verify_setting("quality rate control", 3u32, Ok(0u32)),
            Err(EncoderError::Unsupported(s)) if s.contains("quality rate control") && s.contains("expected 3")
        ));
    }

    #[test]
    fn verifies_the_negotiated_format_and_persistent_settings() {
        let opts = EncoderOptions::new(1280, 720, 60);
        let _mf = MfLife::start().unwrap();
        let ty = video_type(&opts, MFVideoFormat_H264, ColourRequest::Signalled).unwrap();
        assert_eq!(verify_output_type(&ty, &opts, 41), Ok(()));
        // SAFETY: The test owns the media type and mutates only its own attributes.
        unsafe {
            ty.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)
                .unwrap();
            ty.SetUINT32(&MF_MT_MPEG2_LEVEL, 41).unwrap();
            assert_eq!(verify_output_type(&ty, &opts, 41), Ok(()));
            assert_eq!(verify_output_type(&ty, &opts, 40), Ok(()));
            ty.SetUINT32(&MF_MT_MPEG2_LEVEL, 40).unwrap();
            assert!(
                matches!(verify_output_type(&ty, &opts, 41), Err(EncoderError::Unsupported(s)) if s.contains("H.264 level"))
            );
            ty.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)
                .unwrap();
            assert!(
                matches!(verify_output_type(&ty, &opts, 40), Err(EncoderError::Unsupported(s)) if s.contains("H.264 profile"))
            );
        }
        for (changed, _, name) in codec_settings(&opts) {
            let result = verify_codec_settings(&opts, |key| {
                if *key == CODECAPI_AVLowLatencyMode {
                    return Ok(true.into());
                }
                let (_, value, _) = codec_settings(&opts)
                    .into_iter()
                    .find(|(g, _, _)| g == key)
                    .unwrap();
                Ok((value + u32::from(*key == changed)).into())
            });
            assert!(matches!(result, Err(EncoderError::Unsupported(s)) if s.contains(name)));
        }
    }

    #[test]
    fn first_key_sps_confirms_high_profile_and_minimum_level() {
        for (profile, level, mismatch) in [
            (100, 41, None),
            (100, 42, None),
            (118, 42, None), // extension SPS is passed through to the muxer
            (77, 41, Some("H.264 profile")),
            (100, 40, Some("H.264 level")),
        ] {
            let mut queue = InputQueue::default();
            queue.frames.push_back(InFlight {
                time: 0,
                key_requested: false,
            });
            let frame = queue.receive(
                test_idr(profile, level),
                0,
                None,
                &[],
                OutputFormat::H264(Some(41)),
            );
            if let Some(name) = mismatch {
                assert!(matches!(frame, Err(EncoderError::Unsupported(s)) if s.contains(name)));
            } else {
                assert!(frame.unwrap().key);
            }
        }
    }

    #[test]
    fn invalid_size_or_rate_is_rejected_without_a_device() {
        for opts in [
            EncoderOptions::new(3440, 1440, 864),
            EncoderOptions::new(903, 336, 60),
            EncoderOptions::new(u32::MAX - 1, u32::MAX - 1, u32::MAX),
        ] {
            assert!(matches!(
                validate_options(&opts),
                Err(EncoderError::Unsupported(_))
            ));
        }
    }
}

/// Checks on the real hardware encoder: a synthetic clip through the muxer and FFmpeg.
#[cfg(test)]
mod hardware_tests {
    use super::*;
    use mdcap_mux::entry::{Colour, ColourBoxes};
    use mdcap_mux::fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample};
    use mdcap_mux::sink::{FragmentBatch, FragmentFile};
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
    };
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

    const SHUTTER_TOOLS: &str = r"C:\Program Files\Shutter Encoder\app\Library";

    fn tool_path(name: &OsStr, path: Option<&OsStr>, bundled: &Path) -> PathBuf {
        if let Some(found) = path
            .into_iter()
            .flat_map(std::env::split_paths)
            .map(|dir| dir.join(name))
            .find(|exe| exe.is_file())
        {
            return found;
        }
        let fallback = bundled.join(name);
        if fallback.is_file() {
            fallback
        } else {
            PathBuf::from(name)
        }
    }

    fn media_tool(name: &str) -> Command {
        Command::new(tool_path(
            OsStr::new(name),
            std::env::var_os("PATH").as_deref(),
            Path::new(SHUTTER_TOOLS),
        ))
    }

    #[test]
    fn media_tool_checks_path_before_the_bundle() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap();
        let dir = exe.parent().unwrap();
        let absent = dir.join("missing-media-tool-directory");
        let path = std::env::join_paths([&absent, dir]).unwrap();
        assert_eq!(tool_path(name, Some(&path), &absent), exe);
        assert_eq!(tool_path(name, None, dir), exe);
        assert_eq!(tool_path(name, None, &absent), PathBuf::from(name));
    }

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

    /// Decodes every picture and checks the position of the bright bar in its first luma row.
    fn checked_decoded_frames(path: &Path, width: usize) -> usize {
        let out = media_tool("ffmpeg.exe")
            .args(["-v", "error", "-xerror", "-err_detect", "explode", "-i"])
            .arg(path)
            .args([
                "-vf",
                "crop=iw:2:0:0",
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "rawvideo",
                "-",
            ])
            .output()
            .expect("run ffmpeg");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && err.trim().is_empty(),
            "ffmpeg: {err}"
        );
        let frames = out.stdout.chunks_exact(width * 3);
        assert!(frames.remainder().is_empty());
        let count = frames.len();
        for (n, frame) in frames.enumerate() {
            let x = n % 160 * 8 + 4;
            assert!(
                frame[x] >= 220,
                "picture {n} has luma {} at its bar",
                frame[x]
            );
        }
        count
    }

    /// The video packets as (pts, dts in 90 kHz, key).
    fn packets(path: &Path) -> Vec<(i64, i64, bool)> {
        let out = media_tool("ffprobe.exe")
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
        let out = media_tool("ffprobe.exe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v",
                "-show_entries",
                "stream=profile,width,height,pix_fmt,level,has_b_frames,color_range,color_space,color_transfer,color_primaries,chroma_location",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(path)
            .output()
            .expect("run ffprobe");
        assert!(
            out.status.success(),
            "ffprobe: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn assert_vui_colour(info: &str) {
        for field in [
            "color_range=tv",
            "color_primaries=bt709",
            "color_transfer=iec61966-2-1",
            "color_space=bt709",
            "chroma_location=left",
        ] {
            assert!(
                info.lines().any(|line| line == field),
                "expected {field} in:\n{info}"
            );
        }
    }

    #[test]
    #[ignore = "requires a D3D11 hardware device and a hardware H.264 MFT"]
    fn in_flight_samples_keep_distinct_copies_until_release() {
        let (w, h) = (1280, 720);
        let dev = device(D3D_DRIVER_TYPE_HARDWARE);
        let mut enc = Encoder::new(&dev, &EncoderOptions::new(w, h, 60)).unwrap();
        let source = picture(&dev, w, h, 0);
        let next = picture(&dev, w, h, 1);
        assert_eq!(enc.submit_ready(&source, 0, false), Ok(Submit::NoCredit));

        let mut held: Vec<_> = (0..INPUT_SAMPLES)
            .map(|_| enc.input.reserve().unwrap().unwrap())
            .collect();
        Encoder::copy_input(
            &dev,
            &enc.context,
            (w, h),
            DXGI_FORMAT_NV12,
            &source,
            &held[0],
        )
        .unwrap();
        // SAFETY: Both textures are on this device and have the same dimensions and format.
        unsafe { enc.context.CopyResource(&source, &next) };
        Encoder::copy_input(
            &dev,
            &enc.context,
            (w, h),
            DXGI_FORMAT_NV12,
            &source,
            &held[1],
        )
        .unwrap();

        let luma = |sample: &IMFSample| {
            // SAFETY: The sample is held through the whole readback.
            unsafe {
                let b: IMF2DBuffer = sample.GetBufferByIndex(0).unwrap().cast().unwrap();
                let mut bytes = vec![0; b.GetContiguousLength().unwrap() as usize];
                b.ContiguousCopyTo(&mut bytes).unwrap();
                bytes[0]
            }
        };
        assert_eq!(luma(&held[0]), 235);
        assert_eq!(luma(&held[1]), 16);

        // Simulate the transform retaining an input after ProcessInput returns.
        let retained = held[0].clone();
        drop(held.swap_remove(0));
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while enc.credits() == 0 && Instant::now() < deadline {
            enc.poll(&mut out).unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        let credits = enc.credits();
        assert!(credits > 0);
        assert!(!enc.wait_for_credit(Duration::ZERO, &mut out).unwrap());
        assert_eq!(
            enc.submit(&source, 0, false, &mut out),
            Ok(Submit::NoSurface)
        );
        assert!(enc.credits() >= credits);
        assert_eq!(enc.in_flight(), 0);
        assert_eq!(luma(&retained), 235);

        drop(retained);
        assert!(
            enc.wait_for_credit(Duration::from_secs(2), &mut out)
                .unwrap()
        );
        let free_before = enc.input.free_count().unwrap();
        assert_eq!(free_before, 1);
        assert_eq!(
            enc.submit(&source, 0, false, &mut out),
            Ok(Submit::Accepted)
        );
        let free_after = enc.input.free_count().unwrap();
        if free_after == free_before {
            println!(
                "pool free count {free_before} -> {free_after}: sample already released after ProcessInput"
            );
        } else {
            assert_eq!(free_after, free_before - 1);
            println!("pool free count {free_before} -> {free_after} after ProcessInput");
        }
        // Model unused NeedInput events already counted when EOS invalidates them.
        enc.queue.credits = 3;
        enc.finish(Duration::from_secs(2), &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(enc.credits(), 0);
        assert_eq!(enc.finish(Duration::ZERO, &mut out), Ok(()));
        assert_eq!(enc.wait_for_credit(Duration::ZERO, &mut out), Ok(false));
        assert_eq!(
            enc.submit(&source, 1, false, &mut out),
            Ok(Submit::NoCredit)
        );
    }

    #[test]
    #[ignore = "requires a D3D11 hardware device and a hardware H.264 MFT"]
    fn forced_keys_land_in_a_queued_burst() {
        let (w, h, count) = (1280, 720, 32);
        let forced = [1, 3, 4, 9, 13, 14, 21];
        let dev = device(D3D_DRIVER_TYPE_HARDWARE);
        let mut enc = Encoder::new(&dev, &EncoderOptions::new(w, h, 60)).unwrap();
        let src = picture(&dev, w, h, 0);
        let mut out = Vec::new();
        // The producer has an entire burst ready before the MFT accepts the first picture.
        let mut pending: VecDeque<_> = (0..count)
            .map(|n| (n * 166_667, forced.contains(&n)))
            .collect();
        let mut max_in_flight = 0;
        let mut forced_depths = Vec::new();
        while let Some((time, force)) = pending.pop_front() {
            if force {
                forced_depths.push(enc.in_flight());
            }
            let start = Instant::now();
            while enc.submit(&src, time, force, &mut out).unwrap() != Submit::Accepted {
                let remaining = Duration::from_secs(2).saturating_sub(start.elapsed());
                assert!(!remaining.is_zero() && enc.wait_for_credit(remaining, &mut out).unwrap());
            }
            max_in_flight = max_in_flight.max(enc.in_flight());
        }
        enc.finish(Duration::from_secs(5), &mut out).unwrap();
        println!(
            "MFT in-flight depth before forced submissions: {forced_depths:?}; peak {max_in_flight}"
        );
        assert_eq!(enc.missed_keys(), 0);
        assert_eq!(out.len(), count as usize);
        for (i, frame) in out.iter().enumerate() {
            let n = i as i64;
            let force = forced.contains(&n);
            assert_eq!(frame.time, n * 166_667);
            assert_eq!(frame.key_requested, force);
            assert_eq!(frame.key, n == 0 || force, "picture {i}");
        }
    }

    #[test]
    #[ignore = "requires a D3D11 hardware device and a hardware H.264 MFT"]
    fn a_lost_drain_is_sticky_for_every_stream_operation() {
        let dev = device(D3D_DRIVER_TYPE_HARDWARE);
        let mut enc = Encoder::new(&dev, &EncoderOptions::new(1280, 720, 60)).unwrap();
        let src = picture(&dev, 1280, 720, 0);
        let mut out = Vec::new();
        assert!(
            enc.wait_for_credit(Duration::from_secs(2), &mut out)
                .unwrap()
        );
        assert_eq!(enc.submit(&src, 0, false, &mut out), Ok(Submit::Accepted));
        // Inject two tracked inputs whose output will never arrive.
        for time in [166_667, 333_334] {
            enc.queue.frames.push_back(InFlight {
                time,
                key_requested: false,
            });
        }
        let lost = EncoderError::Lost(2);
        assert_eq!(
            enc.finish(Duration::from_secs(2), &mut out),
            Err(lost.clone())
        );
        assert_eq!(out.len(), 1);
        assert_eq!(enc.poll(&mut out), Err(lost.clone()));
        assert_eq!(
            enc.wait_for_credit(Duration::ZERO, &mut out),
            Err(lost.clone())
        );
        assert_eq!(enc.submit(&src, 500_001, true, &mut out), Err(lost.clone()));
        assert_eq!(enc.finish(Duration::ZERO, &mut out), Err(lost));
        assert_eq!(out.len(), 1);
    }

    #[test]
    #[ignore = "requires the D3D11 WARP runtime"]
    fn a_missing_encoder_is_a_visible_error() {
        let warp = device(D3D_DRIVER_TYPE_WARP);
        let e = Encoder::new(&warp, &EncoderOptions::new(1280, 720, 60))
            .err()
            .expect("WARP has no hardware encoder");
        assert_eq!(
            e,
            EncoderError::NoEncoder(mdcap_model::recording::Codec::H264)
        );
        assert!(e.to_string().contains("No hardware H.264"));
    }

    #[test]
    #[ignore = "requires a hardware H.264 MFT, FFmpeg and FFprobe"]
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
        let source = picture(&dev, w, h, 0);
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
            // SAFETY: Both textures have the same dimensions and format on this device.
            unsafe { enc.context.CopyResource(&source, &pictures[n]) };
            let r = enc
                .submit(&source, times[n], forced.contains(&n), &mut out)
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
            assert!(has_nal(&f.data, 7), "key {n} lacks its SPS");
            let latency = arrived[n].unwrap() - sent_at[n];
            println!(
                "forced key at picture {n}: out {:.2} ms after submit",
                latency.as_secs_f64() * 1e3
            );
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
                colour: Some(Colour::desktop_sdr()),
                ..Default::default()
            },
        };
        // Through the recorder's sink: it applies the in-place edits a batch can carry
        // (durations, and the retirement of the H.264 colour box).
        let mut mux = FragmentWriter::new(format, None, Cutting::After(10_000_000))
            .unwrap()
            .with_colour_edits();
        let part = scratch("fragmented.part");
        let _ = std::fs::remove_file(&part);
        let mut sink = FragmentFile::create(&part).unwrap();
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
            sink.write_batch(FragmentBatch::take(&mut mux, bytes))
                .unwrap();
        }
        // The file as a kill would leave it: the complete fragments before finalization.
        let prefix = std::fs::read(&part).unwrap();
        let tail = mux.finish(Some(times[count - 1] + 166_667));
        sink.write_batch(FragmentBatch::take(&mut mux, tail))
            .unwrap();
        drop(sink);
        let fragmented = std::fs::read(&part).unwrap();
        let rewrite = mdcap_mux::movie::progressive(mux.movie()).unwrap();
        let finished = rewrite.assemble(&fragmented).unwrap();
        let (pk, pf) = (scratch("prefix.mp4"), scratch("finished.mp4"));
        std::fs::write(&pk, &prefix).unwrap();
        std::fs::write(&pf, &finished).unwrap();

        let info = stream_info(&pf);
        println!("finished stream:\n{info}");
        for field in [
            "profile=High",
            "width=1280",
            "height=720",
            "has_b_frames=0",
            "pix_fmt=yuv420p",
        ] {
            assert!(
                info.lines().any(|line| line == field),
                "expected {field} in:\n{info}"
            );
        }
        let level: u32 = info
            .lines()
            .find_map(|line| line.strip_prefix("level="))
            .unwrap()
            .parse()
            .unwrap();
        assert!(level >= enc.level());
        assert_vui_colour(&info);
        // Log the encoder's original VUI. The recorder normalizes it when muxing.
        let raw = scratch("stream.h264");
        std::fs::write(
            &raw,
            out.iter()
                .flat_map(|f| f.data.iter().copied())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let vui = stream_info(&raw);
        println!("H.264 elementary stream:\n{vui}");
        assert_eq!(checked_decoded_frames(&pf, w as usize), count);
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

        let kept = checked_decoded_frames(&pk, w as usize);
        println!("fragment prefix decodes {kept} of {count} pictures");
        assert!(kept > 0 && kept < count);
        assert!(
            keys.contains(&kept),
            "fragment prefix should end before a key"
        );
        assert_eq!(packets(&pk).len(), kept);
    }
}
