use crate::{
    fail, inventory, mux_boxes,
    mux_oracle::{require, Expected},
    survival,
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use windows::core::*;
type Fields = HashMap<String, String>;
pub(crate) fn tool(name: &str) -> PathBuf {
    let exe = format!("{name}.exe");
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|p| p.join(&exe))
        .find(|p| p.is_file())
        .unwrap_or_else(|| Path::new("C:/Program Files/Shutter Encoder/app/Library").join(exe))
}
fn execute(name: &str, args: &[&str], path: &Path, after: &[&str]) -> Result<String> {
    let r = Command::new(tool(name))
        .args(args)
        .arg(path)
        .args(after)
        .output()?;
    let msg = String::from_utf8_lossy(&r.stderr);
    require(
        r.status.success() && msg.trim().is_empty(),
        format!("{name} {:?}: {msg}", r.status.code()),
    )?;
    Ok(String::from_utf8_lossy(&r.stdout).into_owned())
}
fn probe(path: &Path, args: &[&str], tag: &str) -> Result<Vec<Fields>> {
    let mut opts = vec!["-v", "error", "-of", "compact"];
    opts.extend_from_slice(args);
    let stdout = execute("ffprobe", &opts, path, &[])?;
    Ok(stdout
        .lines()
        .filter(|s| s.split('|').next() == Some(tag))
        .map(|line| {
            line.split('|')
                .filter_map(|s| s.split_once('='))
                .map(|(k, v)| (k.into(), v.into()))
                .collect()
        })
        .collect())
}
fn num(m: &Fields, k: &str) -> Result<i64> {
    m.get(k)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| fail(&format!("missing numeric {k}")))
}
fn value<'a>(m: &'a Fields, k: &str) -> &'a str {
    m.get(k).map(String::as_str).unwrap_or("")
}
fn close(actual: i64, expected: i64, where_: &str) -> Result<()> {
    require(
        actual.abs_diff(expected) <= 1,
        format!("{where_}: expected {expected}, got {actual}"),
    )
}
fn nals(mut data: &[u8], hevc: bool) -> Result<()> {
    while !data.is_empty() {
        let n = u32::from_be_bytes(
            data.get(..4)
                .ok_or_else(|| fail("NAL prefix"))?
                .try_into()
                .unwrap(),
        ) as usize;
        require(n > 0 && n <= data.len() - 4, "NAL exceeds packet")?;
        let h = data[4];
        let param = if hevc {
            (32..=34).contains(&((h >> 1) & 63))
        } else {
            matches!(h & 31, 7 | 8)
        };
        require(!param, "in-band parameter set in avc1/hvc1")?;
        data = &data[n + 4..];
    }
    Ok(())
}
pub struct Hashes {
    video: Vec<String>,
    audio: Vec<String>,
}
pub struct Case<'a> {
    pub codec: &'a str,
    pub w: u32,
    pub h: u32,
    pub seq: Vec<u8>,
}
impl Case<'_> {
    pub fn hashes(file: &Path) -> Result<Hashes> {
        let packets = probe(
            file,
            &[
                "-show_packets",
                "-show_data_hash",
                "sha256",
                "-show_entries",
                "packet=stream_index,data_hash",
            ],
            "packet",
        )?;
        let mut hashes = Hashes {
            video: vec![],
            audio: vec![],
        };
        for packet in packets {
            let hash = value(&packet, "data_hash");
            require(hash.starts_with("SHA256:"), "missing packet digest")?;
            match num(&packet, "stream_index")? {
                0 => hashes.video.push(hash.into()),
                1 => hashes.audio.push(hash.into()),
                _ => return Err(fail("unexpected stream index")),
            }
        }
        Ok(hashes)
    }
    pub unsafe fn check(
        &self,
        file: &Path,
        e: &Expected,
        fragment: bool,
        hashes: &Hashes,
    ) -> Result<String> {
        let bytes = fs::read(file)?;
        let fields = concat!(
            "stream=codec_name,codec_tag_string,profile,width,height,level,pix_fmt,",
            "color_range,color_space,color_transfer,color_primaries,time_base,",
            "sample_rate,channels,start_pts,duration_ts"
        );
        let stream = probe(file, &["-show_streams", "-show_entries", fields], "stream")?;
        require(stream.len() == 2, "expected video and audio streams")?;
        let (v, a) = (&stream[0], &stream[1]);
        let level = num(v, "level")?;
        require(
            value(v, "codec_name") == self.codec
                && value(v, "time_base") == "1/90000"
                && num(v, "width")? == self.w as i64
                && num(v, "height")? == self.h as i64,
            "video format/dimensions",
        )?;
        let expected_level = match self.codec {
            "av1" => {
                let obus = mdcap_mux::av1::obus(&self.seq);
                mdcap_mux::av1::parse_sequence_header(
                    obus.first()
                        .ok_or_else(|| fail("no sequence header"))?
                        .payload,
                )
                .map_err(|e| fail(&e.to_string()))?
                .level
            }
            "hevc" => {
                let h = mdcap_mux::hevc::access_unit(&self.seq);
                mdcap_mux::hevc::parse_sps(&h.sps[0])
                    .map_err(|e| fail(&e.to_string()))?
                    .level
            }
            _ => {
                let h = mdcap_mux::avc::access_unit(&self.seq);
                h.sps[0][3]
            }
        };
        require(
            level == expected_level as i64
                && value(v, "profile") == if self.codec == "h264" { "High" } else { "Main" }
                && value(v, "pix_fmt") == "yuv420p",
            "encoded profile/level/depth mismatch",
        )?;
        require(
            ["color_space", "color_transfer", "color_primaries"]
                .iter()
                .all(|k| value(v, k) == "bt709")
                && value(v, "color_range") == "tv",
            "decoded colour tags",
        )?;
        require(
            value(a, "codec_name") == "aac"
                && value(a, "profile") == "LC"
                && num(a, "sample_rate")? == 48000
                && num(a, "channels")? == 2
                && value(a, "time_base") == "1/48000",
            "AAC format",
        )?;
        close(num(v, "start_pts")?, e.video[0].pts, "video origin")?;
        close(num(a, "start_pts")?, e.audio[0], "audio start")?;
        close(
            num(v, "duration_ts")?,
            if fragment {
                e.end
            } else {
                e.end - e.video[0].dts
            },
            "video duration",
        )?;
        mux_boxes::inspect(&bytes, self.codec, fragment, &self.seq, expected_level, e)?;
        let packets = probe(
            file,
            &[
                "-show_packets",
                "-show_entries",
                "packet=stream_index,pts,dts,duration,flags,pos,size,data_hash",
                "-show_data_hash",
                "sha256",
            ],
            "packet",
        )?;
        let mut vi = 0;
        let mut ai = 0;
        let mut audio_end = 0;
        for p in packets {
            let pts = num(&p, "pts")?;
            let dts = num(&p, "dts")?;
            if num(&p, "stream_index")? == 0 {
                let f = e.video.get(vi).ok_or_else(|| fail("extra video packet"))?;
                require(
                    !value(&p, "data_hash").is_empty()
                        && hashes
                            .video
                            .get(f.source_index)
                            .is_some_and(|h| h == value(&p, "data_hash")),
                    "encoded picture payload changed",
                )?;
                close(pts, f.pts, "packet PTS")?;
                close(dts, f.dts, "packet DTS")?;
                if vi > 0 {
                    require(
                        pts > e.video[vi - 1].pts && dts > e.video[vi - 1].dts,
                        "non-monotonic video",
                    )?;
                }
                close(num(&p, "duration")?, f.duration, "packet duration")?;
                require(
                    value(&p, "flags").contains('K') == f.key,
                    "packet sync flag vs MFT",
                )?;
                let pos = num(&p, "pos")? as usize;
                let size = num(&p, "size")? as usize;
                let data = bytes
                    .get(pos..pos + size)
                    .ok_or_else(|| fail("packet extent"))?;
                if self.codec == "av1" {
                    let obs = mdcap_mux::av1::obus(data);
                    require(
                        !obs.is_empty()
                            && obs
                                .iter()
                                .all(|o| !matches!(o.kind, 2 | 7 | 8 | 15) && o.header[0] & 2 != 0),
                        "AV1 OBU packaging",
                    )?;
                } else {
                    nals(data, self.codec == "hevc")?;
                }
                vi += 1;
            } else {
                let t = e.audio.get(ai).ok_or_else(|| fail("extra AAC packet"))?;
                require(
                    hashes
                        .audio
                        .get(e.audio_indices[ai])
                        .is_some_and(|h| h == value(&p, "data_hash")),
                    "encoded AAC payload changed",
                )?;
                close(pts, *t, "AAC packet PTS")?;
                close(dts, *t, "AAC packet DTS")?;
                // The stts run across a cut join can differ from a single AAC access unit.
                let next = e.audio.get(ai + 1).copied().unwrap_or(*t + 1024);
                let duration = num(&p, "duration")?;
                close(duration, next - *t, "AAC packet duration")?;
                audio_end = pts + duration;
                ai += 1;
            }
        }
        require(
            vi == e.video.len() && ai == e.audio.len(),
            format!(
                "packet counts {vi}/{} video, {ai}/{} audio",
                e.video.len(),
                e.audio.len()
            ),
        )?;
        require(
            (audio_end as f64 / 48000. - e.end as f64 / 90000.).abs() <= 0.025,
            "A/V endpoints differ by more than 25 ms",
        )?;
        let audio_duration = if fragment {
            audio_end
        } else {
            audio_end - e.audio[0]
        };
        close(
            num(a, "duration_ts")?,
            audio_duration,
            "AAC stream duration",
        )?;
        let frames = probe(
            file,
            &[
                "-select_streams",
                "v:0",
                "-show_frames",
                "-show_entries",
                "frame=pts,key_frame",
            ],
            "frame",
        )?;
        require(
            frames.len() == vi,
            "decoded video count differs from encoder",
        )?;
        for (p, f) in frames.iter().zip(&e.video) {
            close(num(p, "pts")?, f.pts, "decoded PTS")?;
            require(
                (num(p, "key_frame")? != 0) == f.key,
                "decoded key flag vs encoder",
            )?;
        }
        execute(
            "ffmpeg",
            &[
                "-nostdin",
                "-hide_banner",
                "-v",
                "error",
                "-xerror",
                "-err_detect",
                "explode",
                "-hwaccel",
                "cuda",
                "-hwaccel_output_format",
                "cuda",
                "-i",
            ],
            file,
            &[
                "-map",
                "0:v:0",
                "-map",
                "0:a:0",
                "-fps_mode",
                "passthrough",
                "-c:v",
                "wrapped_avframe",
                "-f",
                "null",
                "-",
            ],
        )?;
        let (native, _) = survival::read_video(file, false)?;
        require(native == vi as u64, "MF native video count")?;
        let codec = inventory::CODECS
            .iter()
            .find(|x| x.0 == self.codec)
            .unwrap()
            .1;
        let decoded = match survival::read_video(file, true) {
            Ok((n, _)) => {
                require(n == native, format!("MF decoded {n}, native {native}"))?;
                n.to_string()
            }
            Err(err)
                if err.code() == HRESULT(0xc00d5212u32 as i32)
                    && inventory::decoders(codec)?.is_empty() =>
            {
                "unavailable".into()
            }
            Err(err) => return Err(err),
        };
        let video_end = e.end as f64 / 90_000.;
        let audio_start = e.audio[0] as f64 / 48_000.;
        let delta_ms = (audio_end as f64 / 48_000. - video_end) * 1000.;
        Ok(format!(
            "video={vi} AAC={ai} end={video_end:.6} audio_start={audio_start:.6} av_end_delta_ms={delta_ms:.3} MF_native={native} MF_decoded={decoded} level={level}"
        ))
    }
}
