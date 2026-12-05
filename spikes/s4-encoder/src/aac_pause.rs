//! Measure the Windows AAC encoder's drain/restart behavior using generated PCM.
use crate::{at, fail, mux_check, mux_oracle::require, tone};
use std::{fs, io::Write, mem::ManuallyDrop, path::Path, process::Command, thread, time::Duration};
use windows::{
    core::*,
    Win32::{Media::MediaFoundation::*, System::Com::*},
};

const FRAME: usize = 1024;

struct Packet {
    pts: i64,
    duration: i64,
    data: Vec<u8>,
    input_samples_at_output: usize,
}

fn hns(samples: usize) -> i64 {
    (samples as i64 * 10_000_000 + tone::RATE / 2) / tone::RATE
}

unsafe fn receive(
    m: &IMFTransform,
    cap: u32,
    input_samples: usize,
    packets: &mut Vec<Packet>,
) -> Result<()> {
    loop {
        let sample = MFCreateSample()?;
        sample.AddBuffer(&MFCreateMemoryBuffer(cap)?)?;
        let mut output = MFT_OUTPUT_DATA_BUFFER {
            pSample: ManuallyDrop::new(Some(sample)),
            ..Default::default()
        };
        let result = m.ProcessOutput(0, std::slice::from_mut(&mut output), &mut 0);
        let sample = ManuallyDrop::take(&mut output.pSample);
        ManuallyDrop::drop(&mut output.pEvents);
        if matches!(&result, Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT) {
            return Ok(());
        }
        at(result, "AAC probe output")?;
        let sample = sample.ok_or_else(|| fail("AAC probe received no sample"))?;
        packets.push(Packet {
            pts: sample.GetSampleTime()?,
            duration: sample.GetSampleDuration()?,
            data: tone::bytes(&sample)?,
            input_samples_at_output: input_samples,
        });
    }
}

unsafe fn encode(
    m: &IMFTransform,
    cap: u32,
    start: usize,
    count: usize,
    hz: f64,
    drain: bool,
) -> Result<Vec<Packet>> {
    let mut packets = Vec::new();
    let mut first_output_input_samples = None;
    let mut elapsed = 0;
    let start_wall = std::time::Instant::now();
    while elapsed < count {
        let n = (count - elapsed).min(FRAME);
        let mut pcm = Vec::with_capacity(n * 4);
        for i in elapsed..elapsed + n {
            let phase = i as f64 * hz * std::f64::consts::TAU / tone::RATE as f64;
            let word = (phase.sin() * 12_000.) as i16;
            pcm.extend(word.to_le_bytes());
            pcm.extend(word.to_le_bytes());
        }
        let buffer = MFCreateMemoryBuffer(pcm.len() as u32)?;
        let mut ptr = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr(), ptr, pcm.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(pcm.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(hns(start + elapsed))?;
        sample.SetSampleDuration(hns(start + elapsed + n) - hns(start + elapsed))?;
        at(m.ProcessInput(0, &sample, 0), "AAC probe input")?;
        elapsed += n;
        receive(m, cap, elapsed, &mut packets)?;
        if !packets.is_empty() && first_output_input_samples.is_none() {
            first_output_input_samples = Some(elapsed);
        }
    }
    let drain_start = std::time::Instant::now();
    let before_drain = packets.len();
    if drain {
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
        m.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        receive(m, cap, elapsed, &mut packets)?;
    }
    let first = packets
        .first()
        .ok_or_else(|| fail("probe produced no AAC packets"))?;
    let last = packets.last().unwrap();
    println!(
        "input_start_hns={} input_end_hns={} first_pts_hns={} last_end_hns={} input_samples={count} packets={} drain_packets={} first_output_after_input_samples={first_output_input_samples:?} drain_ms={:.3} encode_ms={:.3}",
        hns(start), hns(start + count), first.pts, last.pts + last.duration,
        packets.len(), packets.len() - before_drain,
        drain_start.elapsed().as_secs_f64() * 1000., start_wall.elapsed().as_secs_f64() * 1000.
    );
    Ok(packets)
}

fn adts(out: &mut fs::File, packets: &[Packet]) -> Result<()> {
    for packet in packets {
        let len = packet.data.len() + 7;
        if len >= 8192 {
            return Err(fail("AAC probe packet too large for ADTS"));
        }
        // AAC-LC, 48 kHz stereo, one access unit.
        out.write_all(&[
            0xff,
            0xf1,
            0x4c,
            0x80 | (len >> 11) as u8,
            (len >> 3) as u8,
            ((len & 7) << 5) as u8 | 0x1f,
            0xfc,
        ])?;
        out.write_all(&packet.data)?;
    }
    Ok(())
}

fn decode_pcm(path: &Path) -> Result<Vec<f32>> {
    let output = Command::new(mux_check::tool("ffmpeg"))
        .args(["-nostdin", "-v", "error", "-xerror", "-i"])
        .arg(path)
        .args(["-ac", "1", "-f", "f32le", "-"])
        .output()?;
    require(
        output.status.success() && !output.stdout.is_empty(),
        format!(
            "AAC probe decode: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    let (words, remainder) = output.stdout.as_chunks::<4>();
    require(remainder.is_empty(), "incomplete decoded PCM sample")?;
    Ok(words.iter().copied().map(f32::from_le_bytes).collect())
}

fn energy(pcm: &[f32]) -> f64 {
    pcm.iter().map(|&sample| f64::from(sample).powi(2)).sum()
}

fn cross_correlate(reference: &[f32], measured: &[f32], start: usize, len: usize) -> (isize, f64) {
    let reference = &reference[start..start + len];
    let reference_energy = energy(reference);
    let mut best = (0, f64::NEG_INFINITY);
    for lag in -(FRAME as isize)..=FRAME as isize {
        let offset = start.checked_add_signed(lag).unwrap();
        let candidate = &measured[offset..offset + len];
        let dot: f64 = reference
            .iter()
            .zip(candidate)
            .map(|(&a, &b)| f64::from(a) * f64::from(b))
            .sum();
        let score = dot / (reference_energy * energy(candidate)).sqrt();
        if score > best.1 {
            best = (lag, score);
        }
    }
    best
}

unsafe fn no_drain(dir: &Path, name: &str, pause: Duration) -> Result<Vec<f32>> {
    println!(
        "AAC pause {name}: no drain at the seam, wall pause {} ms",
        pause.as_millis()
    );
    let m: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
    m.SetInputType(0, &tone::media(MFAudioFormat_PCM)?, 0)?;
    m.SetOutputType(0, &tone::media(MFAudioFormat_AAC)?, 0)?;
    let cap = m.GetOutputStreamInfo(0)?.cbSize;
    m.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    m.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    let seam = 12 * FRAME;
    let before = encode(&m, cap, 0, seam, 997., false)?;
    thread::sleep(pause);
    let after = encode(&m, cap, seam, 12 * FRAME, 2503., true)?;
    m.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)?;
    let last = before.last().unwrap();
    let first_resumed = after
        .iter()
        .find(|packet| packet.pts >= hns(seam))
        .ok_or_else(|| fail("missing AAC packet stamped at or after resume"))?;
    println!(
        "AAC pause {name}: pre-pause PCM still held = {:.3} ms, first resumed packet PTS offset = {:.3} ms, available after {} resumed PCM samples",
        (hns(seam) - last.pts - last.duration) as f64 / 10_000.,
        (first_resumed.pts - hns(seam)) as f64 / 10_000.,
        first_resumed.input_samples_at_output,
    );
    let path = dir.join(format!("{name}-joined.aac"));
    {
        let mut joined = fs::File::create(&path)?;
        adts(&mut joined, &before)?;
        adts(&mut joined, &after)?;
    }
    decode_pcm(&path)
}

fn compare_no_drain(reference: &[f32], paused: &[f32]) -> Result<()> {
    let seam = 12 * FRAME;
    require(
        reference.len() == paused.len() && reference.len() >= seam + 3 * FRAME,
        "no-drain AAC decoded length differs from uninterrupted control",
    )?;
    for offset in [-(FRAME as isize) / 2, 0, FRAME as isize / 2] {
        let start = seam.checked_add_signed(offset).unwrap();
        let (lag, score) = cross_correlate(reference, paused, start, FRAME);
        println!("AAC no-drain correlation: window starts {offset:+} samples from resume, lag={lag:+} samples, r={score:.6}");
        require(
            lag.abs() <= 1 && score >= 0.999,
            "AAC no-drain resume shifted or changed shape",
        )?;
    }
    let one_ms = tone::RATE as usize / 1000;
    let mut max_change_db: f64 = 0.;
    for start in (seam - 10 * one_ms..seam + 10 * one_ms).step_by(one_ms) {
        let a = energy(&reference[start..start + one_ms]);
        let b = energy(&paused[start..start + one_ms]);
        max_change_db = max_change_db.max((10. * (b / a).log10()).abs());
    }
    println!("AAC no-drain level: largest 1 ms RMS change within ±10 ms = {max_change_db:.6} dB, decoded PCM identical = {}", reference == paused);
    require(
        max_change_db <= 0.2,
        "AAC no-drain resume changed the level",
    )
}

pub unsafe fn run(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    for (name, before_len) in [("whole", 12 * FRAME), ("partial", 12 * FRAME + FRAME / 2)] {
        println!("AAC pause case {name}");
        let m: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
        m.SetInputType(0, &tone::media(MFAudioFormat_PCM)?, 0)?;
        m.SetOutputType(0, &tone::media(MFAudioFormat_AAC)?, 0)?;
        let cap = m.GetOutputStreamInfo(0)?.cbSize;
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let before = encode(&m, cap, 0, before_len, 997., true)?;
        let old_end = before.last().unwrap().pts + before.last().unwrap().duration;
        // Ask the same transform to accept the next active-time input after the drain.
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let after = encode(&m, cap, before_len, 12 * FRAME, 2503., true)?;
        let offset_ms = (after[0].pts - old_end) as f64 / 10_000.;
        println!("AAC pause {name}: resumed PTS minus drained end = {offset_ms:.5} ms");
        m.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0)?;
        let mut joined = fs::File::create(dir.join(format!("{name}-joined.aac")))?;
        for (phase, packets) in [("before", &before), ("after", &after)] {
            adts(
                &mut fs::File::create(dir.join(format!("{name}-{phase}.aac")))?,
                packets,
            )?;
            adts(&mut joined, packets)?;
        }
    }
    let control = no_drain(dir, "control", Duration::ZERO)?;
    let paused = no_drain(dir, "no-drain", Duration::from_millis(250))?;
    compare_no_drain(&control, &paused)
}
