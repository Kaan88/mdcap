use super::*;
use crate::fragment::{Codec, Cutting};
use crate::test_support::*;

const SEC: i64 = 10_000_000;

#[test]
fn export_boundaries_reuse_clean_points_and_cancel_mid_build() {
    use std::cell::Cell;

    let movie = regular(20, 5);
    let video = movie.video().unwrap();
    let keys: Arc<[(i64, usize)]> = video
        .samples
        .iter()
        .enumerate()
        .filter(|(_, sample)| sample.key)
        .map(|(i, sample)| {
            (
                movie::to_100ns(presentation_time(sample), video.timescale),
                i,
            )
        })
        .collect();
    let old = FrameBoundaries::new(video);
    let shared = FrameBoundaries::with_clean_points(video, Arc::clone(&keys), || true).unwrap();
    assert!(Arc::ptr_eq(&shared.keys, &keys));
    assert_eq!(shared.bounds(SEC, 2 * SEC), old.bounds(SEC, 2 * SEC));

    let checks = Cell::new(0);
    assert!(
        FrameBoundaries::with_clean_points(video, keys, || {
            checks.set(checks.get() + 1);
            checks.get() < 2
        })
        .is_none()
    );
    assert_eq!(checks.get(), 2);
}

fn regular(n: u64, gop: u64) -> Movie {
    // 10 frames a second on a 1000 timescale, a key frame every `gop`; sound of 50 ms frames.
    let v = (0..n)
        .map(|i| Sample {
            offset: i * 100,
            size: 100,
            time: i * 100,
            duration: 100,
            cto: 0,
            key: i % gop == 0,
        })
        .collect();
    let a = (0..n * 2)
        .map(|i| Sample {
            offset: 1_000_000 + i * 10,
            size: 10,
            time: i * 50,
            duration: 50,
            cto: 0,
            key: true,
        })
        .collect();
    let t = |id, kind, samples| Track {
        id,
        kind,
        timescale: 1000,
        width: 8,
        height: 8,
        entry: b"\0\0\0\x08avc1".to_vec(),
        samples,
    };
    Movie {
        tracks: vec![t(1, Kind::Video, v), t(2, Kind::Audio, a)],
    }
}

#[test]
fn groups_run_from_each_key_frame_to_the_next() {
    let m = regular(25, 10);
    let g = groups(m.video().unwrap());
    assert_eq!(
        g,
        vec![
            (0, 10, 0, SEC),
            (10, 20, SEC, 2 * SEC),
            (20, 25, 2 * SEC, 25 * SEC / 10)
        ]
    );
}

#[test]
fn outward_cuts_grow_to_whole_groups_and_inward_cuts_shrink_to_them() {
    let m = regular(50, 10);
    let keep = [(SEC + SEC / 2, 3 * SEC + SEC / 2)];
    let c = cut(&m, &keep, Snap::Outward).unwrap();
    assert_eq!(c.kept, vec![(SEC, 4 * SEC)]);
    let c = cut(&m, &keep, Snap::Inward).unwrap();
    assert_eq!(c.kept, vec![(2 * SEC, 3 * SEC)]);
    // A range on group boundaries is the same either way.
    let exact = [(SEC, 3 * SEC)];
    assert_eq!(
        cut(&m, &exact, Snap::Inward).unwrap().kept,
        cut(&m, &exact, Snap::Outward).unwrap().kept
    );
    // Inward inside one group keeps nothing.
    assert_eq!(
        cut(&m, &[(SEC + 1, 2 * SEC - 1)], Snap::Inward),
        Err(Error::NothingKept)
    );
}

#[test]
fn two_ranges_close_up_with_no_gap_and_sound_stays_in_step() {
    let m = regular(60, 10);
    let c = cut(
        &m,
        &[
            (SEC, 2 * SEC),
            (4 * SEC, 5 * SEC),
            (4 * SEC + 1, 4 * SEC + 2),
        ],
        Snap::Outward,
    )
    .unwrap();
    assert_eq!(c.kept, vec![(SEC, 2 * SEC), (4 * SEC, 5 * SEC)]);
    let src: Vec<u8> = (0..1_100_000u32).map(|i| (i % 251) as u8).collect();
    let out = c.rewrite.assemble(&src).unwrap();
    let v = table_samples(&out, 0);
    assert_eq!(v.len(), 20);
    for (i, s) in v.iter().enumerate() {
        assert_eq!(s.2, i as u64 * 100, "times close up");
        let from = if i < 10 {
            1000 + i * 100
        } else {
            4000 + (i - 10) * 100
        };
        assert_eq!(&out[s.0 as usize..][..100], &src[from..from + 100]);
        assert_eq!(s.3, i % 10 == 0);
    }
    let a = table_samples(&out, 1);
    assert_eq!(a.len(), 40);
    for (i, s) in a.iter().enumerate() {
        assert_eq!(s.2, i as u64 * 50);
        let from = 1_000_000
            + if i < 20 {
                200 + i * 10
            } else {
                800 + (i - 20) * 10
            };
        assert_eq!(&out[s.0 as usize..][..10], &src[from..from + 10]);
    }
    let mdhd = find(&out, &["moov", "trak", "mdia", "mdhd"]);
    assert_eq!(rd32(&out, mdhd[0].body + 16), 2000);
    assert_eq!(rd32(&out, mdhd[1].body + 16), 2000);
}

#[test]
fn legacy_cut_aligns_audio_to_the_key_presentation_time() {
    let mut m = regular(35, 10);
    for v in &mut m.tracks[0].samples {
        v.cto = 100;
    }
    let keep = [(SEC + SEC / 10, 2 * SEC + SEC / 10)];
    let edited = cut(&m, &keep, Snap::Inward).unwrap();
    assert_eq!(edited.kept, keep);
    let mut source = vec![0; 1_001_000];
    source[1_000_200] = 0xde; // Audio at the key's DTS is outside the cut.
    source[1_000_220] = 0xab; // Audio at the key's PTS begins the cut.
    let out = edited.rewrite.assemble(&source).unwrap();
    let video = table_samples(&out, 0);
    let audio = table_samples(&out, 1);
    assert_eq!(video.len(), 10);
    assert_eq!(audio.len(), 20);
    assert_eq!((video[0].2, audio[0].2), (0, 0));
    assert!(find(&out, &["moov", "trak", "mdia", "minf", "stbl", "ctts"]).is_empty());
    assert_eq!(out[audio[0].0 as usize], 0xab);
    assert_eq!(
        groups(m.video().unwrap()).last().unwrap().3,
        (35 + 1) * SEC / 10
    );
}

#[test]
fn legacy_multi_range_cut_closes_both_tracks_on_presentation_boundaries() {
    let mut m = regular(45, 10);
    for (i, v) in m.tracks[0].samples.iter_mut().enumerate() {
        v.cto = if i < 20 {
            100
        } else if i == 21 {
            250
        } else {
            200
        };
    }
    let keep = [(SEC / 10, 11 * SEC / 10), (22 * SEC / 10, 32 * SEC / 10)];
    let edited = cut(&m, &keep, Snap::Inward).unwrap();
    assert_eq!(edited.kept, keep);
    let mut source = vec![0; 1_001_000];
    source[1_000_020] = 0xab;
    source[1_000_440] = 0xcd;
    let out = edited.rewrite.assemble(&source).unwrap();
    let video = table_samples(&out, 0);
    let audio = table_samples(&out, 1);
    assert_eq!((video.len(), audio.len()), (20, 40));
    assert_eq!(
        (video[0].2, audio[0].2, video[10].2, audio[20].2),
        (0, 0, 1000, 1000)
    );
    assert_eq!(
        (out[audio[0].0 as usize], out[audio[20].0 as usize]),
        (0xab, 0xcd)
    );
    let ctts = one(
        &out,
        None,
        &["moov", "trak", "mdia", "minf", "stbl", "ctts"],
    );
    assert_eq!(rd32(&out, ctts.body + 4), 3);
    assert_eq!(
        (rd32(&out, ctts.body + 8), rd32(&out, ctts.body + 12)),
        (11, 0)
    );
    assert_eq!(
        (rd32(&out, ctts.body + 16), rd32(&out, ctts.body + 20)),
        (1, 50)
    );
    assert_eq!(
        (rd32(&out, ctts.body + 24), rd32(&out, ctts.body + 28)),
        (8, 0)
    );
}

#[test]
fn a_cut_of_a_real_recording_keeps_the_key_frame_first_and_the_bytes_right() {
    let fr = frames(Codec::Hevc, 240, 30, 60, false);
    let (file, w, _) = record(Codec::Hevc, &fr, true, Cutting::After(SEC));
    let m = w.movie();
    let c = cut(m, &[(SEC, SEC * 2), (SEC * 3, SEC * 3 + 1)], Snap::Outward).unwrap();
    let out = c.rewrite.assemble(&file).unwrap();
    let v = table_samples(&out, 0);
    assert!(v[0].3, "the first frame is a key frame");
    let g = groups(m.video().unwrap());
    let kept: Vec<usize> = g
        .iter()
        .filter(|x| c.kept.iter().any(|k| x.2 >= k.0 && x.3 <= k.1))
        .flat_map(|x| x.0..x.1)
        .collect();
    assert_eq!(v.len(), kept.len());
    for (s, &i) in v.iter().zip(&kept) {
        assert_eq!(&out[s.0 as usize..][..s.1 as usize], &fr[i].expected[..]);
    }
    let a = table_samples(&out, 1);
    assert!(!a.is_empty());
    assert!(a.windows(2).all(|p| p[1].2 > p[0].2));
}

#[test]
fn empty_reversed_and_out_of_range_cuts_keep_nothing() {
    let m = regular(20, 10);
    assert_eq!(cut(&m, &[], Snap::Outward), Err(Error::NothingKept));
    assert_eq!(
        cut(&m, &[(5 * SEC, SEC)], Snap::Outward),
        Err(Error::NothingKept)
    );
    assert_eq!(
        cut(&m, &[(10 * SEC, 20 * SEC)], Snap::Outward),
        Err(Error::NothingKept)
    );
    assert_eq!(
        cut(&Movie::default(), &[(0, SEC)], Snap::Inward),
        Err(Error::NoVideo)
    );
    assert_eq!(
        cut(&m, &[(i64::MIN, i64::MAX)], Snap::Inward).unwrap().kept,
        vec![(0, 2 * SEC)]
    );
}

#[test]
fn frame_end_stops_inside_a_gop_and_retains_audio_alignment() {
    let m = regular(30, 10);
    let cut = cut_frame_end(&m, SEC + SEC / 10, SEC + 4 * SEC / 10).unwrap();
    assert_eq!(cut.kept, vec![(SEC, SEC + 4 * SEC / 10)]);
    let source: Vec<u8> = (0..1_001_000u32).map(|i| (i % 251) as u8).collect();
    let output = cut.rewrite.assemble(&source).unwrap();
    let reopened = crate::reader::read_index(&mut std::io::Cursor::new(&output)).unwrap();
    assert_eq!(reopened.tracks[0].samples.len(), 4);
    assert_eq!(reopened.tracks[1].samples.len(), 8);
    for (track, original) in reopened.tracks.iter().zip(&m.tracks) {
        for (actual, expected) in track.samples.iter().zip(
            original
                .samples
                .iter()
                .filter(|s| s.time >= 1000 && s.time < 1400),
        ) {
            assert_eq!(
                &output[actual.offset as usize..][..actual.size as usize],
                &source[expected.offset as usize..][..expected.size as usize]
            );
            assert_eq!(actual.time, expected.time - 1000);
        }
    }
}

#[test]
fn reordered_pictures_snap_back_to_a_safe_decode_prefix() {
    let mut movie = regular(20, 10);
    // Decode order 0, 3, 1, 2, 4 ...; a boundary at 0.2 or 0.3 s
    // would retain an earlier-presented frame without its preceding decode sample.
    for (s, cto) in movie.tracks[0].samples.iter_mut().zip([0, 200, -100, -100]) {
        s.cto = cto;
    }
    let index = FrameBoundaries::new(movie.video().unwrap());
    assert_eq!(index.bounds(0, 3 * SEC / 10).unwrap().3, SEC / 10);
    assert_eq!(index.bounds(0, 4 * SEC / 10).unwrap().3, 4 * SEC / 10);
}

#[test]
fn frame_end_ignores_reordered_pictures_before_the_selected_key() {
    let mut movie = regular(20, 10);
    movie.tracks[0].samples[9].cto = 150;
    let bounds = FrameBoundaries::new(movie.video().unwrap());
    assert_eq!(
        bounds.bounds(SEC, 11 * SEC / 10).unwrap(),
        (10, 11, SEC, 11 * SEC / 10)
    );
}

#[test]
fn frame_end_preserves_a_nonzero_audio_offset() {
    let mut movie = regular(30, 10);
    for sample in &mut movie.tracks[1].samples {
        sample.time += 25;
    }
    let cut = cut_frame_end(&movie, SEC + SEC / 10, SEC + 4 * SEC / 10).unwrap();
    let source = vec![0; 1_001_000];
    let output = cut.rewrite.assemble(&source).unwrap();
    let read = crate::reader::read_index(&mut std::io::Cursor::new(output)).unwrap();
    assert_eq!(read.tracks[0].samples[0].time, 0);
    assert_eq!(read.tracks[1].samples[0].time, 25);
    assert_eq!(read.tracks[1].samples.len(), 8);
}

#[test]
fn frame_cut_rejects_ranges_without_selected_pictures() {
    let mut movie = regular(20, 10);
    for (s, cto) in movie.tracks[0].samples.iter_mut().zip([0, 200, -100, -100]) {
        s.cto = cto;
    }
    for (a, b) in [
        (2 * SEC / 10, 3 * SEC / 10),
        (SEC, SEC),
        (2 * SEC, SEC),
        (-1, SEC),
    ] {
        assert_eq!(cut_frame_end(&movie, a, b), Err(Error::NothingKept));
    }
}

#[test]
fn monotonic_video_has_no_segment_tree() {
    let movie = regular(1000, 10);
    let index = FrameBoundaries::new(movie.video().unwrap());
    assert!(index.tree.is_empty());
    assert_eq!(index.bounds(SEC, SEC + SEC / 2).unwrap().3, SEC + SEC / 2);
}

#[test]
fn zero_start_retains_delayed_video_and_early_audio() {
    let mut movie = regular(20, 10);
    for sample in &mut movie.tracks[0].samples {
        sample.time += 50;
    }
    let c = cut_frame_end(&movie, 0, SEC).unwrap();
    assert_eq!(c.kept[0].0, 0);
    let output = c.rewrite.assemble(&vec![0; 1_001_000]).unwrap();
    let index = crate::reader::read_index(&mut std::io::Cursor::new(&output)).unwrap();
    assert_eq!(index.tracks[0].samples[0].time, 50);
    assert_eq!(index.tracks[1].samples[0].time, 0);
    assert_eq!(frame_bounds(movie.video().unwrap(), 1, SEC).unwrap().2, 0);
    let edited = cut_frame_end(&movie, 1, SEC).unwrap();
    let output = edited.rewrite.assemble(&vec![0; 1_001_000]).unwrap();
    let index = crate::reader::read_index(&mut std::io::Cursor::new(&output)).unwrap();
    assert_eq!(
        (
            index.tracks[0].samples[0].time,
            index.tracks[1].samples[0].time
        ),
        (50, 0)
    );
}

#[test]
fn frame_cut_edits_limit_audio_and_reordered_video_presentation() {
    let mut movie = regular(30, 10);
    for sample in &mut movie.tracks[1].samples {
        sample.time += 25;
    }
    movie.tracks[0].samples[1].cto = 50;
    let cut = cut_frame_end(&movie, 0, 2 * SEC / 10).unwrap();
    let output = cut.rewrite.assemble(&vec![0; 1_001_000]).unwrap();
    let mvhd = find(&output, &["moov", "mvhd"])[0];
    assert_eq!(rd32(&output, mvhd.body + 16), 2_000_000);
    let edits = find(&output, &["moov", "trak", "edts", "elst"]);
    assert_eq!(edits.len(), 2);
    let video = edits[0].body;
    assert_eq!(rd32(&output, video + 4), 1);
    assert_eq!(rd32(&output, video + 8), 2_000_000);
    assert_eq!(rd32(&output, video + 12), 0);
    assert_eq!(rd32(&output, video + 16), 0x0001_0000);
    let audio = edits[1].body;
    assert_eq!(rd32(&output, audio + 4), 2);
    assert_eq!(rd32(&output, audio + 8), 250_000);
    assert_eq!(rd32(&output, audio + 12), u32::MAX);
    assert_eq!(rd32(&output, audio + 16), 0x0001_0000);
    assert_eq!(rd32(&output, audio + 20), 1_750_000);
    assert_eq!(rd32(&output, audio + 24), 0);
    assert_eq!(rd32(&output, audio + 28), 0x0001_0000);
    assert!(crate::reader::read_index(&mut std::io::Cursor::new(&output)).is_ok());
}
