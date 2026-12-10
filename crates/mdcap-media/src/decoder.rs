//! H.264 access units in, display-ordered NV12 samples out. All COM calls from the
//! client run on the preview worker. Asynchronous transforms wake the worker on events.

mod pixels;

use std::{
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
    core::{AgileReference, Error, IUnknown, Interface, Ref, Result, implement},
};

pub use pixels::{Crop, Picture};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    HardwareMft,
    Dxva,
    Software,
}

struct MediaFoundation;

impl MediaFoundation {
    fn start() -> Result<Self> {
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
        }
    }

    fn next(&self, current: &impl Fn() -> bool) -> Result<u32> {
        // SAFETY: Each BeginGetEvent has one callback. EndGetEvent consumes that result.
        unsafe {
            self.source
                .BeginGetEvent(&self.callback, None::<&IUnknown>)?
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while current() {
            match self.results.try_recv() {
                Ok(result) => {
                    let result = result?.resolve()?;
                    // SAFETY: This result belongs to this event generator.
                    let event = unsafe { self.source.EndGetEvent(&result)? };
                    unsafe { event.GetStatus()?.ok()? };
                    return unsafe { event.GetType() };
                }
                Err(TryRecvError::Empty) if Instant::now() < deadline => {
                    thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
                }
                Err(_) => return Err(Error::new(E_FAIL, "H.264 decoder stopped responding")),
            }
        }
        Err(Error::from_hresult(E_ABORT))
    }
}

/// One decoded picture still owned by Media Foundation, with its real presentation timestamp.
pub struct Decoded {
    pub pts: i64,
    sample: IMFSample,
    raster: (u32, u32),
    stride: usize,
}

pub struct Decoder {
    transform: IMFTransform,
    events: Option<Events>,
    backend: Backend,
    raster: (u32, u32),
    stride: usize,
    draining: bool,
    ended: bool,
    discontinuity: bool,
    _activation: Activation,
    _factory: Factory,
}

/// The decoder worker keeps one video device across seeks. Each run gets a fresh
/// transform so queued events and reference pictures cannot carry across a seek.
#[derive(Clone)]
pub struct Factory(Rc<Resources>);

struct Resources {
    hardware: Option<(IMFDXGIDeviceManager, IMFAttributes)>,
    _mf: MediaFoundation,
}

/// An access unit comprised of complete Annex B NAL units, in decode order.
pub struct Packet {
    pub annex_b: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub key: bool,
}

impl Factory {
    pub fn new() -> Result<Self> {
        let mf = MediaFoundation::start()?;
        Ok(Self(Rc::new(Resources {
            hardware: hardware_device().ok(),
            _mf: mf,
        })))
    }

    /// Opens the best available H.264 transform for one run from a clean point.
    /// `software_only` also makes it possible to retry after a driver error.
    pub fn open(&self, raster: (u32, u32), software_only: bool) -> Result<Decoder> {
        let input = input_type(raster)?;
        if !software_only && let Some((manager, adapter)) = &self.0.hardware {
            if let Ok(candidates) = enumerate(MFT_ENUM_FLAG_HARDWARE, Some(adapter))
                && let Ok(parts) = select(&input, &candidates, Some(manager))
            {
                return Ok(Decoder::start(parts, Backend::HardwareMft, self.clone()));
            }
            // The inbox H.264 decoder can expose DXVA on systems that register no
            // separate hardware transform. It manages its own software fallback.
            if let Ok(parts) = select(&input, &software_decoders()?, Some(manager)) {
                return Ok(Decoder::start(parts, Backend::Dxva, self.clone()));
            }
        }
        let parts = select(&input, &software_decoders()?, None)?;
        Ok(Decoder::start(parts, Backend::Software, self.clone()))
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
            draining: false,
            ended: false,
            discontinuity: true,
            _activation: parts.activation,
            _factory: factory,
        }
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    /// Reads one display-ordered frame or drains to the end of the input. The packet
    /// callback supplies exactly one sample when MF requests input. Cancellation makes
    /// this run unusable. The client wakes the worker when it changes generation.
    pub fn next(
        &mut self,
        mut input: impl FnMut(bool) -> io::Result<Option<Packet>>,
        current: impl Fn() -> bool,
    ) -> io::Result<Option<Decoded>> {
        while current() && !self.ended {
            if let Some(events) = &self.events {
                match MF_EVENT_TYPE(events.next(&current).map_err(io::Error::other)? as i32) {
                    NEED_INPUT if !self.draining => self.feed(&mut input)?,
                    HAVE_OUTPUT => {
                        if let Some(frame) = self.output().map_err(io::Error::other)? {
                            return Ok(Some(frame));
                        }
                    }
                    DRAIN_COMPLETE => self.ended = true,
                    _ => {}
                }
            } else {
                match self.output() {
                    Ok(Some(frame)) => return Ok(Some(frame)),
                    Ok(None) => {}
                    Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        if self.draining {
                            self.ended = true;
                        } else {
                            self.feed(&mut input)?;
                        }
                    }
                    Err(error) => return Err(io::Error::other(error)),
                }
            }
        }
        if current() {
            Ok(None)
        } else {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Decode cancelled",
            ))
        }
    }

    fn feed(
        &mut self,
        input: &mut impl FnMut(bool) -> io::Result<Option<Packet>>,
    ) -> io::Result<()> {
        let packet = input(self.discontinuity)?;
        self.feed_packet(packet).map_err(io::Error::other)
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

    fn output(&mut self) -> Result<Option<Decoded>> {
        // SAFETY: The ManuallyDrop fields own the references returned by ProcessOutput.
        unsafe {
            let info = self.transform.GetOutputStreamInfo(0)?;
            let mut buffer = MFT_OUTPUT_DATA_BUFFER::default();
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            if info.dwFlags & provides == 0 {
                let sample = MFCreateSample()?;
                let data =
                    MFCreateAlignedMemoryBuffer(info.cbSize, info.cbAlignment.saturating_sub(1))?;
                sample.AddBuffer(&data)?;
                buffer.pSample = ManuallyDrop::new(Some(sample));
            }
            let result = self
                .transform
                .ProcessOutput(0, std::slice::from_mut(&mut buffer), &mut 0);
            let sample = ManuallyDrop::take(&mut buffer.pSample);
            ManuallyDrop::drop(&mut buffer.pEvents);
            if result
                .as_ref()
                .is_err_and(|e| e.code() == MF_E_TRANSFORM_STREAM_CHANGE)
            {
                (self.raster, self.stride) = set_nv12(&self.transform)?;
                return Ok(None);
            }
            result?;
            if buffer.dwStatus & MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32
                == MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32
            {
                return Ok(None);
            }
            sample
                .map(|sample| {
                    Ok(Decoded {
                        pts: sample.GetSampleTime()?,
                        sample,
                        raster: self.raster,
                        stride: self.stride,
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
    }
}

impl Packet {
    fn into_sample(self, discontinuity: bool) -> Result<IMFSample> {
        let len =
            u32::try_from(self.annex_b.len()).map_err(|_| Error::from_hresult(E_INVALIDARG))?;
        // SAFETY: The locked buffer was allocated for exactly these bytes.
        unsafe {
            let buffer = MFCreateMemoryBuffer(len)?;
            let mut pointer = null_mut();
            buffer.Lock(&mut pointer, None, None)?;
            std::ptr::copy_nonoverlapping(self.annex_b.as_ptr(), pointer, len as usize);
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
}

fn select(
    input: &IMFMediaType,
    candidates: &[IMFActivate],
    manager: Option<&IMFDXGIDeviceManager>,
) -> Result<Configured> {
    let mut error = Error::new(
        MF_E_TOPO_CODEC_NOT_FOUND,
        "No Media Foundation H.264 decoder is installed",
    );
    for candidate in candidates {
        match configure(input, Activation(candidate.clone()), manager) {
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
                    "H.264 decoder does not accept a D3D11 device",
                ));
            }
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
        }
        transform.SetInputType(0, input, 0)?;
        let (raster, stride) = set_nv12(&transform)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(Configured {
            transform,
            activation,
            events,
            raster,
            stride,
        })
    }
}

fn input_type((width, height): (u32, u32)) -> Result<IMFMediaType> {
    // SAFETY: These attributes describe the new compressed media type.
    unsafe {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        ty.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(width) << 32) | u64::from(height),
        )?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        Ok(ty)
    }
}

fn set_nv12(transform: &IMFTransform) -> Result<((u32, u32), usize)> {
    // SAFETY: Only the worker changes the transform's output type.
    unsafe {
        for index in 0.. {
            let ty = transform.GetOutputAvailableType(0, index)?;
            if ty.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                continue;
            }
            let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((size >> 32) as u32, size as u32);
            let stride = ty
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .unwrap_or(w.next_multiple_of(2));
            transform.SetOutputType(0, &ty, 0)?;
            return Ok(((w, h), stride as usize));
        }
        unreachable!()
    }
}

fn enumerate(flags: MFT_ENUM_FLAG, attrs: Option<&IMFAttributes>) -> Result<Vec<IMFActivate>> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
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

fn software_decoders() -> Result<Vec<IMFActivate>> {
    enumerate(MFT_ENUM_FLAG_SYNCMFT, None)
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
        let input = input_type((160, 90)).unwrap();
        let error = select(&input, &[], None).err().expect("empty enumeration");
        assert_eq!(error.code(), MF_E_TOPO_CODEC_NOT_FOUND);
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
