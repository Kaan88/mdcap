use super::*;
use crate::entry::{Colour, LightLevel, Mastering};
use crate::test_support::*;

/// One `trun` sample as read by the test parser: (duration, size, flags, cto, absolute offset).
type TSample = (u32, u32, u32, i32, u64);

struct TFrag {
    seq: u32,
    start: usize,
    end: usize,
    trafs: Vec<(u32, u64, Vec<TSample>)>,
}

/// Reads every fragment of a file written by the writer (which uses default-base-is-moof and a
/// data offset in each trun, with all per-sample fields present).
fn read_fragments(d: &[u8]) -> Vec<TFrag> {
    let top = tboxes(d, 0, d.len());
    let mut out = Vec::new();
    for (i, b) in top.iter().enumerate() {
        if &b.kind != b"moof" {
            continue;
        }
        assert_eq!(
            &top[i + 1].kind,
            b"mdat",
            "every moof is followed by its mdat"
        );
        let kids = tboxes(d, b.body, b.end);
        assert_eq!(&kids[0].kind, b"mfhd");
        let seq = rd32(d, kids[0].body + 4);
        let mut trafs = Vec::new();
        for t in kids.iter().filter(|k| &k.kind == b"traf") {
            let tk = tboxes(d, t.body, t.end);
            let names: Vec<&[u8]> = tk.iter().map(|k| &k.kind[..]).collect();
            assert_eq!(names, vec![&b"tfhd"[..], b"tfdt", b"trun"]);
            assert_eq!(
                rd32(d, tk[0].body) & 0xff_ffff,
                0x02_0000,
                "default-base-is-moof only"
            );
            let id = rd32(d, tk[0].body + 4);
            assert_eq!(d[tk[1].body], 1, "tfdt version 1");
            let tfdt = rd64(d, tk[1].body + 4);
            let r = tk[2].body;
            let flags = rd32(d, r) & 0xff_ffff;
            assert_eq!(flags & 0x701, 0x701);
            let with_cto = flags & 0x800 != 0;
            let n = rd32(d, r + 4) as usize;
            let mut off = b.start as u64 + rd32(d, r + 8) as u64;
            let mut p = r + 12;
            let mut s = Vec::new();
            for _ in 0..n {
                let (dur, size, fl) = (rd32(d, p), rd32(d, p + 4), rd32(d, p + 8));
                p += 12;
                let cto = if with_cto {
                    p += 4;
                    rd32(d, p - 4) as i32
                } else {
                    0
                };
                s.push((dur, size, fl, cto, off));
                off += size as u64;
            }
            assert_eq!(p, tk[2].end, "trun has no trailing bytes");
            trafs.push((id, tfdt, s));
        }
        out.push(TFrag {
            seq,
            start: b.start,
            end: top[i + 1].end,
            trafs,
        });
    }
    out
}

#[test]
fn every_codec_writes_a_header_then_fragments_that_start_on_key_frames_and_point_at_their_bytes() {
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let fr = frames(codec, 200, 30, 60, false);
        let (file, w, aud) = record(codec, &fr, true, Cutting::After(10_000_000));
        assert_eq!(w.bytes_written(), file.len() as u64);
        let top = tboxes(&file, 0, file.len());
        assert_eq!(&top[0].kind, b"ftyp");
        assert_eq!(&top[1].kind, b"moov");
        let ftyp = &file[top[0].body..top[0].end];
        assert_eq!(&ftyp[..4], b"isom");
        assert!(ftyp.chunks(4).any(|c| c == b"iso6"));
        assert_eq!(ftyp.chunks(4).any(|c| c == b"av01"), codec == Codec::Av1);
        assert_eq!(find(&file, &["moov", "mvex", "trex"]).len(), 2);
        let entry = find(&file, &["moov", "trak", "mdia", "minf", "stbl", "stsd"]);
        assert_eq!(entry.len(), 2);
        let ve = tboxes(&file, entry[0].body + 8, entry[0].end)[0];
        let (kind, cfg) = match codec {
            Codec::H264 => (b"avc1", b"avcC"),
            Codec::Hevc => (b"hvc1", b"hvcC"),
            Codec::Av1 => (b"av01", b"av1C"),
        };
        assert_eq!(&ve.kind, kind);
        assert_eq!(&tboxes(&file, ve.body + 78, ve.end)[0].kind, cfg);
        assert_eq!(
            (
                rd32(&file, ve.body + 24) >> 16,
                rd32(&file, ve.body + 24) & 0xffff
            ),
            (1278, 718)
        );
        let ae = tboxes(&file, entry[1].body + 8, entry[1].end)[0];
        assert_eq!(&ae.kind, b"mp4a");

        let frags = read_fragments(&file);
        assert!(
            frags.len() >= 4,
            "about a second each over {} frames",
            fr.len()
        );
        assert_eq!(frags.last().unwrap().end, file.len());
        let (mut vi, mut ai) = (0, 0);
        let mut next_tfdt = [0u64, 0];
        for (k, f) in frags.iter().enumerate() {
            assert_eq!(f.seq, k as u32 + 1);
            for (id, tfdt, s) in &f.trafs {
                let ti = *id as usize - 1;
                if k > 0 || ti == 0 {
                    assert_eq!(
                        *tfdt, next_tfdt[ti],
                        "fragments follow each other without gaps"
                    );
                }
                next_tfdt[ti] = tfdt + s.iter().map(|x| x.0 as u64).sum::<u64>();
                for (j, &(_, size, fl, _, off)) in s.iter().enumerate() {
                    let bytes = &file[off as usize..off as usize + size as usize];
                    assert!(off as usize >= f.start && off as usize + (size as usize) <= f.end);
                    if ti == 0 {
                        assert_eq!(bytes, &fr[vi].expected[..], "{codec:?} video sample {vi}");
                        assert_eq!(fl == FLAGS_SYNC, fr[vi].key);
                        if j == 0 {
                            assert!(fr[vi].key, "a fragment starts on a key frame");
                        }
                        vi += 1;
                    } else {
                        assert_eq!(bytes, &aud[ai].0[..]);
                        assert_eq!(fl, FLAGS_SYNC);
                        ai += 1;
                    }
                }
            }
        }
        assert_eq!(
            (vi, ai),
            (fr.len(), aud.len()),
            "every sample is written once"
        );
        // Every fragment but the last spans at least a second of video.
        for f in &frags[..frags.len() - 1] {
            let d: u64 = f.trafs[0].2.iter().map(|x| x.0 as u64).sum();
            assert!(d >= VIDEO_TIMESCALE as u64, "{d}");
        }
    }
}

#[test]
fn irregular_times_become_per_sample_durations_with_no_drift() {
    let fr = frames(Codec::H264, 120, 30, 143, false);
    let (_, w, _) = record(Codec::H264, &fr, false, Cutting::After(10_000_000));
    let v = &w.movie().tracks[0];
    let t0 = fr[0].time;
    for (i, s) in v.samples.iter().enumerate() {
        assert_eq!(s.time, movie::from_100ns(fr[i].time - t0, VIDEO_TIMESCALE));
        let next = v
            .samples
            .get(i + 1)
            .map_or(s.time + s.duration as u64, |n| n.time);
        assert_eq!(s.time + s.duration as u64, next);
    }
    let last = v.samples.last().unwrap();
    assert_eq!(
        v.end(),
        movie::from_100ns(fr.last().unwrap().time + 166_666 - t0, VIDEO_TIMESCALE)
    );
    assert!(last.duration > 0);
    // A still screen shows as a long duration.
    assert!(v.samples[4].duration > 2 * v.samples[3].duration);
}

#[test]
fn the_records_kept_while_writing_point_at_the_sample_bytes() {
    let fr = frames(Codec::Av1, 90, 20, 30, false);
    let (file, w, aud) = record(Codec::Av1, &fr, true, Cutting::After(5_000_000));
    let m = w.movie();
    assert_eq!(m.tracks[0].samples.len(), fr.len());
    assert_eq!(m.tracks[1].samples.len(), aud.len());
    for (s, f) in m.tracks[0].samples.iter().zip(&fr) {
        assert_eq!(
            &file[s.offset as usize..][..s.size as usize],
            &f.expected[..]
        );
        assert_eq!(s.key, f.key);
    }
    for (s, a) in m.tracks[1].samples.iter().zip(&aud) {
        assert_eq!(&file[s.offset as usize..][..s.size as usize], &a.0[..]);
        assert_eq!(s.time, movie::from_100ns(a.1 - fr[0].time, 48_000));
    }
}

#[test]
fn with_caller_cutting_a_fragment_ends_only_where_the_caller_says() {
    let fr = frames(Codec::Hevc, 100, 10, 60, false);
    let (file, _, _) = record(Codec::Hevc, &fr, false, Cutting::Caller);
    assert_eq!(read_fragments(&file).len(), 10);
    // With After(0) every key frame cuts as well.
    let (file, _, _) = record(Codec::Hevc, &fr, false, Cutting::After(0));
    assert_eq!(read_fragments(&file).len(), 10);
    // A key frame without cut_here does not cut.
    let format = VideoFormat {
        codec: Codec::Hevc,
        colour: Default::default(),
    };
    let mut w = FragmentWriter::new(format, None, Cutting::Caller).unwrap();
    let mut file = Vec::new();
    for f in &fr {
        let s = VideoSample {
            data: &f.data,
            time: f.time,
            decode_time: None,
            key: f.key,
            cut_here: false,
        };
        file.extend(w.push_video(s).unwrap());
    }
    file.extend(w.finish(None));
    assert_eq!(read_fragments(&file).len(), 1);
}

#[test]
fn frames_before_the_first_key_frame_and_after_finish_are_dropped_and_counted() {
    let fr = frames(Codec::H264, 40, 10, 60, false);
    let format = VideoFormat {
        codec: Codec::H264,
        colour: Default::default(),
    };
    let mut w = FragmentWriter::new(format, Some(&ASC), Cutting::After(10_000_000)).unwrap();
    w.push_audio(&[1, 2, 3], fr[0].time);
    let mut file = Vec::new();
    for f in &fr[3..] {
        let s = VideoSample {
            data: &f.data,
            time: f.time,
            decode_time: None,
            key: f.key,
            cut_here: false,
        };
        file.extend(w.push_video(s).unwrap());
    }
    assert_eq!(w.skipped(), 7);
    assert_eq!(&file[4..8], b"ftyp");
    w.push_audio(&[5, 5], fr[9].time);
    w.push_audio(&[6, 6], fr[11].time);
    file.extend(w.finish(None));
    assert!(w.finish(None).is_empty());
    let s = VideoSample {
        data: &fr[30].data,
        time: fr[39].time + 1,
        decode_time: None,
        key: true,
        cut_here: true,
    };
    assert!(w.push_video(s).unwrap().is_empty());
    assert_eq!(w.skipped(), 8);
    // Sound from before the first key frame is not in the file; sound after it is.
    assert_eq!(w.movie().tracks[1].samples.len(), 1);
    assert_eq!(w.movie().tracks[0].samples.len(), 30);
    // A writer that never saw a key frame writes nothing.
    let mut w = FragmentWriter::new(format, None, Cutting::Caller).unwrap();
    assert!(w.finish(Some(5)).is_empty());
}

#[test]
fn bad_first_key_frames_and_bad_sound_configs_are_errors() {
    let format = VideoFormat {
        codec: Codec::H264,
        colour: Default::default(),
    };
    assert_eq!(
        FragmentWriter::new(format, Some(&[0x2b, 0x92]), Cutting::Caller).err(),
        Some(Error::BadAudioConfig)
    );
    let mut w = FragmentWriter::new(format, None, Cutting::Caller).unwrap();
    let no_params = annex_b(&[&[0x65, 1, 2]]);
    let s = VideoSample {
        data: &no_params,
        time: 0,
        decode_time: None,
        key: true,
        cut_here: false,
    };
    assert_eq!(w.push_video(s), Err(Error::MissingParameterSets));
    let bad = annex_b(&[&[0x67, 66], &h264_pps(), &[0x65, 1]]);
    assert!(w.push_video(VideoSample { data: &bad, ..s }).is_err());
    assert_eq!(w.skipped(), 2);
    let empty = annex_b(&[&[0x09, 0xf0], &h264_sps(64, 64, false), &h264_pps()]);
    assert!(
        !w.push_video(VideoSample { data: &empty, ..s })
            .unwrap()
            .is_empty(),
        "the header still comes"
    );
    assert_eq!(w.skipped(), 3);
}

#[test]
fn hdr10_puts_colour_mastering_and_light_level_boxes_in_the_sample_entry() {
    let m = Mastering {
        primaries: [(1, 2), (3, 4), (5, 6)],
        white_point: (7, 8),
        max_luminance: 9,
        min_luminance: 10,
    };
    let colour = ColourBoxes {
        colour: Some(Colour::hdr10()),
        mastering: Some(m),
        light: Some(LightLevel {
            max_content: 1,
            max_frame_average: 2,
        }),
    };
    for codec in [Codec::Hevc, Codec::Av1] {
        let fr = frames(codec, 5, 5, 60, true);
        let mut w =
            FragmentWriter::new(VideoFormat { codec, colour }, None, Cutting::Caller).unwrap();
        let s = VideoSample {
            data: &fr[0].data,
            time: 0,
            decode_time: None,
            key: true,
            cut_here: false,
        };
        let head = w.push_video(s).unwrap();
        let stsd = find(&head, &["moov", "trak", "mdia", "minf", "stbl", "stsd"])[0];
        let ve = tboxes(&head, stsd.body + 8, stsd.end)[0];
        let kids: Vec<[u8; 4]> = tboxes(&head, ve.body + 78, ve.end)
            .iter()
            .map(|b| b.kind)
            .collect();
        assert_eq!(&kids[1..], &[*b"colr", *b"mdcv", *b"clli"]);
        let colr = tboxes(&head, ve.body + 78, ve.end)[1];
        assert_eq!(
            &head[colr.body..colr.end],
            &[b'n', b'c', b'l', b'x', 0, 9, 0, 16, 0, 9, 0]
        );
    }
}

#[test]
fn b_frames_write_signed_composition_offsets_in_a_version_1_trun() {
    let fr = frames(Codec::H264, 12, 6, 30, false);
    let format = VideoFormat {
        codec: Codec::H264,
        colour: Default::default(),
    };
    let mut w = FragmentWriter::new(format, None, Cutting::Caller).unwrap();
    let mut file = Vec::new();
    let step = 333_333;
    for (i, f) in fr.iter().enumerate() {
        let dts = i as i64 * step;
        let pts = dts + if i % 2 == 1 { 2 * step } else { step };
        let s = VideoSample {
            data: &f.data,
            time: pts,
            decode_time: Some(dts),
            key: f.key,
            cut_here: f.key,
        };
        file.extend(w.push_video(s).unwrap());
    }
    file.extend(w.finish(None));
    let frags = read_fragments(&file);
    assert_eq!(frags.len(), 2);
    let trun = find(&file, &["moof", "traf", "trun"])[0];
    assert_eq!(file[trun.body], 1);
    let ctos: Vec<i32> = frags[0].trafs[0].2.iter().map(|x| x.3).collect();
    assert_eq!(ctos, vec![3000, 6000, 3000, 6000, 3000, 6000]);
    assert!(
        w.movie().tracks[0]
            .samples
            .iter()
            .all(|s| s.duration == 3000)
    );
}

/// Runs `ffprobe` on a written fragmented file and on its ordinary form, for each codec, when it
/// is on PATH: `cargo test -p mdcap-mux ffprobe -- --ignored`. The files go to the system's
/// temporary folder. Not run here: ffprobe was not on PATH when this was written.
#[test]
#[ignore]
fn ffprobe_reads_the_written_files() {
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let fr = frames(codec, 120, 30, 60, false);
        let (file, w, _) = record(codec, &fr, true, Cutting::After(10_000_000));
        let ordinary = movie::progressive(w.movie())
            .unwrap()
            .assemble(&file)
            .unwrap();
        for (name, bytes) in [("frag", &file), ("plain", &ordinary)] {
            let path = std::env::temp_dir().join(format!("mdcap-mux-{codec:?}-{name}.mp4"));
            std::fs::write(&path, bytes).unwrap();
            let out = std::process::Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=codec_name,nb_read_packets",
                    "-count_packets",
                ])
                .arg(&path)
                .output()
                .expect("ffprobe on PATH");
            let text = String::from_utf8_lossy(&out.stdout);
            println!(
                "{codec:?} {name}: {text} {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success());
            assert!(text.contains(&format!("nb_read_packets={}", fr.len())));
        }
    }
}
