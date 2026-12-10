use super::*;
use crate::bits::Out;
use crate::cut::{Snap, cut};
use crate::fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample};
use crate::movie::{self, progressive};
use crate::test_support::*;

/// The end offsets of the header and of every fragment, read with the test parser.
fn ends(file: &[u8]) -> (usize, Vec<usize>) {
    let top = tboxes(file, 0, file.len());
    let header = top.iter().find(|b| &b.kind == b"moov").unwrap().end;
    let frags = top
        .iter()
        .filter(|b| &b.kind == b"mdat")
        .map(|b| b.end)
        .collect();
    (header, frags)
}

#[test]
fn a_whole_file_reads_back_as_the_records_the_writer_kept() {
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let fr = frames(codec, 150, 30, 60, false);
        let (file, w, _) = record(codec, &fr, true, Cutting::After(10_000_000));
        let s = scan(&file);
        assert_eq!(s.problem, None);
        assert_eq!(s.whole_end, file.len() as u64);
        assert_eq!(s.fragments, ends(&file).1.len());
        assert_eq!(s.movie.as_ref(), Some(w.movie()));
        assert_eq!(s.duration_100ns, w.movie().tracks[0].end_100ns());
        let span = fr.last().unwrap().time + 166_666 - fr[0].time;
        assert!(
            (s.duration_100ns - span).abs() < 200,
            "{} vs {span}",
            s.duration_100ns
        );
    }
}

#[test]
fn a_file_cut_off_at_any_byte_reports_only_whole_fragments() {
    let fr = frames(Codec::H264, 75, 15, 60, false);
    let (file, _, _) = record(Codec::H264, &fr, true, Cutting::After(2_000_000));
    let (header, frag_ends) = ends(&file);
    assert!(frag_ends.len() >= 5);
    for cut in 0..=file.len() {
        let s = scan(&file[..cut]);
        let whole = frag_ends.iter().filter(|&&e| e <= cut).count();
        assert_eq!(s.fragments, whole, "cut at {cut}");
        let expect_end = if cut < header {
            0
        } else if whole == 0 {
            header
        } else {
            frag_ends[whole - 1]
        };
        assert_eq!(s.whole_end, expect_end as u64, "cut at {cut}");
        assert_eq!(s.movie.is_some(), cut >= header);
        assert_eq!(
            s.problem.is_none(),
            cut == expect_end && cut > 0,
            "cut at {cut}: {:?}",
            s.problem
        );
        if let Some(m) = &s.movie {
            for t in &m.tracks {
                for x in &t.samples {
                    assert!(x.offset + x.size as u64 <= s.whole_end);
                }
            }
        }
    }
}

#[test]
fn every_byte_of_a_checkpoint_and_audio_tail_recovers_and_rewrites() {
    let key = [
        include_bytes!("../tests/fixtures/h264-720.header").as_slice(),
        include_bytes!("../tests/fixtures/h264-720-idr.annexb").as_slice(),
    ]
    .concat();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut w = FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        Some(&ASC),
        Cutting::Caller,
        0,
    )
    .unwrap();
    let mut file = w
        .push_video(VideoSample {
            data: &key,
            time: 0,
            decode_time: None,
            key: true,
            cut_here: false,
        })
        .unwrap();
    let header = file.len();
    let init_movie = w.movie().clone();
    let pause = movie::to_100ns(2642, 48_000);
    assert_eq!(
        w.push_audio(aac, movie::to_100ns(594, 48_000)),
        crate::fragment::AudioOutcome::Accepted
    );
    file.extend(w.checkpoint(pause).unwrap());
    let checkpoint = file.len();
    let checkpoint_movie = w.movie().clone();
    assert_eq!(checkpoint_movie.tracks[1].samples.len(), 1);
    let sealed_end = checkpoint_movie.video().unwrap().end_100ns();
    // Stop while paused. The encoder delivered one more whole packet through the pause.
    assert_eq!(
        w.push_audio(aac, movie::to_100ns(1618, 48_000)),
        crate::fragment::AudioOutcome::Accepted
    );
    assert_eq!(
        w.push_audio(aac, movie::to_100ns(2642, 48_000)),
        crate::fragment::AudioOutcome::Accepted
    );
    file.extend(w.finish(Some(pause)));
    assert_eq!(ends(&file), (header, vec![checkpoint, file.len()]));
    assert_eq!(w.movie().tracks[1].samples.len(), 2);

    for len in 0..=file.len() {
        let prefix = &file[..len];
        let scanned = scan(prefix);
        let (whole_end, fragments, expected) = if len == file.len() {
            (len, 2, Some(w.movie()))
        } else if len >= checkpoint {
            (checkpoint, 1, Some(&checkpoint_movie))
        } else if len >= header {
            (header, 0, Some(&init_movie))
        } else {
            (0, 0, None)
        };
        assert_eq!(scanned.whole_end, whole_end as u64, "byte {len}");
        assert_eq!(scanned.fragments, fragments, "byte {len}");
        assert_eq!(scanned.movie.as_ref(), expected, "byte {len}");
        assert_eq!(
            scanned.duration_100ns,
            if fragments > 0 { sealed_end } else { 0 }
        );
        assert_eq!(scanned.problem.is_none(), len > 0 && len == whole_end);
        let Some(index) = scanned.movie.filter(|_| fragments > 0) else {
            continue;
        };
        let plain = progressive(&index).unwrap().assemble(prefix).unwrap();
        assert_eq!(tboxes(&plain, 0, plain.len())[1].kind, *b"moov");
        for (i, track) in index.tracks.iter().enumerate() {
            let samples = table_samples(&plain, i);
            assert_eq!(samples.len(), track.samples.len());
            for ((offset, size, time, key), s) in samples.into_iter().zip(&track.samples) {
                assert_eq!(
                    (size, time, key),
                    (s.size, s.time - track.samples[0].time, s.key)
                );
                assert_eq!(
                    &plain[offset as usize..][..size as usize],
                    &prefix[s.offset as usize..][..s.size as usize]
                );
            }
        }
        let kept = cut(&index, &[(0, sealed_end)], Snap::Inward).unwrap();
        assert_eq!(kept.kept, [(0, sealed_end)]);
        let trimmed = kept.rewrite.assemble(prefix).unwrap();
        let audio = table_samples(&trimmed, 1);
        // The cut keeps AAC packets starting in the kept video interval.
        assert_eq!(audio.len(), fragments);
        assert!(
            audio.iter().all(|&(offset, size, _, _)| {
                &trimmed[offset as usize..][..size as usize] == aac
            })
        );
    }
}

#[test]
fn a_recovered_file_truncated_at_the_reported_end_becomes_a_playable_ordinary_file() {
    let fr = frames(Codec::Av1, 120, 20, 60, false);
    let (file, _, aud) = record(Codec::Av1, &fr, true, Cutting::After(5_000_000));
    let (_, frag_ends) = ends(&file);
    let cut = frag_ends[1] + 100;
    let s = scan(&file[..cut]);
    assert_eq!(s.whole_end, frag_ends[1] as u64);
    let kept = &file[..s.whole_end as usize];
    let again = scan(kept);
    assert_eq!(again.problem, None);
    let m = again.movie.unwrap();
    let r = progressive(&m).unwrap();
    let out = r.assemble(kept).unwrap();
    let vs = table_samples(&out, 0);
    assert_eq!(vs.len(), m.tracks[0].samples.len());
    for (i, v) in vs.iter().enumerate() {
        assert_eq!(&out[v.0 as usize..][..v.1 as usize], &fr[i].expected[..]);
    }
    for (i, a) in table_samples(&out, 1).iter().enumerate() {
        assert_eq!(&out[a.0 as usize..][..a.1 as usize], &aud[i].0[..]);
    }
}

#[test]
fn the_pull_walk_reads_only_headers_and_never_the_media_data() {
    let fr = frames(Codec::Hevc, 120, 30, 60, false);
    let (file, _, _) = record(Codec::Hevc, &fr, false, Cutting::After(10_000_000));
    let mut s = Scan::new(file.len() as u64);
    let mut read = 0u64;
    while let Need::Read { offset, len } = s.need() {
        read += len;
        s.supply(&file[offset as usize..(offset + len) as usize]);
    }
    let media: u64 = find(&file, &["mdat"])
        .iter()
        .map(|b| (b.end - b.body) as u64)
        .sum();
    assert!(
        read + media / 2 < file.len() as u64,
        "read {read} of {}",
        file.len()
    );
    assert_eq!(s.result().fragments, ends(&file).1.len());
    // Supplying too few bytes ends the walk; supplying after the end does nothing.
    let mut s = Scan::new(file.len() as u64);
    s.supply(&file[..16]);
    s.supply(&file[..5]);
    assert_eq!(s.need(), Need::Done);
    assert!(s.result().problem.is_some());
    s.supply(&file);
    assert_eq!(s.result().fragments, 0);
}

#[test]
fn nonsense_and_empty_input_give_no_movie_and_no_panic() {
    assert_eq!(scan(&[]).problem, Some("the file is empty"));
    let mut x = 12345u32;
    for len in [1usize, 7, 8, 16, 100, 1000] {
        let d: Vec<u8> = (0..len)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (x >> 16) as u8
            })
            .collect();
        let s = scan(&d);
        assert!(s.movie.is_none() && s.whole_end == 0);
    }
    // A fragment before any header.
    let fr = frames(Codec::H264, 30, 10, 60, false);
    let (file, _, _) = record(Codec::H264, &fr, false, Cutting::After(1));
    let (header, _) = ends(&file);
    let s = scan(&file[header..]);
    assert_eq!(s.problem, Some("a fragment comes before the header"));
    // A damaged trun count.
    let mut bad = file.clone();
    let trun = find(&bad, &["moof", "traf", "trun"])[0];
    bad[trun.body + 4..trun.body + 8].copy_from_slice(&[0x7f, 0, 0, 0]);
    let s = scan(&bad);
    assert_eq!((s.fragments, s.whole_end), (0, header as u64));
}

#[test]
fn default_sample_fields_and_an_implicit_data_offset_are_read_as_the_spec_says() {
    // The writer's header, then a hand-made fragment: tfhd with default duration, size and
    // flags; a trun with only a first-sample-flags field and no data offset, so the data
    // starts at the moof (default-base-is-moof) ... which is wrong, so use an explicit base.
    let fr = frames(Codec::H264, 1, 1, 60, false);
    let (file, _, _) = record(Codec::H264, &fr, false, Cutting::Caller);
    let (header, _) = ends(&file);
    let mut f = file[..header].to_vec();
    let moof_at = f.len() as u64;
    let mut o = Out::new();
    let moof = o.open(b"moof");
    let b = o.open_full(b"mfhd", 0, 0);
    o.u32(1);
    o.close(b);
    let traf = o.open(b"traf");
    let b = o.open_full(b"tfhd", 0, 0x1 | 0x8 | 0x10 | 0x20);
    o.u32(1);
    let base_at = o.buf.len();
    o.u64(0);
    o.u32(1500);
    o.u32(4);
    o.u32(0x0101_0000);
    o.close(b);
    let b = o.open_full(b"tfdt", 0, 0);
    o.u32(9000);
    o.close(b);
    let b = o.open_full(b"trun", 0, 0x4);
    o.u32(3);
    o.u32(0x0200_0000);
    o.close(b);
    o.close(traf);
    o.close(moof);
    let data_at = moof_at + o.buf.len() as u64 + 8;
    o.buf[base_at..base_at + 8].copy_from_slice(&data_at.to_be_bytes());
    o.u32(8 + 12);
    o.bytes(b"mdat");
    o.bytes(&[1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3]);
    f.extend_from_slice(&o.buf);
    let s = scan(&f);
    assert_eq!(s.problem, None);
    let v = &s.movie.unwrap().tracks[0];
    let got: Vec<(u64, u32, u64, u32, bool)> = v
        .samples
        .iter()
        .map(|x| (x.offset, x.size, x.time, x.duration, x.key))
        .collect();
    assert_eq!(
        got,
        vec![
            (data_at, 4, 9000, 1500, true),
            (data_at + 4, 4, 10500, 1500, false),
            (data_at + 8, 4, 12000, 1500, false)
        ]
    );
    assert_eq!(movie::to_100ns(v.end(), 90_000), 1_500_000);
}

/// The writer's video-only header, then `n` hand-made fragments of `count` samples of `size`
/// bytes each on track 1, from a default-filled `tfhd` and a field-less `trun`; each `mdat`
/// holds `data` bytes.
fn hand_fragments(n: usize, count: u32, size: u32, data: usize) -> Vec<u8> {
    let fr = frames(Codec::H264, 1, 1, 60, false);
    let (file, _, _) = record(Codec::H264, &fr, false, Cutting::Caller);
    let (header, _) = ends(&file);
    let mut f = file[..header].to_vec();
    for k in 0..n {
        let moof_at = f.len() as u64;
        let mut o = Out::new();
        let moof = o.open(b"moof");
        let b = o.open_full(b"mfhd", 0, 0);
        o.u32(k as u32 + 1);
        o.close(b);
        let traf = o.open(b"traf");
        let b = o.open_full(b"tfhd", 0, 0x1 | 0x8 | 0x10 | 0x20);
        o.u32(1);
        let base_at = o.buf.len();
        o.u64(0);
        o.u32(1);
        o.u32(size);
        o.u32(0);
        o.close(b);
        let b = o.open_full(b"tfdt", 0, 0);
        o.u32((k as u64 * count as u64 + 1) as u32);
        o.close(b);
        let b = o.open_full(b"trun", 0, 0);
        o.u32(count);
        o.close(b);
        o.close(traf);
        o.close(moof);
        let data_at = moof_at + o.buf.len() as u64 + 8;
        o.buf[base_at..base_at + 8].copy_from_slice(&data_at.to_be_bytes());
        o.u32(8 + data as u32);
        o.bytes(b"mdat");
        o.bytes(&vec![7; data]);
        f.extend_from_slice(&o.buf);
    }
    f
}

#[test]
fn a_fieldless_trun_claiming_4g_samples_is_refused_without_allocating() {
    let s = scan(&hand_fragments(1, u32::MAX, 4, 16));
    assert_eq!(
        (s.problem, s.fragments),
        (Some("a fragment header is damaged"), 0)
    );
    let ok = scan(&hand_fragments(1, 4, 4, 16));
    assert_eq!((ok.problem, ok.fragments), (None, 1));
    let s = scan(&hand_fragments(1, MAX_FRAGMENT_SAMPLES as u32 + 1, 1, 0));
    assert_eq!(s.problem, Some("a fragment header is damaged"));
}

#[test]
fn zero_size_samples_are_refused() {
    let s = scan(&hand_fragments(1, 3, 0, 0));
    assert_eq!(
        (s.problem, s.fragments),
        (Some("a fragment header is damaged"), 0)
    );
}

#[test]
fn a_track_past_its_sample_cap_stops_the_walk_at_the_last_fragment_that_fits() {
    let f = hand_fragments(3, 4, 1, 4);
    let mut s = Scan::new(f.len() as u64);
    s.track_cap = 9;
    while let Need::Read { offset, len } = s.need() {
        let a = offset as usize;
        s.supply(&f[a..(a + len as usize).min(f.len())]);
    }
    let r = s.into_result();
    assert_eq!(r.problem, Some("a track has too many samples"));
    assert_eq!(r.fragments, 2);
    assert_eq!(r.movie.unwrap().tracks[0].samples.len(), 8);
}

#[test]
fn a_header_with_more_than_eight_tracks_is_refused() {
    let fr = frames(Codec::H264, 1, 1, 60, false);
    let (file, _, _) = record(Codec::H264, &fr, false, Cutting::Caller);
    let moov = find(&file, &["moov"])[0];
    let trak = find(&file, &["moov", "trak"])[0];
    let one = &file[trak.start..trak.end];
    let build = |n: usize| {
        let mut body = file[moov.body..moov.end].to_vec();
        for _ in 1..n {
            body.extend_from_slice(one);
        }
        let mut f = file[..moov.start].to_vec();
        f.extend(((body.len() + 8) as u32).to_be_bytes());
        f.extend(b"moov");
        f.extend(body);
        f
    };
    assert!(scan(&build(8)).movie.is_some());
    let s = scan(&build(9));
    assert!(s.movie.is_none());
    assert_eq!(s.problem, Some("the header has no usable track"));
}

#[test]
fn an_audio_track_that_never_gets_a_packet_scans_and_rewrites() {
    // The recorder declares the AAC track before the gate; sound can fail before its first
    // packet and the take continues with video alone.
    let fr = frames(Codec::H264, 60, 15, 30, false);
    let mut w = FragmentWriter::new(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        Some(&ASC[..]),
        Cutting::After(1_000_000),
    )
    .unwrap();
    let mut file = Vec::new();
    for f in &fr {
        file.extend(
            w.push_video(VideoSample {
                data: &f.data,
                time: f.time,
                decode_time: None,
                key: f.key,
                cut_here: f.key,
            })
            .unwrap(),
        );
    }
    file.extend(w.finish(None));
    let s = scan(&file);
    assert_eq!(s.problem, None);
    let index = s.movie.unwrap();
    assert_eq!(index.tracks.len(), 2);
    assert!(index.tracks[1].samples.is_empty());
    assert_eq!(index.tracks[0].samples.len(), fr.len());
    let plain = progressive(&index).unwrap().assemble(&file).unwrap();
    assert_eq!(table_samples(&plain, 0).len(), fr.len());
    assert!(table_samples(&plain, 1).is_empty());
}
