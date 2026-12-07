use crate::{
    fail,
    tone::{self, Tone},
    Config,
};
use mdcap_mux::{
    av1, avc,
    entry::{Colour, ColourBoxes},
    fragment::{AudioOutcome, Codec, Cutting, FragmentWriter, VideoFormat, VideoSample},
    hevc,
    sink::{FragmentBatch, FragmentFile},
};
use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::mpsc::{sync_channel, SyncSender},
    thread::JoinHandle,
};
use windows::{core::*, Win32::Media::MediaFoundation::*};

pub struct Muxed {
    writer: FragmentWriter,
    codec: Codec,
    tx: SyncSender<FragmentBatch>,
    disk: JoinHandle<std::io::Result<()>>,
    trace: Option<File>,
    path: PathBuf,
    tone: Option<Tone>,
    audio_index: usize,
    origin: Option<i64>,
    end: i64,
    stop: Option<i64>,
}
impl Muxed {
    pub unsafe fn new(path: &Path, c: &Config) -> Result<Self> {
        let tone = if c.tone {
            Some(Tone::new(c.seconds)?)
        } else {
            None
        };
        let codec = [Codec::Av1, Codec::Hevc, Codec::H264][c.codec_index];
        let format = VideoFormat {
            codec,
            colour: ColourBoxes {
                colour: Some(Colour::bt709()),
                ..Default::default()
            },
        };
        let asc = tone.as_ref().map(|t| t.asc.as_slice());
        let writer = if c.offset == 0 {
            FragmentWriter::new(format, asc, Cutting::Caller)
        } else {
            FragmentWriter::new_at(format, asc, Cutting::Caller, 0)
        }
        .map_err(|e| fail(&e.to_string()))?;
        let trace = if std::env::var_os("MDCAP_MUX_TRACE").is_some() {
            Some(File::create_new(path.with_extension("trace"))?)
        } else {
            None
        };
        let mut file = FragmentFile::create(path)?;
        let (tx, rx) = sync_channel::<FragmentBatch>(4);
        let probe_file = c.force_keys.then(|| File::open(path)).transpose()?;
        let audio_delay = std::time::Duration::from_millis(u64::from(c.audio_delay_ms));
        let disk = std::thread::spawn(move || {
            let mut previous_len = 0;
            let mut append = 0;
            let mut simulated_audio_late = !audio_delay.is_zero();
            for batch in rx {
                // For the start probe only, charge the first media batch the proposed
                // audio-watermark wait. No AAC is produced by this simulation.
                if append == 1 && simulated_audio_late {
                    std::thread::sleep(audio_delay);
                    simulated_audio_late = false;
                }
                let report = file.write_batch(batch)?;
                if let Some(handle) = &probe_file {
                    let len = handle.metadata()?.len();
                    if len > previous_len {
                        append += 1;
                        println!(
                            "disk_append={append} flushed_qpc_hns={:?} bytes={len}",
                            crate::stats::qpc_hns()
                        );
                        previous_len = len;
                    }
                }
                if report.failed_patches != 0 || report.patch_sync_failed {
                    eprintln!("fragment duration edits: {report:?}");
                }
            }
            Ok(())
        });
        Ok(Self {
            writer,
            codec,
            tx,
            disk,
            trace,
            path: path.into(),
            tone,
            audio_index: 0,
            origin: None,
            end: 0,
            stop: c
                .synthetic
                .then_some(c.offset + i64::from(c.seconds) * 10_000_000),
        })
    }
    fn piece(&mut self, bytes: Vec<u8>) -> Result<()> {
        let batch = FragmentBatch::take(&mut self.writer, bytes);
        if !batch.is_empty() {
            self.tx
                .send(batch)
                .map_err(|_| fail("fragment disk worker stopped"))?;
        }
        Ok(())
    }
    fn audio_until(&mut self, until: i64) {
        if let (Some(origin), Some(t)) = (self.origin, &self.tone) {
            while let Some(frame) = t.frames.get(self.audio_index) {
                let stamp = origin
                    + (tone::START + self.audio_index as i64 * 1024) * 10_000_000 / tone::RATE;
                if stamp >= until {
                    break;
                }
                if let AudioOutcome::Dropped(reason) = self.writer.push_audio(frame, stamp) {
                    eprintln!("dropped AAC packet: {reason:?}");
                }
                self.audio_index += 1;
            }
        }
    }
    pub unsafe fn push(&mut self, m: &IMFTransform, s: &IMFSample) -> Result<()> {
        let time = s.GetSampleTime()?;
        let duration = s.GetSampleDuration()?;
        let dts = match s.GetUINT64(&MFSampleExtension_DecodeTimestamp) {
            Ok(value) => value as i64,
            Err(e) if self.trace.is_some() => {
                return crate::at(Err(e), "MFT output is missing DTS in the matrix trace");
            }
            Err(_) => time,
        };
        let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let mut data = tone::bytes(s)?;
        let inband = key
            && match self.codec {
                Codec::Av1 => av1::obus(&data).iter().any(|o| o.kind == 1),
                Codec::H264 => {
                    let au = avc::access_unit(&data);
                    !au.sps.is_empty() && !au.pps.is_empty()
                }
                Codec::Hevc => {
                    let au = hevc::access_unit(&data);
                    !au.vps.is_empty() && !au.sps.is_empty() && !au.pps.is_empty()
                }
            };
        if self.origin.is_none() || (key && !inband && self.codec == Codec::Av1) {
            if !key {
                return Err(fail("first MFT output was not a clean point"));
            }
            let ty = m.GetOutputCurrentType(0)?;
            let mut seq = vec![0; ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)? as usize];
            ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut seq, None)?;
            if self.trace.is_some() {
                std::fs::write(self.path.with_extension("header"), &seq)?;
            }
            if !inband {
                seq.extend_from_slice(&data);
                data = seq;
            }
        }
        if self.origin.is_some() {
            // Supply one audio frame beyond a boundary to resolve its predecessor's duration.
            self.audio_until(
                (if key { time + 213334 } else { time }).min(self.stop.unwrap_or(i64::MAX)),
            );
        }
        if let Some(f) = &mut self.trace {
            writeln!(f, "{time} {dts} {duration} {} {}", key as u8, inband as u8)?;
        }
        let piece = self
            .writer
            .push_video(VideoSample {
                data: &data,
                time,
                decode_time: Some(dts),
                key,
                cut_here: key,
            })
            .map_err(|e| fail(&e.to_string()))?;
        self.piece(piece)?;
        self.origin.get_or_insert(dts);
        self.end = time + duration;
        Ok(())
    }
    pub fn finish(mut self) -> Result<()> {
        let end = self.stop.unwrap_or(self.end);
        self.audio_until(end);
        let piece = self.writer.finish(Some(end));
        self.piece(piece)?;
        drop(self.tx);
        self.disk
            .join()
            .map_err(|_| fail("disk worker panicked"))??;
        if self.writer.skipped() != 0 {
            return Err(fail("muxer skipped encoder output"));
        }
        if self.trace.is_some() {
            let source = std::fs::read(&self.path)?;
            let plan = mdcap_mux::movie::progressive(self.writer.movie())
                .map_err(|e| fail(&e.to_string()))?;
            let plain = plan
                .assemble(&source)
                .ok_or_else(|| fail("live index points outside recording"))?;
            std::fs::write(self.path.with_extension("plain.mp4"), plain)?;
        }
        Ok(())
    }
}
