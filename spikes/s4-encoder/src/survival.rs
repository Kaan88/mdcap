use crate::{at, cleanup, fail, file_size, gpu::Gpu, Config};
use std::{
    io::{BufRead, BufReader},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use windows::{
    core::*,
    Win32::{
        Foundation::HANDLE,
        Media::MediaFoundation::*,
        System::Threading::{TerminateProcess, CREATE_NO_WINDOW},
    },
};

/// The native-sample pass can verify demuxing when MF has no decoder for the codec.
pub(crate) unsafe fn read_video(path: &Path, decode: bool) -> Result<(u64, f64)> {
    let gpu = Gpu::new()?;
    let mut a = None;
    MFCreateAttributes(&mut a, 2)?;
    let a = a.unwrap();
    if decode {
        a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &gpu.manager)?;
        a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
    } else {
        a.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
    }
    let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &a)?;
    let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
    reader.SetStreamSelection(video, true)?;
    let ty = MFCreateMediaType()?;
    ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    let native = reader.GetNativeMediaType(video, 0)?;
    println!(
        "source_reader native subtype={:?} decode={decode}",
        native.GetGUID(&MF_MT_SUBTYPE)?
    );
    if decode {
        at(
            reader.SetCurrentMediaType(video, None, &ty),
            "source reader negotiate decoded NV12",
        )?;
    } else {
        at(
            reader.SetCurrentMediaType(video, None, &native),
            "native compressed media type",
        )?;
    }
    let (mut frames, mut end) = (0, 0);
    loop {
        let (mut flags, mut pts, mut sample) = (0, 0, None);
        let r = reader.ReadSample(
            video,
            0,
            None,
            Some(&mut flags),
            Some(&mut pts),
            Some(&mut sample),
        );
        r?;
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(fail("source reported decoder error"));
        }
        if let Some(sample) = sample {
            frames += 1;
            end = end.max(pts + sample.GetSampleDuration().unwrap_or(0));
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
    }
    Ok((frames, end as f64 * 1e-7))
}

pub unsafe fn verify(path: &Path) -> Result<(u64, f64)> {
    let decoded = read_video(path, true);
    if decoded.is_err() {
        println!(
            "source_reader compressed_samples_and_end_s={:?}",
            read_video(path, false)
        );
    }
    decoded
}

pub unsafe fn verify_audio(path: &Path) -> Result<u64> {
    let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None)?;
    let audio = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
    reader.SetStreamSelection(audio, true)?;
    let pcm = MFCreateMediaType()?;
    pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
    reader.SetCurrentMediaType(audio, None, &pcm)?;
    let align = reader
        .GetCurrentMediaType(audio)?
        .GetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT)?;
    if align == 0 {
        return Err(fail("decoded audio has zero block alignment"));
    }
    let mut count = 0;
    loop {
        let (mut flags, mut sample) = (0, None);
        reader.ReadSample(audio, 0, None, Some(&mut flags), None, Some(&mut sample))?;
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(fail("source reported an audio decoder error"));
        }
        if let Some(s) = sample {
            count += u64::from(s.GetTotalLength()? / align);
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(count);
        }
    }
}

pub unsafe fn kill(args: &[String]) -> Result<()> {
    let mut record_args = Vec::new();
    let mut requested = 5.0;
    let mut opts = args.iter();
    while let Some(arg) = opts.next() {
        if arg == "--seconds" {
            requested = opts
                .next()
                .and_then(|s| s.parse::<f64>().ok())
                .ok_or_else(|| fail("invalid kill time"))?;
        } else {
            record_args.push(arg.clone());
        }
    }
    if !(0.1..=55.0).contains(&requested) {
        return Err(fail("kill after 0.1..55 seconds (child stops at 60)"));
    }
    Config::parse(&record_args)?;
    record_args.extend(["--seconds".into(), "60".into()]);
    let (path, killed) = child_record(&record_args, Some(requested), false)?;
    let bytes = file_size(&path);
    let result = verify(&path);
    let verdict = match result {
        Ok((frames, end)) => {
            let lost = killed - end;
            let pass = frames > 0 && lost <= 1.0;
            println!("killed_s={killed:.5} bytes={bytes} decoded_frames={frames} decoded_end_s={end:.5} lost_tail_s={lost:.5} within_one_second={pass}");
            if pass {
                Ok(())
            } else {
                Err(fail("decoded tail exceeds one second or no frames decoded"))
            }
        }
        Err(e) => {
            println!("killed_s={killed:.5} bytes={bytes} decoded_frames=0 decoded_end_s=unavailable lost_tail_s=unavailable");
            Err(e)
        }
    };
    cleanup(&path)?;
    verdict
}

pub unsafe fn child_record(
    record_args: &[String],
    requested: Option<f64>,
    trace: bool,
) -> Result<(PathBuf, f64)> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("record")
        .args(record_args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdout(Stdio::piped());
    if trace {
        command.env("MDCAP_MUX_TRACE", "1");
    }
    let mut child = command.spawn()?;
    let pipe = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let logging = std::thread::spawn(move || {
        for line in BufReader::new(pipe)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if let Some((stamp, path)) = line
                .strip_prefix("READY ")
                .and_then(|text| text.split_once(' '))
            {
                if let Ok(ticks) = stamp.parse::<i64>() {
                    let _ = tx.send((ticks, PathBuf::from(path)));
                }
            }
            println!("child {line}");
        }
    });
    let result = (|| -> Result<(PathBuf, f64)> {
        let (start, path) = rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| fail("child did not start recording"))?;
        let Some(requested) = requested else {
            let status = child.wait()?;
            if !status.success() {
                return Err(fail("recording child failed"));
            }
            return Ok((path, (crate::stats::qpc_hns()? - start) as f64 * 1e-7));
        };
        let elapsed = (crate::stats::qpc_hns()? - start) as f64 * 1e-7;
        std::thread::sleep(Duration::from_secs_f64((requested - elapsed).max(0.)));
        if child.try_wait()?.is_some() {
            return Err(fail("child exited before the kill"));
        }
        let killed = (crate::stats::qpc_hns()? - start) as f64 * 1e-7;
        TerminateProcess(HANDLE(child.as_raw_handle()), 99)?;
        child.wait()?;
        Ok((path, killed))
    })();
    if child.try_wait()?.is_none() {
        child.kill()?;
        child.wait()?;
    }
    let _ = logging.join();
    result
}
