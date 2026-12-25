//! Opt-in chat MP4. Keep the normal lossless export and the library original intact.
use std::{
    fs::{self, File},
    hash::{BuildHasher, RandomState},
    io::{self, BufRead, BufReader, Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
    thread,
    time::Duration,
};

// Do not search the current directory or the recording's folder for executables.
fn encoder() -> io::Result<PathBuf> {
    let path = std::env::var_os("MDCAP_FFMPEG")
        .map(PathBuf::from)
        .or_else(|| {
            let programs = PathBuf::from(std::env::var_os("ProgramFiles")?);
            [
                r"Shutter Encoder\app\Library\ffmpeg.exe",
                r"ffmpeg\bin\ffmpeg.exe",
            ]
            .into_iter()
            .map(|p| programs.join(p))
            .find(|p| p.is_file())
        });
    path.filter(|p| p.is_absolute() && p.is_file()).ok_or_else(|| io::Error::other(
        "Chat export needs FFmpeg. Set MDCAP_FFMPEG to the full path of ffmpeg.exe and restart mdcap."
    ))
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> io::Result<Self> {
        let id = RandomState::new().hash_one(std::process::id());
        let path = std::env::temp_dir().join(format!("mdcap-chat-{id:016x}"));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn filters(hdr: bool) -> String {
    let mut filters = String::from(
        "fps=30:round=near,scale=w='min(1920,iw)':h='min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1,",
    );
    if hdr {
        // PQ to linear relative to 203-nit SDR white, convert the gamut and keep SDR white at full
        // brightness while rolling off highlights up to 1000 nits (1000 / 203 ≈ 4.926). Without an
        // explicit peak and knee, mobius assumes 10x peak and pulls 203-nit desktop whites grey.
        filters.push_str("zscale=transfer=linear:npl=203,format=gbrpf32le,zscale=primaries=bt709,tonemap=tonemap=mobius:param=0.9:peak=4.926:desat=2,zscale=transfer=bt709:matrix=bt709:range=limited,");
    }
    // FFmpeg can carry the input's sRGB frame tag into the MP4 even with
    // -color_trc bt709. Keep the frame and encoder signalling consistent.
    filters.push_str("format=yuv420p,setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709");
    filters
}

fn for_each_line(stream: impl Read, mut visit: impl FnMut(&str)) {
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    while reader.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
        let line = String::from_utf8_lossy(&buf);
        visit(line.trim_end_matches(['\r', '\n']));
        buf.clear();
    }
}

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Export cancelled",
        ));
    }
    Ok(())
}

pub(in crate::ui) fn run(
    folder: &Path,
    name: &str,
    hdr: bool,
    duration: i64,
    cancel: &AtomicBool,
    source: impl FnOnce(&Path) -> io::Result<PathBuf>,
    mut progress: impl FnMut(u8),
) -> io::Result<PathBuf> {
    check(cancel)?;
    let program = encoder()?;
    let scratch = Scratch::new()?;
    let input = source(&scratch.0)?;
    let output = scratch.0.join("chat.mp4");
    check(cancel)?;
    let mut child = Command::new(&program)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .current_dir(program.parent().expect("absolute executable"))
        .args([
            "-nostdin",
            "-n",
            "-loglevel",
            "error",
            "-progress",
            "pipe:1",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-i",
        ])
        .arg(&input)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
            "-vf",
            &filters(hdr),
            "-c:v",
            "libx264",
            "-tag:v",
            "avc1",
            "-profile:v",
            "main",
            "-level:v",
            "4.0",
            "-preset",
            "veryfast",
            "-crf",
            "21",
            "-maxrate",
            "8M",
            "-bufsize",
            "16M",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-c:a",
            "aac",
            "-profile:a",
            "aac_low",
            "-ac",
            "2",
            "-ar",
            "48000",
            "-b:a",
            "128k",
            "-movflags",
            "+faststart",
        ])
        .arg(&output)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().expect("piped progress");
    let stderr = child.stderr.take().expect("piped diagnostics");
    // Drain both pipes even while cancelling. Never wait for a progress line on the
    // export thread: there may be none during startup or the fast-start rewrite.
    let percent = AtomicU8::new(0);
    thread::scope(|scope| {
        scope.spawn(|| {
            for_each_line(stdout, |line| {
                if let Some(us) = line
                    .strip_prefix("out_time_us=")
                    .and_then(|s| s.parse::<i64>().ok())
                {
                    let p = us.saturating_mul(1000) / duration.max(1); // 100 ns ticks
                    percent.store(p.clamp(0, 98) as u8, Ordering::Relaxed);
                }
            });
        });
        let errors = scope.spawn(move || {
            let mut line = String::new();
            for_each_line(stderr, |message| {
                if line.is_empty() && !message.is_empty() {
                    line = message.chars().take(200).collect();
                }
            });
            line
        });
        let mut previous = 0;
        loop {
            let status = match child.try_wait() {
                Ok(status) => status,
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            };
            if let Some(status) = status {
                if !status.success() {
                    let detail = errors.join().unwrap_or_default();
                    return Err(io::Error::other(format!(
                        "FFmpeg chat export failed ({status}): {detail}"
                    )));
                }
                break;
            }
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                child.wait()?;
                return check(cancel);
            }
            let p = percent.load(Ordering::Relaxed);
            if p > previous {
                progress(p);
                previous = p;
            }
            thread::sleep(Duration::from_millis(80));
        }
        Ok(())
    })?;
    check(cancel)?;
    progress(99);
    let mut file = File::open(output)?;
    let bytes = file.metadata()?.len();
    if bytes == 0 {
        return Err(io::Error::other("No video was exported"));
    }
    fs::create_dir_all(folder)?;
    super::check_space(folder, bytes, &mdcap_library::SystemFreeSpace)?;
    let path = mdcap_library::publish_stream(folder, name, cancel, |out| {
        let mut buffer = vec![0u8; 256 * 1024];
        loop {
            check(cancel)?;
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            out.write_all(&buffer[..n])?;
        }
        Ok(())
    })?;
    progress(100);
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hdr_needs_tone_mapping() {
        for hdr in [false, true] {
            let graph = filters(hdr);
            assert_eq!(graph.contains("tonemap="), hdr);
            if hdr {
                assert!(graph.contains("param=0.9:peak=4.926"));
            }
            assert!(graph.contains("fps=30:round=near") && graph.contains("format=yuv420p"));
        }
    }

    #[test]
    fn drains_lines_past_non_utf8_bytes() {
        let raw = b"first\xffline\r\nout_time_us=500000\nlast";
        let mut seen = Vec::new();
        for_each_line(&raw[..], |line| seen.push(line.to_owned()));
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[1], "out_time_us=500000");
        assert_eq!(seen[2], "last");
    }

    #[test]
    fn cancellation_precedes_staging() {
        let result = run(
            Path::new("."),
            "test.mp4",
            false,
            1,
            &AtomicBool::new(true),
            |_| panic!("no staging"),
            |_| panic!("no output"),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    #[ignore = "needs local FFmpeg with libx264 and ffprobe alongside it"]
    fn chat_copy_is_progressive_avc1() {
        let temp = Scratch::new().unwrap();
        let input = temp.0.join("source.mp4");
        let original =
            include_bytes!("../../../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4");
        fs::write(&input, original).unwrap();
        let path = run(
            &temp.0,
            "chat.mp4",
            false,
            10_000_000,
            &AtomicBool::new(false),
            |_| Ok(input.clone()),
            |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(input).unwrap(), original);
        // Our recording indexer intentionally rejects FFmpeg's edit lists
        // for B-frame delay and AAC priming. Probe the shareable MP4 instead.
        let probe = Command::new(encoder().unwrap().with_file_name("ffprobe.exe"))
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-count_frames",
                "-show_entries",
                "stream=codec_tag_string,pix_fmt,color_transfer,avg_frame_rate,nb_read_frames",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            probe.status.success(),
            "{}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let stream = String::from_utf8(probe.stdout).unwrap();
        for field in [
            "codec_tag_string=avc1",
            "pix_fmt=yuv420p",
            "color_transfer=bt709",
            "avg_frame_rate=30/1",
            "nb_read_frames=3",
        ] {
            assert!(
                stream.lines().any(|line| line == field),
                "{field} missing: {stream}"
            );
        }
        let bytes = fs::read(path).unwrap();
        let offset = |tag: &[u8; 4]| bytes.windows(4).position(|w| w == tag);
        assert!(offset(b"moov").unwrap() < offset(b"mdat").unwrap());
        assert_eq!(offset(b"moof"), None);
    }
}
