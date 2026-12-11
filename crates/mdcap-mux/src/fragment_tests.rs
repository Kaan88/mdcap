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
            if rd32(d, tk[0].body) & 0x01_0000 != 0 {
                assert_eq!(names, vec![&b"tfhd"[..], b"tfdt"]);
                let id = rd32(d, tk[0].body + 4);
                assert_eq!(d[tk[1].body], 1);
                trafs.push((id, rd64(d, tk[1].body + 4), Vec::new()));
                continue;
            }
            assert_eq!(names, vec![&b"tfhd"[..], b"tfdt", b"trun"]);
            assert_eq!(rd32(d, tk[0].body) & 0xff_ffff, 0x02_0000);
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
fn a_padded_raster_preserves_its_clean_aperture_through_rewrite() {
    use std::io::Cursor;

    let mut writer = FragmentWriter::new(
        VideoFormat {
            codec: Codec::H264,
            colour: ColourBoxes::default(),
        },
        None,
        Cutting::Caller,
    )
    .unwrap()
    .with_visible_size(1277, 717);
    let input = frames(Codec::H264, 1, 1, 30, false);
    let mut bytes = writer
        .push_video(VideoSample {
            data: &input[0].data,
            time: 0,
            decode_time: None,
            key: true,
            cut_here: true,
        })
        .unwrap();
    bytes.extend(writer.finish(Some(333_333)));
    let scanned = crate::reader_frag::read_fragmented_index(&mut Cursor::new(&bytes)).unwrap();
    let track = scanned.movie.video().unwrap();
    assert_eq!((track.width, track.height), (1277, 717));
    assert_eq!(rd32(&track.entry, 32), (1278 << 16) | 718);
    let clap = tboxes(&track.entry, 86, track.entry.len())
        .into_iter()
        .find(|b| &b.kind == b"clap")
        .expect("sample entry has a clean aperture");
    let fields: Vec<_> = (clap.body..clap.end)
        .step_by(4)
        .map(|p| rd32(&track.entry, p))
        .collect();
    assert_eq!(fields, [1277, 1, 717, 1, u32::MAX, 2, u32::MAX, 2]);

    let rewrite = movie::progressive(&scanned.movie).unwrap();
    let rewritten = rewrite.assemble(&bytes).unwrap();
    let indexed = crate::reader::read_index(&mut Cursor::new(rewritten)).unwrap();
    let progressive = indexed.video().unwrap();
    assert_eq!((progressive.width, progressive.height), (1277, 717));
    assert_eq!(progressive.entry, track.entry);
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
fn caller_cutting_accepts_early_marked_keys() {
    let fr = frames(Codec::H264, 6, 1, 60, false);
    let mut w = FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        None,
        Cutting::Caller,
        0,
    )
    .unwrap();
    let mut file = Vec::new();
    for (i, time) in [0, 1_000_000, 2_000_000, 2_500_000, 5_000_000, 15_000_000]
        .into_iter()
        .enumerate()
    {
        let data = if i == 1 {
            annex_b(&[&[0x41, 1, 2]])
        } else {
            fr[i].data.clone()
        };
        let bytes = w
            .push_video(VideoSample {
                data: &data,
                time,
                decode_time: None,
                key: i != 1,
                cut_here: i != 2,
            })
            .unwrap();
        assert_eq!(bytes.is_empty(), matches!(i, 1 | 2));
        file.extend(bytes);
    }
    file.extend(w.finish(Some(16_000_000)));
    let frags = read_fragments(&file);
    assert_eq!(
        frags.iter().map(|f| f.trafs[0].1).collect::<Vec<_>>(),
        [0, 22_500, 45_000, 135_000]
    );
}

#[test]
fn checkpoint_requires_a_clean_restart_and_preserves_split_aac() {
    let origin = 9_000_000;
    let fr = frames(Codec::H264, 4, 2, 60, false);
    let mut w = FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        Some(&ASC),
        Cutting::Caller,
        origin,
    )
    .unwrap();
    let video = |i: usize, at| VideoSample {
        data: &fr[i].data,
        time: origin + at,
        decode_time: None,
        key: fr[i].key,
        cut_here: false,
    };
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let audio_time = |i: u64| origin + movie::to_100ns(594 + i * 1024, 48_000);
    let pause = audio_time(1) - origin;
    assert!(w.checkpoint(origin).unwrap().is_empty());
    let mut file = w.push_video(video(0, 0)).unwrap();
    assert!(w.push_video(video(1, 170_000)).unwrap().is_empty());
    for i in 0..3 {
        assert_eq!(w.push_audio(aac, audio_time(i)), AudioOutcome::Accepted);
    }
    assert!(w.checkpoint(origin + 170_000).is_err());
    assert!(w.movie().video().unwrap().samples.is_empty());
    file.extend(w.checkpoint(origin + pause).unwrap());
    assert_eq!(w.movie().tracks[1].samples.len(), 1);
    let pause_ticks = movie::from_100ns(pause, VIDEO_TIMESCALE);
    assert_eq!(w.movie().video().unwrap().end(), pause_ticks);
    assert!(w.checkpoint(origin + pause).unwrap().is_empty());
    assert!(w.push_video(video(1, pause)).unwrap().is_empty());
    assert_eq!(w.skipped(), 1);
    assert!(w.push_video(video(2, pause - 1_000)).is_err());
    assert!(w.push_video(video(2, pause)).unwrap().is_empty());
    assert!(w.push_video(video(3, 570_000)).unwrap().is_empty());
    assert_eq!(w.push_audio(aac, audio_time(3)), AudioOutcome::Accepted);
    file.extend(w.checkpoint(audio_time(3)).unwrap());
    file.extend(w.finish(Some(audio_time(3))));
    assert!(w.finish(None).is_empty());
    assert!(w.checkpoint(origin + 950_000).unwrap().is_empty());
    assert_eq!(w.bytes_written(), file.len() as u64);

    let frags = read_fragments(&file);
    assert_eq!(frags.iter().map(|f| f.seq).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(find(&file, &["moov"]).len(), 1);
    assert_eq!(frags[0].trafs[0].1, 0);
    assert_eq!(frags[1].trafs[0].1, pause_ticks);
    assert_eq!(frags[1].trafs[0].2[0].2, FLAGS_SYNC);
    let scanned = crate::scan::scan(&file);
    assert_eq!(scanned.problem, None);
    assert_eq!(scanned.movie.as_ref(), Some(w.movie()));
    assert_eq!(
        scanned.duration_100ns,
        w.movie().video().unwrap().end_100ns()
    );
    assert_eq!(
        w.movie().tracks[1]
            .samples
            .iter()
            .map(|s| (s.time, s.duration))
            .collect::<Vec<_>>(),
        [(594, 1024), (1618, 1024), (2642, 1024)]
    );
}

fn h264_writer(audio: bool) -> FragmentWriter {
    FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        audio.then_some(&ASC),
        Cutting::Caller,
        0,
    )
    .unwrap()
}

fn h264_key() -> Vec<u8> {
    [
        include_bytes!("../tests/fixtures/h264-720.header").as_slice(),
        include_bytes!("../tests/fixtures/h264-720-idr.annexb").as_slice(),
    ]
    .concat()
}

fn key_at(data: &[u8], time: i64) -> VideoSample<'_> {
    VideoSample {
        data,
        time,
        decode_time: None,
        key: true,
        cut_here: false,
    }
}

fn active_time(index: u64) -> i64 {
    movie::to_100ns(index * 1024, 48_000)
}

fn apply_duration_patches(w: &mut FragmentWriter, file: &mut [u8]) -> usize {
    let patches = w.take_video_duration_patches();
    for patch in &patches {
        let offset = patch.offset as usize;
        file[offset..offset + 4].copy_from_slice(&patch.duration.to_be_bytes());
    }
    patches.len()
}

fn late_resume_recording(apply_patches: bool) -> (Vec<u8>, FragmentWriter) {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut w = h264_writer(true);
    let mut file = Vec::new();
    for i in 0..7 {
        if i == 2 {
            file.extend(w.checkpoint(active_time(i)).unwrap());
        }
        if !matches!(i, 2 | 3) {
            let bytes = w
                .push_video(VideoSample {
                    cut_here: i == 5,
                    ..key_at(&key, active_time(i))
                })
                .unwrap();
            let patches = if apply_patches {
                apply_duration_patches(&mut w, &mut file)
            } else {
                w.take_video_duration_patches().len()
            };
            assert_eq!(patches, usize::from(i == 4));
            file.extend(bytes);
        }
        assert_eq!(w.push_audio(aac, active_time(i)), AudioOutcome::Accepted);
    }
    file.extend(w.finish(Some(active_time(7))));
    (file, w)
}

#[test]
fn late_resume_extends_the_checkpoint_and_keeps_recording_both_tracks() {
    let (file, w) = late_resume_recording(true);
    assert_eq!(w.late_resumes(), 1);
    assert_eq!(w.skipped(), 0);
    assert_eq!(w.dropped_audio(), 0);
    let scanned = crate::scan::scan(&file);
    assert_eq!(scanned.problem, None);
    assert_eq!(scanned.movie.as_ref(), Some(w.movie()));
    assert_eq!(scanned.duration_100ns, active_time(7));
    let video = &w.movie().tracks[0];
    let audio = &w.movie().tracks[1];
    assert_eq!(video.samples.len(), 5);
    assert_eq!(video.samples[1].duration, 3 * 1920);
    assert_eq!(video.samples[2].time, 4 * 1920);
    assert_eq!(audio.samples.len(), 7);
    assert!(
        audio
            .samples
            .iter()
            .enumerate()
            .all(|(i, a)| a.time == i as u64 * 1024 && a.duration == 1024)
    );
    let rewritten = movie::progressive(w.movie())
        .unwrap()
        .assemble(&file)
        .unwrap();
    assert_eq!(table_samples(&rewritten, 0)[2].2, 4 * 1920);
}

#[test]
fn resume_still_accepts_video_after_the_duration_field_limit() {
    let key = h264_key();
    let mut w = h264_writer(false);
    let mut file = w.push_video(key_at(&key, 0)).unwrap();
    file.extend(w.checkpoint(400_000).unwrap());
    let resume = movie::to_100ns(u64::from(u32::MAX) + 10_000, VIDEO_TIMESCALE);
    assert!(w.push_video(key_at(&key, resume)).unwrap().is_empty());
    assert_eq!(apply_duration_patches(&mut w, &mut file), 1);
    file.extend(w.finish(Some(resume + 200_000)));
    let scanned = crate::scan::scan(&file);
    let m = scanned.movie.unwrap();
    let video = m.video().unwrap();
    assert_eq!(video.samples.len(), 2);
    assert_eq!(video.samples[0].duration, u32::MAX);
    assert_eq!(video.samples[1].time, u64::from(u32::MAX) + 10_000);
    assert_eq!(w.late_resumes(), 1);
}

#[test]
fn every_byte_cut_recovers_a_checkpoint_with_a_late_resume() {
    let video_times = [0, 1920, 7680, 9600, 11520];
    let audio_times = [0, 1024, 2048, 3072, 4096, 5120, 6144];
    for patched in [false, true] {
        let (file, w) = late_resume_recording(patched);
        let header = one(&file, None, &["moov"]).end;
        let mut boundaries = vec![header];
        boundaries.extend(read_fragments(&file).iter().map(|f| f.end));
        assert_eq!(crate::scan::scan(&file).movie.as_ref(), Some(w.movie()));
        for len in 0..=file.len() {
            let prefix = &file[..len];
            let recovered = crate::scan::scan(prefix);
            let Some(index) = boundaries.iter().rposition(|&end| end <= len) else {
                assert_eq!(recovered.whole_end, 0, "byte {len}");
                assert!(recovered.movie.is_none());
                continue;
            };
            assert_eq!(
                recovered.whole_end as usize, boundaries[index],
                "byte {len}"
            );
            assert_eq!(recovered.fragments, index, "byte {len}");
            let m = recovered.movie.unwrap();
            let v = &m.tracks[0];
            let a = &m.tracks[1];
            let video_end = [0, if patched { 7680 } else { 3840 }, 9600, 13440][index];
            assert_eq!(v.end(), video_end, "byte {len}");
            assert_eq!(
                recovered.duration_100ns,
                movie::to_100ns(video_end, VIDEO_TIMESCALE)
            );
            assert_eq!(
                v.samples.iter().map(|s| s.time).collect::<Vec<_>>(),
                video_times[..[0, 2, 3, 5][index]],
                "byte {len}"
            );
            assert_eq!(
                a.samples.iter().map(|s| s.time).collect::<Vec<_>>(),
                audio_times[..[0, 2, 4, 7][index]],
                "byte {len}"
            );
            assert!(a.samples.iter().all(|s| s.duration == 1024));
            if index > 0 {
                let cut = crate::cut::cut(
                    &m,
                    &[(0, recovered.duration_100ns)],
                    crate::cut::Snap::Inward,
                )
                .unwrap();
                assert!(cut.rewrite.assemble(prefix).is_some(), "byte {len}");
            }
        }
    }
}

#[test]
fn pause_inside_aac_packet_is_rejected_and_retry_keeps_whole_packets() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let origin = 1_234_567;
    let mut w = FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        Some(&ASC),
        Cutting::Caller,
        origin,
    )
    .unwrap();
    let mut file = w.push_video(key_at(&key, origin)).unwrap();
    assert_eq!(w.push_audio(aac, origin), AudioOutcome::Accepted);
    assert_eq!(
        w.push_audio(aac, origin + active_time(1)),
        AudioOutcome::Accepted
    );
    let midpoint = origin + movie::to_100ns(1536, 48_000);
    let retry_time = origin + active_time(2);
    assert_eq!(
        w.checkpoint(midpoint),
        Err(Error::CheckpointInsideAudioPacket {
            checkpoint: 1536,
            packet_start: 1024,
            packet_end: 2048,
            retry_time_100ns: retry_time,
        })
    );
    assert!(w.movie().tracks[0].samples.is_empty());
    assert_eq!(
        w.push_audio(aac, midpoint),
        AudioOutcome::Dropped(AudioDrop::Overlap {
            packet_start: 1536,
            previous_end: 2048
        })
    );
    file.extend(w.checkpoint(retry_time).unwrap());
    file.extend(w.push_video(key_at(&key, retry_time)).unwrap());
    assert_eq!(w.push_audio(aac, retry_time), AudioOutcome::Accepted);
    file.extend(w.finish(Some(origin + active_time(3))));
    let m = crate::scan::scan(&file).movie.unwrap();
    assert_eq!(m.tracks[0].samples[1].time, 3840);
    assert_eq!(
        m.tracks[1]
            .samples
            .iter()
            .map(|s| (s.time, s.duration))
            .collect::<Vec<_>>(),
        [(0, 1024), (1024, 1024), (2048, 1024)]
    );
    assert_eq!(w.dropped_audio(), 1);
}

fn cut_inside_written_aac_packet(w: &mut FragmentWriter) -> Vec<u8> {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut file = w.push_video(key_at(&key, 0)).unwrap();
    for block in 0..3 {
        assert_eq!(
            w.push_audio(aac, active_time(block)),
            AudioOutcome::Accepted
        );
    }
    file.extend(
        w.push_video(VideoSample {
            cut_here: true,
            ..key_at(&key, movie::to_100ns(1536, 48_000))
        })
        .unwrap(),
    );
    file
}

#[test]
fn invalid_held_video_checkpoint_matches_with_or_without_written_aac_history() {
    compare_index_modes(|mut w| {
        let mut file = cut_inside_written_aac_packet(&mut w);
        assert_eq!(w.written_audio_requests.contains(&0), w.keep_full_index);
        assert_eq!(
            w.checkpoint(movie::to_100ns(512, 48_000)),
            Err(Error::Malformed("invalid video checkpoint end"))
        );
        assert_eq!(w.bytes_written(), file.len() as u64);
        assert!(w.take_video_duration_patches().is_empty());
        assert!(w.checkpoint.is_none());
        assert!(w.video.last().unwrap().duration.is_none());
        file.extend(w.checkpoint(active_time(2)).unwrap());
        file
    });
}

#[test]
fn index_tail_keeps_the_written_aac_packet_that_can_straddle_a_checkpoint() {
    let key = h264_key();
    let write = |mut w: FragmentWriter| {
        let mut file = cut_inside_written_aac_packet(&mut w);
        if !w.keep_full_index {
            assert_eq!(w.written_audio_requests, [1024]);
        }
        assert_eq!(
            w.checkpoint(movie::to_100ns(1792, 48_000)),
            Err(Error::CheckpointInsideAudioPacket {
                checkpoint: 1792,
                packet_start: 1024,
                packet_end: 2048,
                retry_time_100ns: active_time(2),
            })
        );
        file.extend(w.checkpoint(active_time(2)).unwrap());
        if !w.keep_full_index {
            assert!(w.written_audio_requests.is_empty());
        }
        file.extend(w.push_video(key_at(&key, active_time(4))).unwrap());
        assert_eq!(apply_duration_patches(&mut w, &mut file), 1);
        file.extend(w.finish(Some(active_time(5))));
        file
    };
    assert_eq!(
        write(h264_writer(true).with_index_tail()),
        write(h264_writer(true))
    );
}

#[test]
fn queued_duplicates_and_committed_overlaps_count_as_dropped_audio() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut w = h264_writer(true);
    w.push_video(key_at(&key, 0)).unwrap();
    assert_eq!(w.push_audio(aac, 0), AudioOutcome::Accepted);
    assert!(matches!(
        w.push_audio(aac, 0),
        AudioOutcome::Dropped(AudioDrop::Overlap { .. })
    ));
    w.checkpoint(active_time(1)).unwrap();
    assert!(matches!(
        w.push_audio(aac, 0),
        AudioOutcome::Dropped(AudioDrop::Overlap { .. })
    ));
    assert_eq!(w.push_audio(aac, active_time(1)), AudioOutcome::Accepted);
    assert_eq!(w.dropped_audio(), 2);
}

#[test]
fn sub_tick_aac_rounding_never_drops_packets_across_origins() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    for (origin, phase) in [
        (0, 0),
        (1, 210),
        (1_370_000, 521),
        (-9_876_543, 619),
        (550_071, 1042),
    ] {
        let mut w = FragmentWriter::new_at(
            VideoFormat {
                codec: Codec::H264,
                colour: Default::default(),
            },
            Some(&ASC),
            Cutting::Caller,
            origin,
        )
        .unwrap();
        let mut file = w.push_video(key_at(&key, origin)).unwrap();
        for k in 0..18 {
            let stamp = origin + phase + k * 1024 * 10_000_000 / 48_000;
            assert_eq!(
                w.push_audio(aac, stamp),
                AudioOutcome::Accepted,
                "origin {origin}, phase {phase}, packet {k}"
            );
        }
        // Exercise the full two-tick tolerance after the phase-jitter sequence.
        let initial_tick = movie::from_100ns(phase, 48_000);
        let nominal_next = initial_tick + 18 * 1024;
        assert_eq!(
            w.push_audio(aac, origin + movie::to_100ns(nominal_next - 2, 48_000)),
            AudioOutcome::Accepted
        );
        assert_eq!(
            w.push_audio(
                aac,
                origin + movie::to_100ns(nominal_next + 1024 - 3, 48_000)
            ),
            AudioOutcome::Dropped(AudioDrop::Overlap {
                packet_start: nominal_next + 1024 - 3,
                previous_end: nominal_next + 1024
            })
        );
        assert_eq!(
            w.push_audio(aac, origin + movie::to_100ns(nominal_next + 1024, 48_000)),
            AudioOutcome::Accepted,
        );
        file.extend(w.finish(Some(origin + active_time(20) + 10_000)));
        let movie = crate::scan::scan(&file).movie.unwrap();
        let sound = &movie.tracks[1].samples;
        assert_eq!(w.dropped_audio(), 1);
        assert_eq!(sound.len(), 20);
        assert!(
            sound
                .iter()
                .enumerate()
                .all(|(i, s)| s.time == initial_tick + i as u64 * 1024 && s.duration == 1024)
        );
    }
}

#[test]
fn clamped_aac_boundary_accepts_queued_and_inflight_packets() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let stamp = |k: i64| 521 + k * 1024 * 10_000_000 / 48_000;
    assert_eq!(stamp(2), 427_187);
    for (origin, in_encoder) in [(0, false), (0, true), (1_070_013, true)] {
        let mut w = FragmentWriter::new_at(
            VideoFormat {
                codec: Codec::H264,
                colour: Default::default(),
            },
            Some(&ASC),
            Cutting::Caller,
            origin,
        )
        .unwrap();
        let mut file = w.push_video(key_at(&key, origin)).unwrap();
        assert_eq!(w.push_audio(aac, origin + stamp(0)), AudioOutcome::Accepted);
        if !in_encoder {
            assert_eq!(w.push_audio(aac, origin + stamp(1)), AudioOutcome::Accepted);
        }
        let checkpoint = origin + stamp(2);
        file.extend(w.checkpoint(checkpoint).unwrap());
        assert_eq!(
            w.movie().tracks[1].samples.len(),
            if in_encoder { 1 } else { 2 }
        );
        if in_encoder {
            assert_eq!(w.push_audio(aac, origin + stamp(1)), AudioOutcome::Accepted);
            file.extend(w.checkpoint(checkpoint).unwrap());
            assert_eq!(w.movie().tracks[1].samples.len(), 2);
        }
        assert_eq!(w.push_audio(aac, checkpoint), AudioOutcome::Accepted);
        file.extend(w.push_video(key_at(&key, checkpoint)).unwrap());
        file.extend(w.finish(Some(origin + stamp(3))));
        let recovered = crate::scan::scan(&file).movie.unwrap();
        assert_eq!(w.dropped_audio(), 0);
        assert_eq!(
            recovered.tracks[1]
                .samples
                .iter()
                .map(|s| (s.time, s.duration))
                .collect::<Vec<_>>(),
            [(3, 1024), (1027, 1024), (2051, 1024)]
        );
    }
}

#[test]
fn whole_pre_pause_aac_arriving_after_resume_key_stays_aligned() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut w = h264_writer(true);
    let mut file = w.push_video(key_at(&key, 0)).unwrap();
    assert_eq!(w.push_audio(aac, 0), AudioOutcome::Accepted);
    for block in 1..3 {
        file.extend(w.push_video(key_at(&key, active_time(block))).unwrap());
    }
    let boundary = active_time(3);
    file.extend(w.checkpoint(boundary).unwrap());
    assert_eq!(w.movie().tracks[1].samples.len(), 1);

    file.extend(w.push_video(key_at(&key, boundary)).unwrap());
    for block in 1..=3 {
        assert_eq!(
            w.push_audio(aac, active_time(block)),
            AudioOutcome::Accepted
        );
    }
    file.extend(w.finish(Some(active_time(4))));

    let recovered = crate::scan::scan(&file);
    assert_eq!(recovered.problem, None);
    assert_eq!(recovered.duration_100ns, active_time(4));
    assert_eq!(recovered.movie.as_ref(), Some(w.movie()));
    assert_eq!(w.dropped_audio(), 0);
    assert_eq!(w.trimmed_audio(), 0);
    for (track, step) in w.movie().tracks.iter().zip([1920, 1024]) {
        assert_eq!(
            track
                .samples
                .iter()
                .map(|s| (s.time, s.duration))
                .collect::<Vec<_>>(),
            (0..4)
                .map(|block| (block * u64::from(step), step))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn late_aac_straddler_drops_without_blocking_resumed_packet() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut w = h264_writer(true);
    let mut file = w.push_video(key_at(&key, 0)).unwrap();
    assert_eq!(w.push_audio(aac, 0), AudioOutcome::Accepted);
    let boundary = active_time(2);
    file.extend(w.checkpoint(boundary).unwrap());
    assert_eq!(
        w.push_audio(aac, movie::to_100ns(1536, 48_000)),
        AudioOutcome::Dropped(AudioDrop::StraddlesCheckpoint {
            packet_start: 1536,
            checkpoint_end: 2048,
        })
    );
    assert_eq!(w.push_audio(aac, active_time(1)), AudioOutcome::Accepted);
    assert_eq!(w.push_audio(aac, boundary), AudioOutcome::Accepted);
    file.extend(w.push_video(key_at(&key, boundary)).unwrap());
    file.extend(w.finish(Some(active_time(3))));
    let m = crate::scan::scan(&file).movie.unwrap();
    assert_eq!(w.dropped_audio(), 1);
    assert_eq!(
        m.tracks[1]
            .samples
            .iter()
            .map(|s| (s.time, s.duration))
            .collect::<Vec<_>>(),
        [(0, 1024), (1024, 1024), (2048, 1024)]
    );
}

fn finish_without_resume_key(mut w: FragmentWriter) -> Vec<u8> {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut file = w.push_video(key_at(&key, 0)).unwrap();
    assert_eq!(w.push_audio(aac, 0), AudioOutcome::Accepted);
    file.extend(w.checkpoint(active_time(1)).unwrap());
    for i in 1..=4 {
        assert_eq!(w.push_audio(aac, active_time(i)), AudioOutcome::Accepted);
    }
    let tail = w.finish(Some(active_time(4)));
    assert_eq!(apply_duration_patches(&mut w, &mut file), 1);
    file.extend(tail);
    let recovered = crate::scan::scan(&file);
    assert_eq!(recovered.duration_100ns, active_time(4));
    let m = recovered.movie.unwrap();
    assert_eq!(m.tracks[0].samples.len(), 1);
    assert_eq!(m.tracks[0].samples[0].duration, 7680);
    assert_eq!(
        m.tracks[1]
            .samples
            .iter()
            .map(|s| s.time)
            .collect::<Vec<_>>(),
        [0, 1024, 2048, 3072]
    );
    assert_eq!(w.dropped_audio(), 0);
    assert_eq!(w.trimmed_audio(), 1);
    file
}

#[test]
fn finish_without_resume_key_keeps_resumed_sound_and_extends_the_picture() {
    compare_index_modes(finish_without_resume_key);
}

#[test]
fn no_pause_files_match_committed_head_byte_for_byte() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    for (off_grid, fragmented, progressive) in [
        (
            false,
            include_bytes!("../tests/fixtures/no-pause-56930bc.fragmented.mp4").as_slice(),
            include_bytes!("../tests/fixtures/no-pause-56930bc.progressive.mp4").as_slice(),
        ),
        (
            true,
            include_bytes!("../tests/fixtures/no-pause-off-grid-56930bc.fragmented.mp4").as_slice(),
            include_bytes!("../tests/fixtures/no-pause-off-grid-56930bc.progressive.mp4")
                .as_slice(),
        ),
    ] {
        let mut w = h264_writer(true);
        let mut bytes = Vec::new();
        for i in 0..4 {
            let time = active_time(i);
            let stamp = if off_grid {
                619 + i as i64 * 1024 * 10_000_000 / 48_000
            } else {
                time
            };
            if i > 0 {
                assert_eq!(w.push_audio(aac, stamp), AudioOutcome::Accepted);
            }
            bytes.extend(
                w.push_video(VideoSample {
                    cut_here: i == 2,
                    ..key_at(&key, time)
                })
                .unwrap(),
            );
            if i == 0 {
                assert_eq!(w.push_audio(aac, stamp), AudioOutcome::Accepted);
            }
        }
        bytes.extend(w.finish(Some(active_time(4))));
        let ordinary = movie::progressive(w.movie())
            .unwrap()
            .assemble(&bytes)
            .unwrap();
        assert_eq!(bytes.as_slice(), fragmented);
        assert_eq!(ordinary.as_slice(), progressive);
    }
}

#[test]
fn clamping_phase_521_keeps_head_payloads_and_repairs_aac_timestamps() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let head = include_bytes!("../tests/fixtures/no-pause-phase-521-56930bc.fragmented.mp4");
    let head_progressive =
        include_bytes!("../tests/fixtures/no-pause-phase-521-56930bc.progressive.mp4");
    let mut w = h264_writer(true);
    let mut bytes = Vec::new();
    for i in 0..4 {
        let time = active_time(i);
        let stamp = 521 + i as i64 * 1024 * 10_000_000 / 48_000;
        if i > 0 {
            assert_eq!(w.push_audio(aac, stamp), AudioOutcome::Accepted);
        }
        bytes.extend(
            w.push_video(VideoSample {
                cut_here: i == 2,
                ..key_at(&key, time)
            })
            .unwrap(),
        );
        if i == 0 {
            assert_eq!(w.push_audio(aac, stamp), AudioOutcome::Accepted);
        }
    }
    bytes.extend(w.finish(Some(active_time(4))));
    let old = crate::scan::scan(head).movie.unwrap();
    let new = crate::scan::scan(&bytes).movie.unwrap();
    assert_eq!(old.tracks[0], new.tracks[0]);
    let audio_timing = |m: &movie::Movie| {
        m.tracks[1]
            .samples
            .iter()
            .map(|s| (s.time, s.duration))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        audio_timing(&old),
        [(3, 1023), (1026, 1024), (2050, 1025), (3075, 1025)]
    );
    assert_eq!(
        audio_timing(&new),
        [(3, 1024), (1027, 1024), (2051, 1024), (3075, 1024)]
    );
    let old_plain = movie::progressive(&old).unwrap().assemble(head).unwrap();
    assert_eq!(old_plain, head_progressive);
    let new_plain = movie::progressive(&new).unwrap().assemble(&bytes).unwrap();
    for (a, b) in [
        (head.as_slice(), bytes.as_slice()),
        (head_progressive.as_slice(), new_plain.as_slice()),
    ] {
        let a_media = find(a, &["mdat"]);
        let b_media = find(b, &["mdat"]);
        assert_eq!(a_media.len(), b_media.len());
        for (x, y) in a_media.iter().zip(&b_media) {
            assert_eq!(&a[x.body..x.end], &b[y.body..y.end]);
        }
    }
    assert_eq!(w.dropped_audio(), 0);
}

#[test]
fn healthy_start_and_end_audio_trims_are_not_drops() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut w = h264_writer(true);
    assert_eq!(w.push_audio(aac, 0), AudioOutcome::Trimmed);
    w.push_video(key_at(&key, 0)).unwrap();
    for i in 0..4 {
        assert_eq!(w.push_audio(aac, active_time(i)), AudioOutcome::Accepted);
    }
    w.finish(Some(active_time(2)));
    assert_eq!(w.push_audio(aac, active_time(4)), AudioOutcome::Trimmed);
    assert_eq!(w.movie().tracks[1].samples.len(), 2);
    assert_eq!(w.dropped_audio(), 0);
    assert_eq!(w.trimmed_audio(), 4);
}
fn active_time_pause_fixture() -> (Vec<u8>, FragmentWriter) {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut w = h264_writer(true);
    let mut file = Vec::new();
    for i in 0..6 {
        let time = active_time(i);
        let resume = matches!(i, 2 | 4);
        if resume {
            file.extend(w.checkpoint(time).unwrap());
        }
        let key_time = if resume { time + 20_000 } else { time };
        file.extend(w.push_video(key_at(&key, key_time)).unwrap());
        assert_eq!(
            w.push_audio(aac, time),
            crate::fragment::AudioOutcome::Accepted
        );
    }
    file.extend(w.finish(Some(active_time(6))));
    (file, w)
}

#[test]
fn pause_resume_keeps_both_tracks_on_active_time() {
    let (file, w) = active_time_pause_fixture();
    let fragments = read_fragments(&file);
    assert_eq!(fragments.len(), 3);
    for (i, fragment) in fragments.iter().enumerate() {
        assert_eq!(fragment.trafs.len(), 2);
        for (track, scale) in [(0, 1920), (1, 1024)] {
            let (_, start, samples) = &fragment.trafs[track];
            assert_eq!(*start, i as u64 * 2 * scale);
            assert_eq!(samples.len(), 2);
            assert!(samples.iter().all(|s| u64::from(s.0) == scale));
        }
    }
    let recovered = crate::scan::scan(&file);
    assert_eq!(recovered.problem, None);
    assert_eq!(recovered.duration_100ns, active_time(6));
    assert_eq!(recovered.movie.as_ref(), Some(w.movie()));
}

#[test]
#[ignore = "requires ffprobe on PATH"]
fn ffprobe_confirms_pause_resume_av_alignment() {
    use crate::cut::{Snap, cut};
    let (file, w) = active_time_pause_fixture();
    let plain = movie::progressive(w.movie())
        .unwrap()
        .assemble(&file)
        .unwrap();
    let torn = &file[..file.len() - 1];
    let recovered = crate::scan::scan(torn);
    assert_eq!(recovered.fragments, 2);
    let rebuilt = movie::progressive(&recovered.movie.unwrap())
        .unwrap()
        .assemble(torn)
        .unwrap();
    let trimmed = cut(w.movie(), &[(active_time(2), active_time(6))], Snap::Inward)
        .unwrap()
        .rewrite
        .assemble(&file)
        .unwrap();
    let temp = TestDir::new();
    for (name, bytes, count) in [
        ("fragmented", file, 6),
        ("progressive", plain, 6),
        ("recovered", rebuilt, 4),
        ("cut", trimmed, 4),
    ] {
        let path = temp.path().join(format!("{name}.mp4"));
        std::fs::write(&path, bytes).unwrap();
        let result = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_streams",
                "-show_packets",
                "-show_entries",
                "stream=start_time:packet=stream_index,pts,dts",
                "-of",
                "compact",
            ])
            .arg(&path)
            .output();
        let result = result.unwrap();
        assert!(
            result.status.success() && result.stderr.is_empty(),
            "{name}"
        );
        let output = String::from_utf8(result.stdout).unwrap();
        let starts: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("stream|"))
            .collect();
        assert_eq!(starts.len(), 2, "{name}");
        assert!(
            starts
                .iter()
                .all(|line| line.split('|').any(|field| field == "start_time=0.000000")),
            "{name}: {starts:?}"
        );
        for (index, step) in [(0, 1920), (1, 1024)] {
            let prefix = format!("packet|stream_index={index}|");
            let timing: Vec<_> = output
                .lines()
                .filter_map(|line| line.strip_prefix(&prefix))
                .map(|fields| fields.split('|').take(2).collect::<Vec<_>>().join("|"))
                .collect();
            let expected: Vec<_> = (0..count)
                .map(|i| {
                    let time = i * step;
                    format!("pts={time}|dts={time}")
                })
                .collect();
            assert_eq!(timing, expected, "{name}, stream {index}");
        }
    }
}

fn compare_index_modes(record: impl Fn(FragmentWriter) -> Vec<u8>) {
    let full = record(h264_writer(true));
    let tail = record(h264_writer(true).with_index_tail());
    assert_eq!(full.len(), tail.len());
    assert!(
        full == tail,
        "full and bounded sample indexes produced different bytes"
    );
}

fn second_checkpoint_recording(mut w: FragmentWriter, resume_block: u64) -> Vec<u8> {
    let key = h264_key();
    let mut file = w.push_video(key_at(&key, 0)).unwrap();
    file.extend(w.checkpoint(active_time(2)).unwrap());
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    assert_eq!(
        w.push_audio(aac, 0),
        crate::fragment::AudioOutcome::Accepted
    );
    file.extend(w.checkpoint(active_time(2)).unwrap());
    for i in 1..4 {
        assert_eq!(
            w.push_audio(aac, active_time(i)),
            crate::fragment::AudioOutcome::Accepted
        );
    }
    let audio_only = w.checkpoint(active_time(4)).unwrap();
    apply_duration_patches(&mut w, &mut file);
    file.extend(audio_only);
    assert!(w.checkpoint(active_time(4)).unwrap().is_empty());
    assert_eq!(
        w.checkpoint(movie::to_100ns(1536, 48_000)),
        Err(Error::Malformed("video checkpoint cannot move backwards"))
    );
    let recovered = crate::scan::scan(&file);
    assert_eq!(recovered.fragments, 3);
    assert_eq!(recovered.duration_100ns, active_time(4));
    assert_eq!(recovered.movie.unwrap().tracks[1].samples.len(), 4);
    let frags = read_fragments(&file);
    assert_eq!(frags[1].trafs.len(), 1);
    assert_eq!((frags[1].trafs[0].0, frags[1].trafs[0].1), (2, 0));
    assert_eq!(frags[2].trafs.len(), 2);
    assert_eq!((frags[2].trafs[0].0, frags[2].trafs[0].1), (1, 7680));
    assert!(frags[2].trafs[0].2.is_empty());
    assert_eq!((frags[2].trafs[1].0, frags[2].trafs[1].1), (2, 1024));
    let resume = w
        .push_video(key_at(&key, active_time(resume_block)))
        .unwrap();
    let late = resume_block > 4;
    assert_eq!(apply_duration_patches(&mut w, &mut file), usize::from(late));
    file.extend(resume);
    for i in 4..=resume_block {
        assert_eq!(w.push_audio(aac, active_time(i)), AudioOutcome::Accepted);
    }
    file.extend(w.finish(Some(active_time(resume_block + 1))));
    assert_eq!(w.late_resumes(), u64::from(late));
    assert_eq!(w.skipped(), 0);
    assert_eq!(
        crate::scan::scan(&file).movie.unwrap().tracks[1]
            .samples
            .len(),
        resume_block as usize + 1
    );
    file
}

#[test]
fn second_checkpoint_advances_video_and_flushes_audio_before_resume() {
    compare_index_modes(|writer| second_checkpoint_recording(writer, 4));
}

#[test]
fn late_resume_after_a_boundary_only_fragment_matches_the_full_index() {
    compare_index_modes(|writer| second_checkpoint_recording(writer, 6));
}

#[test]
fn finish_drops_aac_at_or_after_the_video_end() {
    use crate::cut::{Snap, cut};
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    for paused in [false, true] {
        let end = 426_667;
        let mut w = h264_writer(true);
        let mut file = w.push_video(key_at(&key, 0)).unwrap();
        if paused {
            file.extend(w.checkpoint(end).unwrap());
        }
        for ticks in [0, 1024, 2048, 3072] {
            assert_eq!(
                w.push_audio(aac, movie::to_100ns(ticks, 48_000)),
                crate::fragment::AudioOutcome::Accepted
            );
        }
        file.extend(w.finish(Some(end)));
        let recovered = crate::scan::scan(&file);
        assert_eq!(recovered.duration_100ns, end);
        let index = recovered.movie.unwrap();
        assert_eq!(index.tracks[1].samples.len(), 2);
        assert_eq!(index.tracks[1].end(), 2048);
        let ordinary = movie::progressive(&index).unwrap();
        let full = cut(&index, &[(0, end)], Snap::Inward).unwrap();
        assert_eq!(full.rewrite, ordinary);
    }
}

#[test]
fn paused_finish_keeps_complete_delayed_audio_at_its_exact_boundary() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    // Audio tick 1160 on the input clock would round back to 1159 through video ticks.
    let end = movie::to_100ns(1160, 96_000);
    for first in [133, 135, 136] {
        let mut w = FragmentWriter::new_at(
            VideoFormat {
                codec: Codec::H264,
                colour: Default::default(),
            },
            Some(&[0x10, 0x10]), // AAC-LC, 96 kHz, stereo
            Cutting::Caller,
            0,
        )
        .unwrap();
        let mut file = w.push_video(key_at(&key, 0)).unwrap();
        file.extend(w.checkpoint(end).unwrap());
        assert_eq!(
            w.push_audio(aac, movie::to_100ns(first, 96_000)),
            crate::fragment::AudioOutcome::Accepted
        );
        let second = w.push_audio(aac, movie::to_100ns(first + 1024, 96_000));
        if first == 133 {
            assert!(matches!(
                second,
                AudioOutcome::Dropped(AudioDrop::StraddlesCheckpoint { .. })
            ));
        } else {
            assert_eq!(second, AudioOutcome::Accepted);
        }
        file.extend(w.finish(Some(end)));
        let m = crate::scan::scan(&file).movie.unwrap();
        assert_eq!(m.tracks[1].samples.len(), 1);
        assert_eq!(m.tracks[1].samples[0].time, first);
        assert_eq!(m.tracks[1].samples[0].duration, 1024);
    }
}

#[test]
fn empty_video_boundary_has_no_track_run_with_or_without_sound() {
    let key = h264_key();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    for with_sound in [false, true] {
        let mut w = h264_writer(with_sound);
        let mut file = w.push_video(key_at(&key, 0)).unwrap();
        if with_sound {
            assert_eq!(w.push_audio(aac, 0), AudioOutcome::Accepted);
        }
        file.extend(w.checkpoint(active_time(1)).unwrap());
        if with_sound {
            assert_eq!(w.push_audio(aac, active_time(1)), AudioOutcome::Accepted);
        }
        let tail = w.finish(Some(active_time(2)));
        apply_duration_patches(&mut w, &mut file);
        file.extend(tail);
        let frags = read_fragments(&file);
        assert_eq!(frags.len(), 2);
        assert_eq!(frags[1].trafs.len(), 1 + usize::from(with_sound));
        assert_eq!((frags[1].trafs[0].0, frags[1].trafs[0].1), (1, 3840));
        assert!(frags[1].trafs[0].2.is_empty());
        let recovered = crate::scan::scan(&file);
        assert_eq!(recovered.duration_100ns, active_time(2));
        assert_eq!(recovered.movie.as_ref(), Some(w.movie()));
    }
}

#[test]
fn nominal_finish_fallback_only_applies_to_the_resume_key() {
    let key = h264_key();
    for continued in [false, true] {
        let mut w = h264_writer(false);
        w.push_video(key_at(&key, 0)).unwrap();
        w.push_video(key_at(&key, 100_000)).unwrap();
        w.checkpoint(400_000).unwrap();
        w.push_video(key_at(&key, 420_000)).unwrap();
        if continued {
            w.push_video(key_at(&key, 640_000)).unwrap();
        }
        w.finish(None);
        let v = w.movie().video().unwrap();
        let last = v.samples.last().unwrap();
        if continued {
            assert_eq!((last.time, last.duration), (5760, 2160));
        } else {
            assert_eq!((last.time, last.duration), (3600, NOMINAL_FRAME_DURATION));
        }
    }
}

#[test]
fn resume_only_snaps_the_key_inside_one_nominal_frame() {
    let key = h264_key();
    let mut w = h264_writer(false)
        .with_nominal_frame_duration(300_000)
        .unwrap();
    w.push_video(key_at(&key, 0)).unwrap();
    w.checkpoint(400_000).unwrap();
    assert_eq!(
        w.push_video(key_at(&key, 399_000)),
        Err(Error::ResumeKeyOutsideCheckpoint {
            checkpoint_end: 400_000,
            key_time: 399_000
        })
    );
    assert_eq!(w.skipped(), 1);
    w.push_video(key_at(&key, 700_000)).unwrap();
    w.push_video(key_at(&key, 900_000)).unwrap();
    w.finish(Some(1_200_000));
    let times: Vec<_> = w
        .movie()
        .video()
        .unwrap()
        .samples
        .iter()
        .map(|s| s.time)
        .collect();
    assert_eq!(times, [0, 3600, 8100]);
    assert_eq!(w.skipped(), 1);
}

#[test]
fn one_exact_nominal_frame_late_snaps_at_5994_and_143_fps() {
    let key = h264_key();
    for nominal in [166_833, 69_930] {
        let mut w = h264_writer(false)
            .with_nominal_frame_duration(nominal)
            .unwrap();
        w.push_video(key_at(&key, 0)).unwrap();
        w.checkpoint(400_000).unwrap();
        w.push_video(key_at(&key, 400_000 + nominal)).unwrap();
        w.finish(None);
        assert_eq!(w.late_resumes(), 0);
        assert_eq!(w.movie().video().unwrap().samples[1].time, 3600);
    }
}

#[test]
fn interval_cut_counts_from_the_snapped_resume_time() {
    let key = h264_key();
    let mut w = FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        None,
        Cutting::After(200_000),
        0,
    )
    .unwrap();
    w.push_video(key_at(&key, 0)).unwrap();
    w.checkpoint(400_000).unwrap();
    assert!(w.push_video(key_at(&key, 420_000)).unwrap().is_empty());
    assert!(!w.push_video(key_at(&key, 600_000)).unwrap().is_empty());
    assert_eq!(w.movie().video().unwrap().samples[1].time, 3600);
}

#[test]
fn frames_before_the_first_key_frame_and_after_finish_are_dropped_and_counted() {
    let fr = frames(Codec::H264, 40, 10, 60, false);
    let format = VideoFormat {
        codec: Codec::H264,
        colour: Default::default(),
    };
    let mut w = FragmentWriter::new(format, Some(&ASC), Cutting::After(10_000_000)).unwrap();
    assert_eq!(w.push_audio(&[1, 2, 3], fr[0].time), AudioOutcome::Trimmed);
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
    assert_eq!(w.push_audio(&[5, 5], fr[9].time), AudioOutcome::Trimmed);
    assert_eq!(
        w.push_audio(&[6, 6], fr[11].time),
        crate::fragment::AudioOutcome::Accepted
    );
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
fn recording_rejects_reordered_input_for_every_codec() {
    for codec in [Codec::Av1, Codec::Hevc, Codec::H264] {
        let frames = frames(codec, 3, 3, 60, false);
        let mut w = FragmentWriter::new(
            VideoFormat {
                codec,
                colour: Default::default(),
            },
            None,
            Cutting::Caller,
        )
        .unwrap();
        let key = key_at(&frames[0].data, 0);
        let wrong_dts = VideoSample {
            decode_time: Some(-1),
            ..key
        };
        assert_eq!(w.push_video(wrong_dts), Err(Error::ReorderedVideo));
        assert_eq!(w.bytes_written(), 0);
        let mut bytes = w.push_video(key).unwrap();
        let p = VideoSample {
            key: false,
            ..key_at(&frames[1].data, 200_000)
        };
        bytes.extend(w.push_video(p).unwrap());
        assert_eq!(
            w.push_video(VideoSample { time: 100_000, ..p }),
            Err(Error::ReorderedVideo)
        );
        bytes.extend(w.finish(Some(400_000)));
        assert_eq!(w.skipped(), 2);
        let trun = find(&bytes, &["moof", "traf", "trun"])[0];
        assert_eq!(bytes[trun.body], 0);
        assert_eq!(rd32(&bytes, trun.body) & 0x800, 0);
    }
}

#[test]
fn rejected_sample_drops_dependents_until_an_accepted_key() {
    for codec in [Codec::H264, Codec::Av1] {
        let fr = frames(codec, 3, 3, 60, false);
        let mut w = FragmentWriter::new(
            VideoFormat {
                codec,
                colour: Default::default(),
            },
            None,
            Cutting::Caller,
        )
        .unwrap();
        w.push_video(key_at(&fr[0].data, 0)).unwrap();
        let p = VideoSample {
            key: false,
            ..key_at(&fr[1].data, 200_000)
        };
        w.push_video(p).unwrap();
        let result = if codec == Codec::Av1 {
            w.push_video(VideoSample {
                key: true,
                time: 300_000,
                ..p
            })
        } else {
            w.push_video(VideoSample { time: 100_000, ..p })
        };
        let expected = if codec == Codec::Av1 {
            Error::MissingParameterSets
        } else {
            Error::ReorderedVideo
        };
        assert_eq!(result, Err(expected));
        assert!(
            w.push_video(VideoSample { time: 400_000, ..p })
                .unwrap()
                .is_empty()
        );
        w.push_video(key_at(&fr[0].data, 600_000)).unwrap();
        w.finish(Some(800_000));
        assert_eq!(w.skipped(), 2);
        let times: Vec<_> = w
            .movie()
            .video()
            .unwrap()
            .samples
            .iter()
            .map(|s| s.time)
            .collect();
        assert_eq!(times, [0, 1800, 5400]);
    }
}

#[test]
fn empty_non_key_sample_does_not_discard_following_dependents() {
    let key = h264_key();
    let mut w = h264_writer(false);
    let mut file = w.push_video(key_at(&key, 0)).unwrap();
    for data in [&[][..], &[0, 0, 0, 1, 0x09, 0x10][..]] {
        let empty = VideoSample {
            key: false,
            ..key_at(data, 100_000)
        };
        assert!(w.push_video(empty).unwrap().is_empty());
    }
    let p_frame = [0, 0, 0, 1, 0x41, 0x80];
    let p = VideoSample {
        key: false,
        ..key_at(&p_frame, 200_000)
    };
    file.extend(w.push_video(p).unwrap());
    file.extend(w.finish(Some(400_000)));
    let m = crate::scan::scan(&file).movie.unwrap();
    let v = &m.tracks[0].samples;
    assert_eq!(w.skipped(), 2);
    assert_eq!(
        v.iter().map(|s| (s.time, s.key)).collect::<Vec<_>>(),
        [(0, true), (1800, false)]
    );
}

/// Runs `ffprobe` on a written fragmented file and on its ordinary form, for each codec, when it
/// is on PATH: `cargo test -p mdcap-mux ffprobe -- --ignored`.
#[test]
#[ignore]
fn ffprobe_reads_the_written_files() {
    let temp = TestDir::new();
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let fr = frames(codec, 120, 30, 60, false);
        let (file, w, _) = record(codec, &fr, true, Cutting::After(10_000_000));
        let ordinary = movie::progressive(w.movie())
            .unwrap()
            .assemble(&file)
            .unwrap();
        for (name, bytes) in [("frag", &file), ("plain", &ordinary)] {
            let path = temp.path().join(format!("{codec:?}-{name}.mp4"));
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

fn forced_cut_recording(mut w: FragmentWriter, held_limit: usize) -> Vec<u8> {
    let fr = frames(Codec::H264, 2, 2, 60, false);
    let push = |w: &mut FragmentWriter, i: i64, key: bool| {
        let data = if key { &fr[0].data } else { &fr[1].data };
        w.push_video(VideoSample {
            data,
            time: i * 1000,
            decode_time: None,
            key,
            cut_here: false,
        })
    };
    let mut file = push(&mut w, 0, true).unwrap();
    let mut i = 1;
    while w.video.len() < held_limit {
        file.extend(push(&mut w, i, false).unwrap());
        i += 1;
    }
    if held_limit == MAX_HELD_SAMPLES {
        assert!(push(&mut w, i, false).is_err());
        assert_eq!(
            w.push_audio(&[1, 2, 3], i * 1000),
            AudioOutcome::Dropped(AudioDrop::TooManyHeld)
        );
    }
    // The next key cuts even though the caller never asked to.
    i += 1;
    file.extend(push(&mut w, i, true).unwrap());
    assert_eq!(w.video.len(), 1);
    file.extend(w.finish(None));
    let s = crate::scan::scan(&file);
    assert_eq!((s.problem, s.fragments), (None, 2));
    assert_eq!(
        s.movie.unwrap().video().unwrap().samples.len(),
        held_limit + 1
    );
    file
}

#[test]
fn held_samples_stay_far_below_the_scan_fragment_cap() {
    forced_cut_recording(h264_writer(true), MAX_HELD_SAMPLES);
}

#[test]
fn forced_half_capacity_cut_matches_the_full_index() {
    compare_index_modes(|writer| forced_cut_recording(writer, MAX_HELD_SAMPLES / 2));
}

#[test]
fn independent_parser_reads_s4_codec_entries_in_a_killed_prefix_and_progressive_output() {
    s4_prefix_and_progressive(false);
}

/// The same files through FFprobe: both decode to the pinned presentation times. It fails
/// when FFprobe cannot be run. The live batch lists it with that tool.
#[test]
#[ignore = "requires ffprobe on PATH"]
fn ffprobe_reads_the_s4_killed_prefix_and_progressive_output_at_the_same_times() {
    s4_prefix_and_progressive(true);
}

fn s4_prefix_and_progressive(external: bool) {
    use mp4parse::{CodecType, SampleEntry, VideoCodecSpecific};
    use std::io::Cursor;

    let av1 = include_bytes!("../tests/fixtures/s4-nvidia-av1-key.obu").as_slice();
    let hevc = include_bytes!("../tests/fixtures/s4-nvidia-hevc-key.hevc").as_slice();
    for (codec, frame, expected) in [
        (Codec::Av1, av1, CodecType::AV1),
        (Codec::Hevc, hevc, CodecType::HEVC),
    ] {
        let mut writer = FragmentWriter::new_at(
            VideoFormat {
                codec,
                colour: ColourBoxes {
                    colour: Some(Colour::bt709()),
                    ..Default::default()
                },
            },
            None,
            Cutting::After(10_000_000),
            0,
        )
        .unwrap();
        let mut file = Vec::new();
        // Reuse a real closed key at each checkpoint. Stop writing with one sample held.
        for n in 0..3 {
            let time = 1_370_000 + n * 10_000_000;
            file.extend(
                writer
                    .push_video(VideoSample {
                        data: frame,
                        time,
                        decode_time: Some(time),
                        key: true,
                        cut_here: false,
                    })
                    .unwrap(),
            );
        }
        let inspect = |file: &[u8]| {
            let context =
                mp4parse::read_mp4(&mut Cursor::new(file), mp4parse::ParseStrictness::Normal)
                    .unwrap();
            let [SampleEntry::Video(video)] =
                &context.tracks[0].stsd.as_ref().unwrap().descriptions[..]
            else {
                panic!("missing video sample entry for {codec:?}");
            };
            assert_eq!(video.codec_type, expected);
            assert_eq!((video.width, video.height), (1280, 720));
            match &video.codec_specific {
                VideoCodecSpecific::AV1Config(config) => {
                    assert_eq!((config.profile, config.bit_depth), (0, 8));
                    assert_eq!(
                        config.config_obus(),
                        hex_fixture("0a0c0000004aa67fd9fc00219804")
                    );
                }
                VideoCodecSpecific::HEVCConfig(config) => {
                    // Configuration version, profile idc, four-byte NAL lengths, three arrays.
                    assert_eq!(
                        (config[0], config[1] & 31, config[21] & 3, config[22]),
                        (1, 1, 3, 3)
                    );
                    let mut arrays = &config[23..];
                    // NAL bytes extracted from the S4 Annex B header independently.
                    for (kind, expected) in [
                        (32, "40010c01ffff016000000300900000030000030078ac09"),
                        (
                            33,
                            "420101016000000300900000030000030078a00280802e1f1396b4a421192e301010000003001000000303c080",
                        ),
                        (34, "4401c0f7c0cc90"),
                    ] {
                        assert_eq!(arrays[0], 0x80 | kind);
                        assert_eq!(&arrays[1..3], &[0, 1]);
                        let len = u16::from_be_bytes([arrays[3], arrays[4]]) as usize;
                        assert_eq!(&arrays[5..5 + len], hex_fixture(expected));
                        arrays = &arrays[5 + len..];
                    }
                    assert!(arrays.is_empty());
                }
                other => panic!("unexpected decoder record {other:?}"),
            }
        };
        inspect(&file);
        let index = crate::reader_frag::read_fragmented_index(&mut Cursor::new(&file)).unwrap();
        assert_eq!(index.fragments, 2);
        assert_eq!(index.whole_end, file.len() as u64);
        assert_eq!(index.movie.video().unwrap().end_100ns(), 21_370_000);
        let progressive = movie::progressive(&index.movie)
            .unwrap()
            .assemble(&file)
            .unwrap();
        inspect(&progressive);
        if external {
            check_external_movie_pts(&file, &progressive);
        }
        assert_eq!(
            crate::reader::read_index(&mut Cursor::new(&progressive))
                .unwrap()
                .video()
                .unwrap()
                .samples
                .len(),
            2
        );
        // A third moof with a torn mdat can neither advance the end nor replace the entry.
        let mut tail = writer.finish(Some(31_370_000));
        tail.pop();
        file.extend(tail);
        let recovery = crate::reader_frag::read_fragmented_index(&mut Cursor::new(file)).unwrap();
        assert_eq!(recovery.whole_end, index.whole_end);
        assert_eq!(recovery.movie, index.movie);
    }
}

#[test]
fn configuration_changes_cannot_invalidate_the_flushed_sample_entry() {
    for codec in [Codec::Av1, Codec::Hevc] {
        let [initial, changed] = [false, true].map(|ten| frames(codec, 1, 1, 60, ten).remove(0));
        let mut writer = FragmentWriter::new(
            VideoFormat {
                codec,
                colour: ColourBoxes::default(),
            },
            None,
            Cutting::After(1),
        )
        .unwrap();
        let mut push = |data, time| {
            writer.push_video(VideoSample {
                data,
                time,
                key: true,
                decode_time: Some(time),
                cut_here: false,
            })
        };
        assert!(!push(&initial.data, 0).unwrap().is_empty());
        assert!(matches!(
            push(&changed.data, 10_000_000),
            Err(Error::BadCodecHeader(_))
        ));
        let prefix = push(&initial.data, 20_000_000).unwrap();
        assert_eq!(read_fragments(&prefix).len(), 1);
    }
}

fn check_external_movie_pts(prefix: &[u8], progressive: &[u8]) {
    use std::{ffi::OsString, process::Command};

    // This check never passes by not running: without FFprobe it fails.
    let exe = std::env::var_os("MDCAP_TEST_FFPROBE").unwrap_or_else(|| OsString::from("ffprobe"));
    match Command::new(&exe).arg("-version").output() {
        Ok(output) if output.status.success() => {}
        other => panic!("this test requires ffprobe (MDCAP_TEST_FFPROBE or the path): {other:?}"),
    }
    let temp = TestDir::new();
    for (name, clip) in [("prefix", prefix), ("rewrite", progressive)] {
        let path = temp.path().join(format!("{name}.mp4"));
        std::fs::write(&path, clip).unwrap();
        let out = Command::new(&exe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_frames",
                "-show_entries",
                "frame=best_effort_timestamp",
                "-of",
                "csv=p=0",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            out.status.success() && out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8(out.stdout).unwrap();
        let times: Vec<i64> = stdout
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| line.split(',').next().unwrap().parse().unwrap())
            .collect();
        assert_eq!(times, [12_330, 102_330], "{name}");
    }
}

fn hex_fixture(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    hex.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn conflicting_main10_does_not_publish_an_initialization_segment() {
    let frame = include_bytes!("../tests/fixtures/main10-conflicting-vui.hevc");
    for (full_range, field, actual, expected) in [(false, "range", 1, 0), (true, "transfer", 1, 16)]
    {
        let colour = Colour {
            full_range,
            ..Colour::hdr10()
        };
        let mut writer = FragmentWriter::new(
            VideoFormat {
                codec: Codec::Hevc,
                colour: ColourBoxes {
                    colour: Some(colour),
                    ..Default::default()
                },
            },
            None,
            Cutting::Caller,
        )
        .unwrap();
        assert_eq!(
            writer.push_video(VideoSample {
                data: frame,
                time: 0,
                decode_time: None,
                key: true,
                cut_here: false,
            }),
            Err(Error::ColourConflict(field, actual, expected))
        );
        assert_eq!(writer.bytes_written(), 0);
        assert!(writer.movie().video().is_none());
    }
}

#[test]
fn a_preferred_transfer_that_contradicts_the_file_is_refused_in_hevc_and_plain_h264() {
    let sei = |header: &[u8], messages: &[(u32, &[u8])]| [header, &sei_rbsp(messages)].concat();
    let sdr = Colour::desktop_sdr();
    let hevc_key = |prefix_sei: Option<Vec<u8>>| {
        let (vps, sps, pps) = (hevc_vps(), hevc_sps(64, 64, 8), hevc_pps());
        let mut units = vec![vps, sps, pps];
        units.extend(prefix_sei);
        units.push(vec![0x26, 0x01, 0xaf, 1]);
        annex_b(&units.iter().map(Vec::as_slice).collect::<Vec<_>>())
    };
    let writer = |codec, colour| {
        FragmentWriter::new(
            VideoFormat {
                codec,
                colour: ColourBoxes {
                    colour: Some(colour),
                    ..Default::default()
                },
            },
            None,
            Cutting::Caller,
        )
        .unwrap()
    };
    fn sample(data: &[u8], time: i64, key: bool) -> VideoSample<'_> {
        VideoSample {
            data,
            time,
            decode_time: None,
            key,
            cut_here: false,
        }
    }
    let conflict = |actual, expected| {
        Err(Error::ColourConflict(
            "alternative transfer",
            actual,
            expected,
        ))
    };

    // HEVC: a first key that prefers HLG cannot commit an sRGB or an HDR10 entry.
    for (colour, expected) in [(sdr, 13), (Colour::hdr10(), 16)] {
        let mut hevc = writer(Codec::Hevc, colour);
        let hlg = hevc_key(Some(sei(&[0x4e, 0x01], &[(147, &[18])])));
        assert_eq!(
            hevc.push_video(sample(&hlg, 0, true)),
            conflict(18, expected)
        );
        assert_eq!(hevc.bytes_written(), 0);
        assert!(hevc.movie().video().is_none());
    }
    // One that states the file's transfer, or none, or leaves it unspecified, is taken.
    // A later picture cannot bring the contradiction in either: in a prefix or a suffix
    // SEI, after other messages.
    for (preferred, header) in [
        (None, [0x4e, 0x01]),
        (Some(13), [0x50, 0x01]),
        (Some(2), [0x4e, 0x01]),
    ] {
        let mut hevc = writer(Codec::Hevc, sdr);
        let key = hevc_key(preferred.map(|t| sei(&[0x4e, 0x01], &[(1, &[7]), (147, &[t])])));
        assert!(!hevc.push_video(sample(&key, 0, true)).unwrap().is_empty());
        let agreeing = annex_b(&[
            &sei(&header, &[(5, &[9; 20]), (147, &[13])]),
            &[0x02, 0x01, 0xc0, 1],
        ]);
        assert!(
            hevc.push_video(sample(&agreeing, 10_000_000, false))
                .is_ok()
        );
        let late = annex_b(&[
            &sei(&header, &[(5, &[9; 20]), (147, &[1])]),
            &[0x02, 0x01, 0xc0, 1],
        ]);
        assert_eq!(
            hevc.push_video(sample(&late, 20_000_000, false)),
            conflict(1, 13)
        );
    }
    // An SEI that cannot be read whole is refused: what it prefers is unknown.
    let mut hevc = writer(Codec::Hevc, sdr);
    let torn = hevc_key(Some(vec![0x4e, 0x01, 147, 9, 18, 0x80]));
    assert_eq!(
        hevc.push_video(sample(&torn, 0, true)),
        Err(Error::BadCodecHeader("unreadable HEVC SEI"))
    );
    assert_eq!(hevc.bytes_written(), 0);

    // H.264 outside the recorder's own sRGB path is checked the same way.
    let bt709 = Colour::bt709();
    let avc_key = |preferred: u8| {
        annex_b(&[
            &h264_sps_with_transfer(64, 64, true, Some(1)),
            &h264_pps(),
            &sei(&[0x06], &[(147, &[preferred])]),
            &[0x65, 1],
        ])
    };
    let mut avc = writer(Codec::H264, bt709);
    assert_eq!(
        avc.push_video(sample(&avc_key(18), 0, true)),
        conflict(18, 1)
    );
    assert_eq!(avc.bytes_written(), 0);
    assert!(
        !avc.push_video(sample(&avc_key(1), 0, true))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn h264_encoder_transfer_is_normalized_before_writing_avcc_and_samples() {
    for transfer in [0, 1, 13] {
        let data = annex_b(&[
            &h264_sps_with_transfer(64, 64, true, Some(transfer)),
            &h264_pps(),
            &[0x65, 1],
        ]);
        let mut writer = FragmentWriter::new(
            VideoFormat {
                codec: Codec::H264,
                colour: ColourBoxes {
                    colour: Some(Colour::desktop_sdr()),
                    ..Default::default()
                },
            },
            None,
            Cutting::Caller,
        )
        .unwrap()
        .with_colour_edits();
        let init = writer.push_video(VideoSample {
            data: &data,
            time: 0,
            key: true,
            decode_time: None,
            cut_here: false,
        });
        assert!(
            init.unwrap()
                .windows(15)
                .any(|w| w == b"colrnclx\0\x01\0\x0d\0\x01\0")
        );
        assert_eq!(&writer.movie().video().unwrap().entry[4..8], b"avc3");
        assert_eq!(
            writer.video[0].data,
            avc::length_prefixed(&[
                &h264_sps_with_transfer(64, 64, true, Some(13)),
                &h264_pps(),
                &[0x65, 1],
            ])
        );
    }
}

#[test]
fn wrong_transfer_in_av1_cannot_commit_srgb_entry() {
    let frame = [
        av1_sequence_header_obu(64, 64, false),
        av1_key_frame(64, 64, &[1]),
    ]
    .concat();
    let mut writer = FragmentWriter::new(
        VideoFormat {
            codec: Codec::Av1,
            colour: ColourBoxes {
                colour: Some(Colour::desktop_sdr()),
                ..Default::default()
            },
        },
        None,
        Cutting::Caller,
    )
    .unwrap();
    assert_eq!(
        writer.push_video(VideoSample {
            data: &frame,
            time: 0,
            decode_time: None,
            key: true,
            cut_here: false,
        }),
        Err(Error::ColourConflict("transfer", 1, 13))
    );
    assert_eq!(writer.bytes_written(), 0);
}

#[test]
fn av1_split_key_requires_an_entire_tile_group() {
    let header = [
        av1_sequence_header_obu(64, 64, false),
        obu(3, &av1_key_frame_header(64, 64, 0).finish()),
    ]
    .concat();
    let torn = [header.clone(), vec![0x22, 8, 1]].concat();
    let complete = [header.clone(), obu(4, &[1, 2])].concat();
    let mut writer = FragmentWriter::new(
        VideoFormat {
            codec: Codec::Av1,
            colour: ColourBoxes::default(),
        },
        None,
        Cutting::Caller,
    )
    .unwrap();
    let mut push = |data| {
        writer.push_video(VideoSample {
            data,
            time: 0,
            decode_time: None,
            key: true,
            cut_here: false,
        })
    };
    assert!(matches!(push(&torn), Err(Error::BadCodecHeader(_))));
    assert!(matches!(push(&header), Err(Error::BadCodecHeader(_))));
    assert!(!push(&complete).unwrap().is_empty());
}

#[test]
fn hevc_first_configuration_keeps_unused_pps_and_checks_later_slice_ids() {
    let vps = hevc_vps();
    let sps = hevc_sps(64, 64, 8);
    let pps0 = hevc_pps();
    let pps1 = [0x44, 0x01, 0x58]; // ue(1), ue(0)
    let first = annex_b(&[&vps, &sps, &pps0, &pps1, &[0x26, 1, 0xa0, 1]]);
    let second = annex_b(&[&[0x02, 1, 0xa0, 1]]); // first slice, PPS 1
    let missing = annex_b(&[&[0x02, 1, 0xb0, 1]]); // first slice, PPS 2
    let conflicting = annex_b(&[&[0x44, 0x01, 0x59], &[0x26, 1, 0xa0, 1]]);
    let mut writer = FragmentWriter::new(
        VideoFormat {
            codec: Codec::Hevc,
            colour: ColourBoxes::default(),
        },
        None,
        Cutting::Caller,
    )
    .unwrap();
    let mut push = |data, time, key| {
        writer.push_video(VideoSample {
            data,
            time,
            key,
            decode_time: None,
            cut_here: false,
        })
    };
    let head = push(&first, 0, true).unwrap();
    assert!(head.windows(5).any(|w| w == [0, 3, 0x44, 1, 0x58]));
    assert!(push(&second, 1_000_000, false).is_ok());
    assert!(matches!(
        push(&missing, 2_000_000, false),
        Err(Error::BadCodecHeader(_))
    ));
    assert!(matches!(
        push(&conflicting, 3_000_000, true),
        Err(Error::BadCodecHeader(_))
    ));
}
