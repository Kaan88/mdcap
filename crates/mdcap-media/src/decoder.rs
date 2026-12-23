//! H.264, HEVC or AV1 access units in, display-ordered NV12 (or P010 for HDR10) samples out. All COM calls from the
//! client run on the preview worker. Asynchronous transforms wake the worker on events.

mod pixels;

use std::{
    cell::{Cell, RefCell},
    io,
    mem::ManuallyDrop,
    ptr::null_mut,
    rc::Rc,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread::{self, Thread},
    time::{Duration, Instant},
};
use windows::Win32::Media::MediaFoundation::{
    METransformDrainComplete as DRAIN_COMPLETE, METransformHaveOutput as HAVE_OUTPUT,
    METransformNeedInput as NEED_INPUT,
};
use windows::{
    Win32::{
        Foundation::{E_ABORT, E_FAIL, E_INVALIDARG, E_NOTIMPL},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::{
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11CreateDevice, ID3D11Device, ID3D11Multithread, ID3D11Texture2D,
            },
            Dxgi::IDXGIDevice,
        },
        Media::MediaFoundation::*,
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    },
    core::{AgileReference, Error, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement},
};

use mdcap_model::recording::Codec;

pub use pixels::{Converter, Crop, PictureError, PicturePath};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    HardwareMft,
    Dxva,
    Software,
}

pub(crate) struct MediaFoundation;

impl MediaFoundation {
    pub(crate) fn start() -> Result<Self> {
        // SAFETY: Called on the worker and balanced on this same thread.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                CoUninitialize();
                return Err(error);
            }
        }
        Ok(Self)
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        // SAFETY: Balances start, after all transform interfaces have been released.
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

struct Activation(IMFActivate);

impl Drop for Activation {
    fn drop(&mut self) {
        // SAFETY: This worker owns the activated transform.
        unsafe {
            let _ = self.0.ShutdownObject();
        }
    }
}

#[implement(IMFAsyncCallback)]
struct EventCallback {
    sender: Sender<Result<AgileReference<IMFAsyncResult>>>,
    worker: Thread,
}

impl IMFAsyncCallback_Impl for EventCallback_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn Invoke(&self, result: Ref<IMFAsyncResult>) -> Result<()> {
        let _ = self.sender.send(result.ok().and_then(AgileReference::new));
        self.worker.unpark();
        Ok(())
    }
}

struct Events {
    source: IMFMediaEventGenerator,
    callback: IMFAsyncCallback,
    results: Receiver<Result<AgileReference<IMFAsyncResult>>>,
    pending: bool,
}

impl Events {
    fn new(source: IMFMediaEventGenerator) -> Self {
        let (sender, results) = mpsc::channel();
        let callback = EventCallback {
            sender,
            worker: thread::current(),
        }
        .into();
        Self {
            source,
            callback,
            results,
            pending: false,
        }
    }

    fn next(&mut self, current: &impl Fn() -> bool) -> Result<IMFMediaEvent> {
        // SAFETY: Each BeginGetEvent has one callback. EndGetEvent consumes that result.
        if !self.pending {
            unsafe {
                self.source
                    .BeginGetEvent(&self.callback, None::<&IUnknown>)?
            };
            self.pending = true;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while current() {
            match self.results.try_recv() {
                Ok(result) => {
                    self.pending = false;
                    let result = result?.resolve()?;
                    // SAFETY: This result belongs to this event generator.
                    return unsafe { self.source.EndGetEvent(&result) };
                }
                Err(TryRecvError::Empty) if Instant::now() < deadline => {
                    thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
                }
                Err(_) => return Err(Error::new(E_FAIL, "The video decoder stopped responding")),
            }
        }
        Err(Error::from_hresult(E_ABORT))
    }

    fn discard_flushed(&mut self, current: &impl Fn() -> bool) -> Result<()> {
        // SAFETY: The transform has flushed and has not begun the new stream. A
        // barrier distinguishes queued old events when a callback already owns one.
        unsafe {
            if self.pending {
                const BARRIER: GUID = GUID::from_u128(0x3743f50b_e80b_4d00_a49f_e2498bfb8474);
                self.source.QueueEvent(
                    MEUnknown.0 as u32,
                    &BARRIER,
                    HRESULT(0),
                    &Default::default(),
                )?;
                loop {
                    if self.next(current)?.GetExtendedType()? == BARRIER {
                        return Ok(());
                    }
                }
            }
            loop {
                match self.source.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(_) => {}
                    Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
        }
    }
}

/// One decoded picture still owned by Media Foundation, with its real presentation timestamp.
#[derive(Clone)]
pub struct Decoded {
    pub pts: i64,
    sample: Rc<OutputSample>,
    raster: (u32, u32),
    stride: usize,
    hdr10: bool,
}

type OutputSpare = Rc<RefCell<Option<IMFSample>>>;

struct OutputSample {
    sample: IMFSample,
    spare: Option<OutputSpare>,
}

impl Drop for OutputSample {
    fn drop(&mut self) {
        if let Some(spare) = &self.spare {
            spare
                .borrow_mut()
                .get_or_insert_with(|| self.sample.clone());
        }
    }
}

pub struct Decoder {
    transform: IMFTransform,
    events: Option<Events>,
    backend: Backend,
    raster: (u32, u32),
    stride: usize,
    hdr10: bool,
    draining: bool,
    ended: bool,
    discontinuity: bool,
    output_spare: OutputSpare,
    _activation: Activation,
    _factory: Factory,
}

/// One decoder worker's device and cached Media Foundation activations.
#[derive(Clone)]
pub struct Factory(Rc<Resources>);

/// What a decoder is opened for: the codec, and whether it is the recorder's HDR10 (ten bits,
/// PQ and BT.2020), whose pictures only the video processor converts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
    pub codec: Codec,
    pub hdr10: bool,
}

impl Stream {
    pub const H264: Self = Self {
        codec: Codec::H264,
        hdr10: false,
    };
}

struct Resources {
    stream: Stream,
    hardware: Option<(IMFDXGIDeviceManager, Vec<IMFActivate>)>,
    software: Result<Vec<IMFActivate>>,
    in_use: Cell<bool>,
    _mf: MediaFoundation,
}

#[derive(Debug)]
pub enum DecodeError {
    Input(io::Error),
    Transform(Error),
    Cancelled,
}

impl DecodeError {
    fn from_transform(error: Error) -> Self {
        if matches!(
            error.code(),
            MF_E_INVALID_STREAM_DATA | MF_E_INVALID_FILE_FORMAT
        ) {
            Self::Input(io::Error::new(io::ErrorKind::InvalidData, error))
        } else {
            Self::Transform(error)
        }
    }
}

/// An access unit in decode order: whole Annex B NAL units, or an AV1 sample's OBUs.
pub struct Packet {
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub key: bool,
}

impl Factory {
    /// The decoders of one codec. H.264's come with Windows; those of HEVC and AV1 are
    /// extensions the user may not have, and then `open` fails with
    /// `MF_E_TOPO_CODEC_NOT_FOUND` (see [`playback_capability`]).
    pub fn new(stream: Stream) -> Result<Self> {
        let mf = MediaFoundation::start()?;
        let subtype = crate::encoder::subtype(stream.codec);
        Ok(Self(Rc::new(Resources {
            stream,
            hardware: hardware_device().ok().map(|(manager, adapter)| {
                let candidates =
                    enumerate(subtype, MFT_ENUM_FLAG_HARDWARE, Some(&adapter)).unwrap_or_default();
                (manager, candidates)
            }),
            software: software_decoders(stream.codec),
            in_use: Cell::new(false),
            _mf: mf,
        })))
    }

    /// Opens the best available transform for one run from a clean point.
    /// A specific backend can be selected for testing or recovery.
    pub fn open(&self, raster: (u32, u32), backend: Option<Backend>) -> Result<Decoder> {
        if self.0.in_use.get() {
            return Err(Error::new(
                MF_E_INVALIDREQUEST,
                "Decoder factory already has an active transform",
            ));
        }
        let input = input_type(raster, crate::encoder::subtype(self.0.stream.codec))?;
        let decoder = if let Some(backend) = backend {
            self.open_backend(&input, backend)
        } else {
            let gpu = self
                .open_backend(&input, Backend::Dxva)
                .or_else(|_| self.open_backend(&input, Backend::HardwareMft));
            if self.0.stream.hdr10 {
                gpu
            } else {
                gpu.or_else(|_| self.open_backend(&input, Backend::Software))
            }
        }?;
        self.0.in_use.set(true);
        Ok(decoder)
    }

    pub fn has_hardware_mft(&self) -> bool {
        self.0
            .hardware
            .as_ref()
            .is_some_and(|(_, candidates)| !candidates.is_empty())
    }

    fn open_backend(&self, input: &IMFMediaType, backend: Backend) -> Result<Decoder> {
        let unavailable = || Error::from_hresult(MF_E_TOPO_CODEC_NOT_FOUND);
        let software = || self.0.software.as_deref().map_err(Clone::clone);
        let (candidates, manager) = match backend {
            Backend::HardwareMft => {
                let (manager, candidates) = self.0.hardware.as_ref().ok_or_else(unavailable)?;
                (candidates.as_slice(), Some(manager))
            }
            Backend::Dxva => {
                let (manager, _) = self.0.hardware.as_ref().ok_or_else(unavailable)?;
                (software()?, Some(manager))
            }
            // Ten-bit pictures in memory have no converter here.
            Backend::Software if self.0.stream.hdr10 => return Err(unavailable()),
            Backend::Software => (software()?, None),
        };
        let parts = select(input, candidates, manager, self.0.stream.hdr10)?;
        Ok(Decoder::start(parts, backend, self.clone()))
    }
}

impl Decoder {
    fn start(parts: Configured, backend: Backend, factory: Factory) -> Self {
        Self {
            transform: parts.transform,
            events: parts.events,
            backend,
            raster: parts.raster,
            stride: parts.stride,
            hdr10: parts.hdr10,
            draining: false,
            ended: false,
            discontinuity: true,
            output_spare: OutputSpare::default(),
            _activation: parts.activation,
            _factory: factory,
        }
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    pub fn reset(&mut self, current: impl Fn() -> bool) -> Result<()> {
        if !current() {
            return Err(Error::from_hresult(E_ABORT));
        }
        // SAFETY: This worker owns the transform. Media types and the device remain set.
        unsafe {
            if !self.draining {
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
                self.draining = true;
            }
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            if let Some(events) = &mut self.events {
                events.discard_flushed(&current)?;
            }
            if !current() {
                return Err(Error::from_hresult(E_ABORT));
            }
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        self.draining = false;
        self.ended = false;
        self.discontinuity = true;
        Ok(())
    }

    /// Reads one display-ordered frame or drains to the end of the input. The packet
    /// callback supplies exactly one sample when MF requests input. Reset the stream
    /// after cancellation. The client wakes the worker when it changes generation.
    pub fn next(
        &mut self,
        mut input: impl FnMut(bool) -> io::Result<Option<Packet>>,
        current: impl Fn() -> bool,
    ) -> std::result::Result<Option<Decoded>, DecodeError> {
        while current() && !self.ended {
            if let Some(events) = &mut self.events {
                let event = events.next(&current).map_err(|error| {
                    if current() {
                        DecodeError::from_transform(error)
                    } else {
                        DecodeError::Cancelled
                    }
                })?;
                // SAFETY: The event lives through these read-only queries.
                let kind = unsafe {
                    event
                        .GetStatus()
                        .and_then(|status| status.ok())
                        .map_err(DecodeError::from_transform)?;
                    event.GetType().map_err(DecodeError::from_transform)?
                };
                match MF_EVENT_TYPE(kind as i32) {
                    NEED_INPUT if !self.draining => self.feed(&mut input)?,
                    HAVE_OUTPUT => {
                        if let Some(frame) =
                            self.output(&current).map_err(DecodeError::from_transform)?
                        {
                            return Ok(Some(frame));
                        }
                    }
                    DRAIN_COMPLETE if self.draining => self.ended = true,
                    _ => {}
                }
            } else {
                match self.output(&current) {
                    Ok(Some(frame)) => return Ok(Some(frame)),
                    Ok(None) => {}
                    Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        if self.draining {
                            self.ended = true;
                        } else {
                            self.feed(&mut input)?;
                        }
                    }
                    Err(error) => return Err(DecodeError::from_transform(error)),
                }
            }
        }
        if current() {
            Ok(None)
        } else {
            Err(DecodeError::Cancelled)
        }
    }

    fn feed(
        &mut self,
        input: &mut impl FnMut(bool) -> io::Result<Option<Packet>>,
    ) -> std::result::Result<(), DecodeError> {
        let packet = input(self.discontinuity).map_err(DecodeError::Input)?;
        self.feed_packet(packet)
            .map_err(DecodeError::from_transform)
    }

    fn feed_packet(&mut self, packet: Option<Packet>) -> Result<()> {
        // SAFETY: Stream 0, with synchronously requested input or an async input credit.
        unsafe {
            if let Some(packet) = packet {
                let sample = packet.into_sample(self.discontinuity)?;
                self.transform.ProcessInput(0, &sample, 0)?;
                self.discontinuity = false;
            } else {
                self.transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
                self.transform
                    .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
                self.draining = true;
            }
        }
        Ok(())
    }

    fn output(&mut self, current: &impl Fn() -> bool) -> Result<Option<Decoded>> {
        for _ in 0..4 {
            if !current() {
                return Err(Error::from_hresult(E_ABORT));
            }
            match self.output_once() {
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // Retry the output that signaled the change, including when the
                    // async transform has issued only one HaveOutput notification.
                    (self.raster, self.stride) = set_output(&self.transform, self.hdr10)?;
                    self.output_spare = OutputSpare::default();
                }
                result => return result,
            }
        }
        Err(Error::new(
            MF_E_TRANSFORM_STREAM_CHANGE,
            "Repeated video decoder output format changes",
        ))
    }

    fn output_once(&self) -> Result<Option<Decoded>> {
        // SAFETY: The ManuallyDrop fields own the references returned by ProcessOutput.
        unsafe {
            let info = self.transform.GetOutputStreamInfo(0)?;
            let mut buffer = MFT_OUTPUT_DATA_BUFFER::default();
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let supplies_output = info.dwFlags & provides == 0;
            if supplies_output {
                // Reuse the sample handed back by the last consumer when it still fits
                // this stream; its buffer is kept attached, only emptied. The MFT sets
                // the length when it writes.
                let spare = self.output_spare.borrow_mut().take();
                let mut reused = None;
                if let Some(sample) = spare
                    && let Ok(buffer) = sample.GetBufferByIndex(0)
                    && let Ok(max) = buffer.GetMaxLength()
                    && max >= info.cbSize
                    && buffer.SetCurrentLength(0).is_ok()
                {
                    reused = Some(sample);
                }
                let sample = match reused {
                    Some(sample) => sample,
                    None => {
                        let sample = MFCreateSample()?;
                        let data = MFCreateAlignedMemoryBuffer(
                            info.cbSize,
                            info.cbAlignment.saturating_sub(1),
                        )?;
                        sample.AddBuffer(&data)?;
                        sample
                    }
                };
                buffer.pSample = ManuallyDrop::new(Some(sample));
            }
            let result = self
                .transform
                .ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut 0);
            let sample = ManuallyDrop::take(&mut buffer.pSample);
            ManuallyDrop::drop(&mut buffer.pEvents);
            let sample = sample.map(|sample| OutputSample {
                sample,
                spare: supplies_output.then(|| self.output_spare.clone()),
            });
            result?;
            if buffer.dwStatus & MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32
                == MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32
            {
                return Ok(None);
            }
            sample
                .map(|sample| {
                    Ok(Decoded {
                        pts: sample.sample.GetSampleTime()?,
                        sample: Rc::new(sample),
                        raster: self.raster,
                        stride: self.stride,
                        hdr10: self.hdr10,
                    })
                })
                .transpose()
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: These commands terminate this worker's run, including on cancellation.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
        self._factory.0.in_use.set(false);
    }
}

impl Packet {
    fn into_sample(self, discontinuity: bool) -> Result<IMFSample> {
        let len = u32::try_from(self.data.len()).map_err(|_| Error::from_hresult(E_INVALIDARG))?;
        // SAFETY: The locked buffer was allocated for exactly these bytes.
        unsafe {
            let buffer = MFCreateMemoryBuffer(len)?;
            let mut pointer = null_mut();
            buffer.Lock(&mut pointer, None, None)?;
            std::ptr::copy_nonoverlapping(self.data.as_ptr(), pointer, len as usize);
            buffer.Unlock()?;
            buffer.SetCurrentLength(len)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.pts)?;
            sample.SetSampleDuration(self.duration)?;
            sample.SetUINT64(&MFSampleExtension_DecodeTimestamp, self.dts as u64)?;
            if self.key {
                sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            if discontinuity {
                sample.SetUINT32(&MFSampleExtension_Discontinuity, 1)?;
            }
            Ok(sample)
        }
    }
}

struct Configured {
    transform: IMFTransform,
    activation: Activation,
    events: Option<Events>,
    raster: (u32, u32),
    stride: usize,
    hdr10: bool,
}

fn select(
    input: &IMFMediaType,
    candidates: &[IMFActivate],
    manager: Option<&IMFDXGIDeviceManager>,
    hdr10: bool,
) -> Result<Configured> {
    let mut error = Error::new(
        MF_E_TOPO_CODEC_NOT_FOUND,
        "No Media Foundation decoder for this video is installed",
    );
    for candidate in candidates {
        match configure(input, Activation(candidate.clone()), manager, hdr10) {
            Ok(configured) => return Ok(configured),
            Err(e) => error = e,
        }
    }
    Err(error)
}

fn configure(
    input: &IMFMediaType,
    activation: Activation,
    manager: Option<&IMFDXGIDeviceManager>,
    hdr10: bool,
) -> Result<Configured> {
    // SAFETY: This worker owns the transform and its types.
    unsafe {
        let transform: IMFTransform = activation.0.ActivateObject()?;
        let attrs = transform.GetAttributes()?;
        let events = if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            Some(Events::new(transform.cast()?))
        } else {
            None
        };
        if let Some(manager) = manager {
            if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                return Err(Error::new(
                    E_FAIL,
                    "The video decoder does not accept a D3D11 device",
                ));
            }
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
        }
        transform.SetInputType(0, input, 0)?;
        let (raster, stride) = set_output(&transform, hdr10)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Configured {
            transform,
            activation,
            events,
            raster,
            stride,
            hdr10,
        })
    }
}

fn input_type((width, height): (u32, u32), subtype: GUID) -> Result<IMFMediaType> {
    // SAFETY: These attributes describe the new compressed media type.
    unsafe {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        ty.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(width) << 32) | u64::from(height),
        )?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        Ok(ty)
    }
}

/// Takes the transform's NV12 output, or P010 for HDR10.
fn set_output(transform: &IMFTransform, hdr10: bool) -> Result<((u32, u32), usize)> {
    let wanted = if hdr10 {
        MFVideoFormat_P010
    } else {
        MFVideoFormat_NV12
    };
    // SAFETY: Only the worker changes the transform's output type.
    unsafe {
        for index in 0..u32::MAX {
            let ty = transform.GetOutputAvailableType(0, index)?;
            if ty.GetGUID(&MF_MT_SUBTYPE)? != wanted {
                continue;
            }
            let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((size >> 32) as u32, size as u32);
            let stride = ty
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .unwrap_or(w.next_multiple_of(2) << u32::from(hdr10));
            transform.SetOutputType(0, &ty, 0)?;
            return Ok(((w, h), stride as usize));
        }
        Err(Error::new(
            MF_E_NO_MORE_TYPES,
            "The video decoder does not offer the output format",
        ))
    }
}

fn enumerate(
    subtype: GUID,
    flags: MFT_ENUM_FLAG,
    attrs: Option<&IMFAttributes>,
) -> Result<Vec<IMFActivate>> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let (mut array, mut count) = (null_mut(), 0);
    // SAFETY: MF owns each entry until returned; take each reference and free the array once.
    unsafe {
        MFTEnum2(
            MFT_CATEGORY_VIDEO_DECODER,
            flags | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            attrs,
            &mut array,
            &mut count,
        )?;
        let mut found = Vec::new();
        if !array.is_null() {
            for i in 0..count as usize {
                found.extend((*array.add(i)).take());
            }
            CoTaskMemFree(Some(array.cast()));
        }
        Ok(found)
    }
}

/// Capability of the Media Foundation decoder registrations visible to this user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackCapability {
    Available,
    /// No decoder is registered; Windows offers one as this extension.
    ExtensionRequired {
        extension: &'static str,
    },
    DecoderUnavailable,
    ActivationFailed {
        code: HRESULT,
    },
}

/// Checks if Media Foundation can activate a decoder for the MP4's video entry.
/// Use on an MTA worker after the application's Media Feature Pack check. A specific
/// stream still needs to negotiate its profile and output format when opened.
pub fn playback_capability(codec: Codec) -> Result<PlaybackCapability> {
    let _mf = MediaFoundation::start()?;
    let subtypes: &[_] = if codec == Codec::Hevc {
        &[MFVideoFormat_HEVC, MFVideoFormat_HEVC_ES]
    } else {
        &[crate::encoder::subtype(codec)]
    };
    let flags = MFT_ENUM_FLAG_SYNCMFT
        | MFT_ENUM_FLAG_ASYNCMFT
        | MFT_ENUM_FLAG_HARDWARE
        | MFT_ENUM_FLAG_FIELDOFUSE;
    let mut first_error = None;
    for &subtype in subtypes {
        for candidate in enumerate(subtype, flags, None)? {
            let activation = Activation(candidate);
            // SAFETY: The temporary transform is released before activation shuts down.
            match unsafe { activation.0.ActivateObject::<IMFTransform>() } {
                Ok(_) => return Ok(PlaybackCapability::Available),
                Err(error) => {
                    first_error.get_or_insert(error.code());
                }
            }
        }
    }
    if let Some(code) = first_error {
        return Ok(PlaybackCapability::ActivationFailed { code });
    }
    let extension = match codec {
        Codec::Av1 => "AV1 Video Extension",
        Codec::Hevc => "HEVC Video Extensions",
        Codec::H264 => return Ok(PlaybackCapability::DecoderUnavailable),
    };
    Ok(PlaybackCapability::ExtensionRequired { extension })
}

/// The decoders that take a D3D11 device or work in memory. The extensions' transforms may be
/// asynchronous or registered for use after an unlock, so the search is as wide as
/// [`playback_capability`]'s; H.264 keeps the search it always had.
fn software_decoders(codec: Codec) -> Result<Vec<IMFActivate>> {
    let flags = if codec == Codec::H264 {
        MFT_ENUM_FLAG_SYNCMFT
    } else {
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_FIELDOFUSE
    };
    enumerate(crate::encoder::subtype(codec), flags, None)
}

fn hardware_device() -> Result<(IMFDXGIDeviceManager, IMFAttributes)> {
    // SAFETY: A private video device, with multithread protection for MF's decoder threads.
    unsafe {
        let mut device = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device: ID3D11Device = device.ok_or_else(|| Error::from_hresult(E_FAIL))?;
        let protection: ID3D11Multithread = device.cast()?;
        let _ = protection.SetMultithreadProtected(true);
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.ok_or_else(|| Error::from_hresult(E_FAIL))?;
        manager.ResetDevice(&device, token)?;

        let adapter = device.cast::<IDXGIDevice>()?.GetAdapter()?;
        let luid = adapter.GetDesc()?.AdapterLuid;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or_else(|| Error::from_hresult(E_FAIL))?;
        let luid = [luid.LowPart.to_ne_bytes(), luid.HighPart.to_ne_bytes()].concat();
        attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid)?;
        Ok((manager, attrs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_transform_returns_codec_not_found() {
        let _mf = MediaFoundation::start().unwrap();
        let input = input_type((160, 90), MFVideoFormat_H264).unwrap();
        let error = select(&input, &[], None, false)
            .err()
            .expect("empty enumeration");
        assert_eq!(error.code(), MF_E_TOPO_CODEC_NOT_FOUND);
    }

    #[test]
    fn invalid_stream_data_is_an_input_error() {
        let error = DecodeError::from_transform(Error::from_hresult(MF_E_INVALID_STREAM_DATA));
        assert!(
            matches!(error, DecodeError::Input(error) if error.kind() == io::ErrorKind::InvalidData)
        );
        assert!(matches!(
            DecodeError::from_transform(Error::from_hresult(E_FAIL)),
            DecodeError::Transform(_)
        ));
    }

    #[test]
    fn unsolicited_abort_is_a_transform_error() {
        assert!(matches!(
            DecodeError::from_transform(Error::from_hresult(E_ABORT)),
            DecodeError::Transform(error) if error.code() == E_ABORT
        ));
    }

    #[test]
    fn media_foundation_callback_delivers_an_async_result_to_the_worker() {
        let _mf = MediaFoundation::start().unwrap();
        let (sender, results) = mpsc::channel();
        let callback: IMFAsyncCallback = EventCallback {
            sender,
            worker: thread::current(),
        }
        .into();
        // SAFETY: MF holds the callback while dispatching this result on its work queue.
        unsafe {
            let result =
                MFCreateAsyncResult(None::<&IUnknown>, &callback, None::<&IUnknown>).unwrap();
            MFInvokeCallback(&result).unwrap();
            let delivered = results
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .resolve()
                .unwrap();
            delivered.GetStatus().unwrap();
        }
    }
}
