use crate::{at, fail, gpu::Gpu, inventory, stats::Stats, Config, ControlStage};
use std::{
    collections::HashMap,
    mem::ManuallyDrop,
    path::Path,
    time::{Duration, Instant},
};
use windows::core::*;
use windows::Win32::{Media::MediaFoundation::*, System::Variant::VARIANT};

pub unsafe fn video_type(c: &Config, subtype: GUID) -> Result<IMFMediaType> {
    let ty = MFCreateMediaType()?;
    ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    ty.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
    ty.SetUINT64(
        &MF_MT_FRAME_SIZE,
        ((c.size.0 as u64) << 32) | c.size.1 as u64,
    )?;
    ty.SetUINT64(&MF_MT_FRAME_RATE, ((c.fps as u64) << 32) | 1)?;
    ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    Ok(ty)
}

unsafe fn control(api: &ICodecAPI, key: &GUID, name: &str, value: VARIANT) -> Result<()> {
    let r = api.SetValue(key, &value);
    let back = api.GetValue(key).ok().and_then(|v| u32::try_from(&v).ok());
    println!("control {name} set={r:?} readback={back:?}");
    at(r, name)
}

unsafe fn latency_controls(api: &ICodecAPI, c: &Config, stage: ControlStage) -> Result<()> {
    if c.probe_controls.unwrap_or(ControlStage::BeforeOutput) != stage {
        return Ok(());
    }
    let key = &CODECAPI_AVEncMPVDefaultBPictureCount;
    if c.probe_controls.is_some() {
        let supported = (api.vtable().IsSupported)(api.as_raw(), key);
        let modifiable = api.IsModifiable(key);
        let (mut min, mut max, mut step) =
            (VARIANT::default(), VARIANT::default(), VARIANT::default());
        let range = api.GetParameterRange(key, &mut min, &mut max, &mut step);
        let values = range
            .as_ref()
            .ok()
            .map(|_| [&min, &max, &step].map(|v| u32::try_from(v).ok()));
        println!(
            "B-picture probe stage={stage:?} h264_profile={} supported={supported:?} modifiable={modifiable:?} range={range:?} values={values:?}",
            c.h264_profile,
        );
    }
    let low_latency = control(
        api,
        &CODECAPI_AVLowLatencyMode,
        "low latency",
        c.low_latency.into(),
    );
    let _ = control(api, key, "B pictures 0", 0u32.into());
    if c.probe_controls.is_some() {
        // A rejected setter remains visible in the probe log. Its output is still measured.
        Ok(())
    } else {
        low_latency
    }
}

#[derive(Default)]
struct TimestampProbe {
    previous_pts: Option<i64>,
    explicit_dts: u64,
    mismatches: u64,
    nonincreasing_pts: u64,
    unmatched_pts: u64,
}

pub struct Encoder {
    mft: IMFTransform,
    act: IMFActivate,
    events: IMFMediaEventGenerator,
    pub input: IMFMediaType,
    credits: u32,
    waiting: std::collections::VecDeque<(IMFSample, i64, Instant)>,
    pub flight: HashMap<i64, Instant>,
    pub submitted: u64,
    pub encoded: u64,
    pub drained: bool,
    probe: Option<TimestampProbe>,
    keys: Option<crate::key_probe::Keys>,
}
impl Encoder {
    pub unsafe fn new(c: &Config, g: &Gpu) -> Result<Self> {
        let act = inventory::encoders(c.codec())?
            .into_iter()
            .next()
            .ok_or_else(|| fail("no hardware MFT"))?;
        let mft: IMFTransform = act.ActivateObject()?;
        let attrs = mft.GetAttributes()?;
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        at(
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, g.manager.as_raw() as usize),
            "attach D3D manager",
        )?;
        let api: ICodecAPI = mft.cast()?;
        control(
            &api,
            &CODECAPI_AVEncCommonRateControlMode,
            "quality mode",
            3u32.into(),
        )?;
        control(
            &api,
            &CODECAPI_AVEncCommonQuality,
            "quality 70",
            70u32.into(),
        )?;
        control(
            &api,
            &CODECAPI_AVEncCommonMaxBitRate,
            "ceiling 32 Mbit/s",
            32_000_000u32.into(),
        )?;
        latency_controls(&api, c, ControlStage::BeforeOutput)?;
        let gop = if c.force_keys {
            c.fps.saturating_mul(10)
        } else {
            c.fps
        };
        control(&api, &CODECAPI_AVEncMPVGOPSize, "GOP frames", gop.into())?;
        let out = video_type(c, c.codec())?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, 16_000_000)?;
        if c.codec() == MFVideoFormat_H264 {
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, c.h264_profile)?;
            if let Some(level) = c.level {
                out.SetUINT32(&MF_MT_MPEG2_LEVEL, level)?;
            }
        }
        at(mft.SetOutputType(0, &out, 0), "MFT SetOutputType")?;
        latency_controls(&api, c, ControlStage::AfterOutput)?;
        let input = video_type(c, MFVideoFormat_NV12)?;
        at(mft.SetInputType(0, &input, 0), "MFT SetInputType NV12")?;
        latency_controls(&api, c, ControlStage::AfterInput)?;
        if c.probe_controls.is_some() {
            for (key, name) in [
                (CODECAPI_AVEncMPVDefaultBPictureCount, "B-picture count"),
                (CODECAPI_AVLowLatencyMode, "low latency"),
            ] {
                println!(
                    "negotiated {name}={:?}",
                    api.GetValue(&key).and_then(|v| u32::try_from(&v))
                );
            }
        }
        let events = mft.cast()?;
        Ok(Self {
            mft,
            act,
            events,
            input,
            credits: 0,
            waiting: Default::default(),
            flight: HashMap::new(),
            submitted: 0,
            encoded: 0,
            drained: false,
            probe: c.probe_controls.map(|_| TimestampProbe::default()),
            keys: c.force_keys.then(|| crate::key_probe::Keys::new(api, gop)),
        })
    }
    pub unsafe fn start(&self) -> Result<()> {
        self.mft
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        self.mft
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
    }
    pub fn ready(&self) -> bool {
        self.credits > 0
    }
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }
    pub unsafe fn enqueue(&mut self, sample: IMFSample, pts: i64, stats: &mut Stats) -> Result<()> {
        self.waiting.push_back((sample, pts, Instant::now()));
        stats.source_queue_max = stats.source_queue_max.max(self.waiting.len());
        self.submit_ready(stats)
    }
    unsafe fn submit_ready(&mut self, stats: &mut Stats) -> Result<()> {
        while self.ready() {
            let Some((sample, pts, arrival)) = self.waiting.pop_front() else {
                break;
            };
            stats.wait_input.push(arrival.elapsed());
            self.submit(&sample, pts, stats)?;
        }
        Ok(())
    }
    unsafe fn submit(&mut self, s: &IMFSample, pts: i64, stats: &mut Stats) -> Result<()> {
        if let Some(keys) = &mut self.keys {
            keys.before_input(pts, self.submitted)?;
        }
        let t = Instant::now();
        let cpu = crate::stats::cpu(true)?;
        self.mft.ProcessInput(0, s, 0)?;
        stats.encoder_caller_cpu += crate::stats::cpu(true)? - cpu;
        stats.input.push(t.elapsed());
        self.flight.insert(pts, t);
        self.submitted += 1;
        stats.queue.push(self.flight.len() as u32);
        self.credits -= 1;
        Ok(())
    }
    unsafe fn output(&mut self, writer: &mut Writer, stats: &mut Stats) -> Result<()> {
        let info = self.mft.GetOutputStreamInfo(0)?;
        let mut b = MFT_OUTPUT_DATA_BUFFER::default();
        if info.dwFlags
            & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                as u32
            == 0
        {
            let s = MFCreateSample()?;
            s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize)?)?;
            b.pSample = ManuallyDrop::new(Some(s));
        }
        let t = Instant::now();
        let cpu = crate::stats::cpu(true)?;
        let result = self
            .mft
            .ProcessOutput(0, std::slice::from_mut(&mut b), &mut 0);
        stats.encoder_caller_cpu += crate::stats::cpu(true)? - cpu;
        let sample = ManuallyDrop::take(&mut b.pSample);
        ManuallyDrop::drop(&mut b.pEvents);
        if matches!(&result,Err(e) if e.code()==MF_E_TRANSFORM_STREAM_CHANGE) {
            let ty = self.mft.GetOutputAvailableType(0, 0)?;
            self.mft.SetOutputType(0, &ty, 0)?;
            return Ok(());
        }
        at(result, "MFT ProcessOutput")?;
        if let Some(s) = sample {
            stats.output.push(t.elapsed());
            let pts = s.GetSampleTime()?;
            let submitted = self.flight.remove(&pts);
            if let Some(start) = submitted {
                stats.latency.push(start.elapsed());
            }
            if let Some(probe) = &mut self.probe {
                if let Ok(dts) = s.GetUINT64(&MFSampleExtension_DecodeTimestamp) {
                    probe.explicit_dts += 1;
                    probe.mismatches += u64::from(dts as i64 != pts);
                }
                probe.nonincreasing_pts +=
                    u64::from(probe.previous_pts.is_some_and(|last| pts <= last));
                probe.unmatched_pts += u64::from(submitted.is_none());
                probe.previous_pts = Some(pts);
            }
            self.encoded += 1;
            if let Some(keys) = &mut self.keys {
                keys.output(&s)?;
            }
            let t = Instant::now();
            writer.sample(&self.mft, &s)?;
            stats.mux.push(t.elapsed());
        }
        Ok(())
    }
    pub fn finish_key_probe(&self) {
        if let Some(keys) = &self.keys {
            keys.finish();
        }
    }

    pub fn check_timestamp_probe(&self) -> Result<()> {
        let Some(probe) = &self.probe else {
            return Ok(());
        };
        println!(
            "timestamp probe submitted={} output={} explicit_dts={} unequal_pts_dts={} nonincreasing_output_pts={} unmatched_pts={}",
            self.submitted, self.encoded, probe.explicit_dts, probe.mismatches, probe.nonincreasing_pts, probe.unmatched_pts,
        );
        if self.encoded == 0
            || self.encoded != self.submitted
            || probe.explicit_dts != self.encoded
            || probe.mismatches != 0
            || probe.nonincreasing_pts != 0
            || probe.unmatched_pts != 0
        {
            return Err(fail(
                "encoder output failed the no-reordering timestamp probe",
            ));
        }
        Ok(())
    }
    pub unsafe fn pump(&mut self, writer: &mut Writer, stats: &mut Stats) -> Result<()> {
        loop {
            let ev = match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(e),
            };
            at(ev.GetStatus()?.ok(), "MFT event")?;
            #[allow(non_upper_case_globals)] // SDK event identifiers
            match MF_EVENT_TYPE(ev.GetType()? as i32) {
                METransformNeedInput => {
                    self.credits += 1;
                    self.submit_ready(stats)?;
                }
                METransformHaveOutput => self.output(writer, stats)?,
                METransformDrainComplete => self.drained = true,
                MEError => return Err(fail("MFT error event")),
                _ => {}
            }
        }
    }
    pub unsafe fn drain(&mut self, w: &mut Writer, s: &mut Stats) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.waiting() > 0 {
            self.pump(w, s)?;
            if Instant::now() > deadline {
                return Err(fail("pending input timeout"));
            }
            if self.waiting() > 0 {
                std::thread::sleep(Duration::from_micros(250));
            }
        }
        self.mft
            .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
        self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        let until = Instant::now() + Duration::from_secs(5);
        while !self.drained {
            self.pump(w, s)?;
            if Instant::now() > until {
                return Err(fail("MFT drain timeout"));
            }
            if !self.drained {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.act.ShutdownObject();
        }
    }
}

pub struct Writer {
    mdcap: Option<crate::muxed::Muxed>,
    hevc: Option<crate::hevc::Hevc>,
    path: std::path::PathBuf,
    sink: Option<IMFMediaSink>,
    writer: Option<IMFSinkWriter>,
    stream: Option<IMFByteStream>,
    pub written: u64,
}
impl Writer {
    pub unsafe fn new(path: &Path, c: &Config) -> Result<Self> {
        Ok(Self {
            mdcap: if c.mdcap {
                Some(crate::muxed::Muxed::new(path, c)?)
            } else {
                None
            },
            hevc: None,
            path: path.into(),
            sink: None,
            writer: None,
            stream: None,
            written: 0,
        })
    }
    unsafe fn open(&mut self, mft: &IMFTransform) -> Result<()> {
        let ty = mft.GetOutputCurrentType(0)?;
        let api: ICodecAPI = mft.cast()?;
        for (key, label) in [
            (CODECAPI_AVEncCommonRateControlMode, "mode"),
            (CODECAPI_AVEncCommonQuality, "quality"),
            (CODECAPI_AVEncCommonMaxBitRate, "max_bit_rate"),
            (CODECAPI_AVLowLatencyMode, "low_latency"),
            (CODECAPI_AVEncMPVGOPSize, "gop"),
        ] {
            println!(
                "streaming {label}={:?}",
                api.GetValue(&key).and_then(|v| u32::try_from(&v))
            );
        }
        println!(
            "MFT output level={:?} profile={:?} sequence_header_bytes={:?}",
            ty.GetUINT32(&MF_MT_MPEG2_LEVEL).ok(),
            ty.GetUINT32(&MF_MT_MPEG2_PROFILE).ok(),
            ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()
        );
        if let Ok(len) = ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
            let mut buf = vec![0; len as usize];
            ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None)?;
            println!("sequence_header={buf:02x?}");
        }
        if ty.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_HEVC {
            println!("mux=HEVC one IRAP per fragment");
            self.hevc = Some(crate::hevc::Hevc::new(&self.path, &ty)?);
            return Ok(());
        }
        let stream = MFCreateFile(
            MF_ACCESSMODE_READWRITE,
            MF_OPENMODE_FAIL_IF_EXIST,
            MF_FILEFLAGS_NONE,
            &HSTRING::from(self.path.as_os_str()),
        )?;
        let sink = at(
            MFCreateFMPEG4MediaSink(&stream, &ty, None),
            "fragmented sink",
        )?;
        if let Ok(a) = sink.cast::<IMFAttributes>() {
            println!(
                "fragment settings min duration={:?} max sequences={:?}",
                a.SetUINT64(&MF_MPEG4SINK_MIN_FRAGMENT_DURATION, 10_000_000),
                a.SetUINT32(&MF_MPEG4SINK_MAX_CODED_SEQUENCES_PER_FRAGMENT, 1)
            );
        }
        let mut a = None;
        MFCreateAttributes(&mut a, 2)?;
        let a = a.unwrap();
        a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        a.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
        let w = MFCreateSinkWriterFromMediaSink(&sink, &a)?;
        at(
            w.SetInputMediaType(0, &ty, None),
            "sink writer compressed input type",
        )?;
        at(w.BeginWriting(), "BeginWriting")?;
        self.writer = Some(w);
        self.sink = Some(sink);
        self.stream = Some(stream);
        Ok(())
    }
    unsafe fn sample(&mut self, mft: &IMFTransform, s: &IMFSample) -> Result<()> {
        if let Some(w) = &mut self.mdcap {
            w.push(mft, s)?;
            self.written += 1;
            return Ok(());
        }
        if self.writer.is_none() && self.hevc.is_none() {
            self.open(mft)?;
        }
        if let Some(h) = &mut self.hevc {
            h.push(s)?;
        } else {
            self.writer.as_ref().unwrap().WriteSample(0, s)?;
        }
        self.written += 1;
        Ok(())
    }
    pub unsafe fn finish(&mut self) -> Result<()> {
        if self.written == 0 {
            return Err(fail("no encoded samples reached the file"));
        }
        if let Some(w) = self.mdcap.take() {
            w.finish()?;
        }
        if let Some(h) = self.hevc.take() {
            h.finish()?;
        }
        if let Some(w) = self.writer.take() {
            at(w.Finalize(), "sink Finalize")?;
        }
        if let Some(s) = self.sink.take() {
            let _ = s.Shutdown();
        }
        Ok(())
    }
}
