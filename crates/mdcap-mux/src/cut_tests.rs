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

#[test]
fn middle_cut_closes_up_pieces_cut_inside_groups() {
    // Keep 1.1–1.4 s and 3.2–3.7 s of a clip with a key frame every second. Each piece starts
    // at its preceding key frame and ends on its last kept picture.
    let m = regular(60, 10);
    let c = cut_frame_ends(
        &m,
        &[
            (3 * SEC + 2 * SEC / 10, 3 * SEC + 7 * SEC / 10),
            (SEC + SEC / 10, SEC + 4 * SEC / 10),
        ],
    )
    .unwrap();
    assert_eq!(
        c.kept,
        vec![(SEC, SEC + 4 * SEC / 10), (3 * SEC, 3 * SEC + 7 * SEC / 10)]
    );
    let source: Vec<u8> = (0..1_001_000u32).map(|i| (i % 251) as u8).collect();
    let out = c.rewrite.assemble(&source).unwrap();
    let read = crate::reader::read_index(&mut std::io::Cursor::new(&out)).unwrap();
    let video = &read.tracks[0].samples;
    // 4 pictures from the first piece, 7 from the second, back to back.
    assert_eq!(video.len(), 11);
    let from: Vec<u64> = (10..14).chain(30..37).collect();
    for (i, (s, &src)) in video.iter().zip(&from).enumerate() {
        assert_eq!(s.time, i as u64 * 100, "pictures close up");
        assert_eq!(s.key, src % 10 == 0);
        let o = &m.tracks[0].samples[src as usize];
        assert_eq!(
            &out[s.offset as usize..][..s.size as usize],
            &source[o.offset as usize..][..o.size as usize]
        );
    }
    // Sound follows each piece at its own distance from the piece's start.
    let audio = &read.tracks[1].samples;
    assert_eq!(audio.len(), 8 + 14);
    for (i, s) in audio.iter().enumerate() {
        assert_eq!(s.time, i as u64 * 50);
        let src = if i < 8 { 20 + i } else { 60 + (i - 8) };
        let o = &m.tracks[1].samples[src];
        assert_eq!(
            &out[s.offset as usize..][..s.size as usize],
            &source[o.offset as usize..][..o.size as usize]
        );
    }
    // The movie lasts exactly the two pieces.
    let mvhd = find(&out, &["moov", "mvhd"])[0];
    assert_eq!(rd32(&out, mvhd.body + 16), 11 * SEC as u32 / 10);
}

#[test]
fn middle_cut_single_range_matches_the_one_range_export() {
    let m = regular(30, 10);
    let one = cut_frame_end(&m, SEC + SEC / 10, SEC + 4 * SEC / 10).unwrap();
    let many = cut_frame_ends(&m, &[(SEC + SEC / 10, SEC + 4 * SEC / 10)]).unwrap();
    assert_eq!(one, many);
}

#[test]
fn middle_cut_pieces_that_meet_after_snapping_are_joined() {
    let m = regular(60, 10);
    let index = FrameBoundaries::new(m.video().unwrap());
    // The second piece's key frame (2 s) lies inside the first piece: one piece, no sample twice.
    assert_eq!(
        index
            .resolve(&[
                (SEC + SEC / 2, 2 * SEC + SEC / 2),
                (2 * SEC + 7 * SEC / 10, 3 * SEC)
            ])
            .unwrap(),
        vec![(10, 30, SEC, 3 * SEC)]
    );
    // A cut of a few pictures inside one group of pictures: the second piece snaps back to the
    // same key frame, so the cut cannot be made without re-encoding and the pieces join.
    assert_eq!(
        index
            .resolve(&[(SEC, SEC + 3 * SEC / 10), (SEC + 6 * SEC / 10, 2 * SEC)])
            .unwrap(),
        vec![(10, 20, SEC, 2 * SEC)]
    );
    // Pieces that touch at a key frame are one.
    assert_eq!(
        index
            .resolve(&[(SEC, 2 * SEC), (2 * SEC, 3 * SEC)])
            .unwrap(),
        vec![(10, 30, SEC, 3 * SEC)]
    );
    // Separate pieces stay apart; empty and reversed ranges are left out.
    assert_eq!(
        index
            .resolve(&[
                (4 * SEC, 5 * SEC),
                (5 * SEC, 5 * SEC),
                (SEC, 2 * SEC),
                (3 * SEC, SEC)
            ])
            .unwrap(),
        vec![(10, 20, SEC, 2 * SEC), (40, 50, 4 * SEC, 5 * SEC)]
    );
    assert_eq!(index.resolve(&[]), Err(Error::NothingKept));
    assert_eq!(index.resolve(&[(2 * SEC, SEC)]), Err(Error::NothingKept));
}

#[test]
fn middle_cut_drops_a_piece_without_decodable_pictures_but_keeps_the_rest() {
    let mut movie = regular(40, 10);
    // In the group at 2 s, decode order 20, 23, 21, 22: no safe end at 2.2 or 2.3 s.
    for (s, cto) in movie.tracks[0].samples[20..24]
        .iter_mut()
        .zip([0, 200, -100, -100])
    {
        s.cto = cto;
    }
    let index = FrameBoundaries::new(movie.video().unwrap());
    let runs = index
        .resolve(&[(0, SEC), (2 * SEC + 2 * SEC / 10, 2 * SEC + 3 * SEC / 10)])
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0], (0, 10, 0, SEC));
}

#[test]
fn middle_cut_around_an_open_group_keeps_its_pieces_apart_and_joins_by_the_wider_span() {
    // A picture decoded before the 2 s key frame is presented after it (open group).
    let mut movie = regular(40, 10);
    movie.tracks[0].samples[19].cto = 150; // Presented at 2.05 s, decoded before 2 s.
    let index = FrameBoundaries::new(movie.video().unwrap());
    // The first piece ends before that picture is decoded (its last picture lasts to 2 s); the
    // second starts at its
    // own key frame. They stay two pieces, and the late picture is in neither.
    let runs = index
        .resolve(&[(SEC, 2 * SEC), (2 * SEC, 21 * SEC / 10)])
        .unwrap();
    assert_eq!(
        runs,
        vec![(10, 19, SEC, 2 * SEC), (20, 21, 2 * SEC, 21 * SEC / 10)]
    );
    let out = build_frame_ends(&movie, &runs)
        .unwrap()
        .rewrite
        .assemble(&vec![0; 1_001_000])
        .unwrap();
    let read = crate::reader::read_index(&mut std::io::Cursor::new(&out)).unwrap();
    assert_eq!(read.tracks[0].samples.len(), 10);
    // Pieces that share samples are resolved again as one span from the earlier key frame.
    let joined = index
        .resolve(&[
            (SEC, 2 * SEC + 3 * SEC / 10),
            (2 * SEC + 2 * SEC / 10, 3 * SEC),
        ])
        .unwrap();
    assert_eq!(joined, vec![index.bounds(SEC, 3 * SEC).unwrap()]);
}

#[test]
fn middle_cut_with_reordered_pictures_keeps_times_increasing() {
    // B-frames throughout (decode 0, 3, 1, 2 in each group of four), two pieces from the middle.
    let mut movie = regular(48, 4);
    for (i, s) in movie.tracks[0].samples.iter_mut().enumerate() {
        s.cto = [100, 300, 0, 0][i % 4];
    }
    let c = cut_frame_ends(&movie, &[(SEC, 2 * SEC), (3 * SEC, 4 * SEC)]).unwrap();
    let out = c.rewrite.assemble(&vec![0; 1_001_000]).unwrap();
    let read = crate::reader::read_index(&mut std::io::Cursor::new(&out)).unwrap();
    let v = &read.tracks[0].samples;
    assert!(v.windows(2).all(|w| w[1].time > w[0].time));
    // Every kept picture is presented once, in order, with no gap between the pieces.
    let mut shown: Vec<u64> = v
        .iter()
        .map(|s| s.time.saturating_add_signed(i64::from(s.cto)))
        .collect();
    shown.sort_unstable();
    let first = shown[0];
    for (i, t) in shown.iter().enumerate() {
        assert_eq!(*t - first, i as u64 * 100);
    }
    assert!(
        read.tracks[1]
            .samples
            .windows(2)
            .all(|w| w[1].time > w[0].time)
    );
}

#[test]
fn middle_cut_of_a_real_recording_has_the_right_bytes_and_plays() {
    let fr = frames(Codec::Hevc, 240, 30, 60, false);
    let (file, w, _) = record(Codec::Hevc, &fr, true, Cutting::After(SEC));
    let m = w.movie();
    let c = cut_frame_ends(m, &[(SEC / 4, SEC + SEC / 3), (2 * SEC + SEC / 3, 3 * SEC)]).unwrap();
    let out = c.rewrite.assemble(&file).unwrap();
    let v = table_samples(&out, 0);
    assert!(v[0].3, "the first picture is a key frame");
    let runs = FrameBoundaries::new(m.video().unwrap())
        .resolve(&[(SEC / 4, SEC + SEC / 3), (2 * SEC + SEC / 3, 3 * SEC)])
        .unwrap();
    let kept: Vec<usize> = runs.iter().flat_map(|r| r.0..r.1).collect();
    assert_eq!(v.len(), kept.len());
    for (s, &i) in v.iter().zip(&kept) {
        assert_eq!(&out[s.0 as usize..][..s.1 as usize], &fr[i].expected[..]);
    }
    let a = table_samples(&out, 1);
    assert!(!a.is_empty());
    assert!(a.windows(2).all(|p| p[1].2 > p[0].2));
    let parsed = mp4parse::read_mp4(
        &mut std::io::Cursor::new(&out),
        mp4parse::ParseStrictness::Normal,
    );
    assert!(parsed.is_ok(), "an independent parser reads the file");
}

#[test]
fn middle_cut_refuses_pieces_out_of_order() {
    let m = regular(60, 10);
    assert!(matches!(
        build_frame_ends(&m, &[(40, 50, 4 * SEC, 5 * SEC), (10, 20, SEC, 2 * SEC)]),
        Err(Error::Malformed(_))
    ));
    assert_eq!(build_frame_ends(&m, &[]), Err(Error::NothingKept));
}

#[test]
fn middle_cut_of_the_recorded_fixture_keeps_sound_in_step_and_lasts_the_pieces() {
    let source = include_bytes!("../tests/fixtures/no-pause-56930bc.progressive.mp4");
    let movie = crate::reader::read_index(&mut std::io::Cursor::new(&source[..])).unwrap();
    let video = movie.video().unwrap();
    let end = video.presentation_end_100ns();
    let pieces = [(end / 10, end / 3), (end / 2, end * 4 / 5)];
    let c = cut_frame_ends(&movie, &pieces).unwrap();
    let runs = FrameBoundaries::new(video).resolve(&pieces).unwrap();
    assert_eq!(c.kept, runs.iter().map(|r| (r.2, r.3)).collect::<Vec<_>>());
    let out = c.rewrite.assemble(source).unwrap();
    let read = crate::reader::read_index(&mut std::io::Cursor::new(&out)).unwrap();
    // The movie lasts the kept pieces together.
    let mvhd = find(&out, &["moov", "mvhd"])[0];
    let shown: i64 = c.kept.iter().map(|(a, b)| b - a).sum();
    assert_eq!(i64::from(rd32(&out, mvhd.body + 16)), shown);
    // Each kept picture's bytes, in order, and the key frame first.
    let v = &read.tracks[0].samples;
    assert!(v[0].key);
    let kept: Vec<usize> = runs.iter().flat_map(|r| r.0..r.1).collect();
    assert_eq!(v.len(), kept.len());
    for (s, &i) in v.iter().zip(&kept) {
        let o = &video.samples[i];
        assert_eq!(
            &out[s.offset as usize..][..s.size as usize],
            &source[o.offset as usize..][..o.size as usize]
        );
    }
    // Every sound packet lands at its distance from its own piece's start.
    let audio = movie
        .tracks
        .iter()
        .find(|t| t.kind == Kind::Audio)
        .expect("the fixture has sound");
    let new_audio = read.tracks.iter().find(|t| t.kind == Kind::Audio).unwrap();
    let mut piece_start = 0i64;
    let mut expected = Vec::new();
    for &(_, _, s, e) in &runs {
        for x in &audio.samples {
            let src = movie::to_100ns(presentation_time(x), audio.timescale);
            if src >= s && src < e {
                expected.push((
                    movie::from_100ns(piece_start + (src - s), audio.timescale),
                    x.offset,
                    x.size,
                ));
            }
        }
        piece_start += e - s;
    }
    expected.dedup_by_key(|e| e.0);
    assert_eq!(new_audio.samples.len(), expected.len());
    for (got, (time, offset, size)) in new_audio.samples.iter().zip(expected) {
        assert_eq!(got.time, time);
        assert_eq!(
            &out[got.offset as usize..][..got.size as usize],
            &source[offset as usize..][..size as usize]
        );
    }
}

#[test]
fn middle_cut_copies_source_ranges_past_4_gib() {
    let mut m = regular(60, 10);
    for t in &mut m.tracks {
        for s in &mut t.samples {
            s.offset += 5 << 30;
        }
    }
    let c = cut_frame_ends(&m, &[(SEC, 2 * SEC), (4 * SEC, 5 * SEC)]).unwrap();
    assert!(c.rewrite.copies.iter().all(|r| r.offset >= 5 << 30));
    assert_eq!(
        c.rewrite.copies.iter().map(|r| r.len).sum::<u64>(),
        20 * 100 + 40 * 10
    );
    assert!(c.rewrite.len() < u64::from(u32::MAX));
}

/// A middle cut of a real recording decodes from start to end with no errors, every kept
/// picture comes out, and the sound lasts as long as the picture.
#[test]
#[ignore = "requires ffmpeg and ffprobe on PATH"]
fn ffmpeg_decodes_a_middle_cut_of_the_recorded_fixture_with_sound_in_step() {
    let source = include_bytes!("../tests/fixtures/no-pause-56930bc.progressive.mp4");
    let movie = crate::reader::read_index(&mut std::io::Cursor::new(&source[..])).unwrap();
    let video = movie.video().unwrap();
    let end = video.presentation_end_100ns();
    let pieces = [(end / 10, end / 3), (end / 2, end * 4 / 5)];
    let c = cut_frame_ends(&movie, &pieces).unwrap();
    let runs = FrameBoundaries::new(video).resolve(&pieces).unwrap();
    let pictures: usize = runs.iter().map(|r| r.1 - r.0).sum();
    let shown: i64 = c.kept.iter().map(|(a, b)| b - a).sum();
    let temp = TestDir::new();
    let file = temp.path().join("middle-cut.mp4");
    std::fs::write(&file, c.rewrite.assemble(source).unwrap()).unwrap();
    // A full decode of both streams, stopping at the first error.
    let decode = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(&file)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(
        decode.status.success() && decode.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&decode.stderr)
    );
    let probe = |stream: &str, entries: &str| {
        let out = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-count_frames", "-select_streams", stream])
            .args(["-show_entries", entries, "-of", "csv=p=0"])
            .arg(&file)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    // Every kept picture decodes, including those before each cut point that only lead in.
    let frames: usize = probe("v:0", "stream=nb_read_frames").parse().unwrap();
    assert_eq!(frames, pictures);
    // Decoded frame times only go forward, and the last picture ends where the pieces do.
    let times: Vec<f64> = probe("v:0", "frame=pts_time")
        .lines()
        .map(|l| l.trim_end_matches(',').parse().unwrap())
        .collect();
    assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
    let seconds = |t: i64| t as f64 / 10_000_000.;
    let audio: f64 = probe("a:0", "stream=duration").parse().unwrap();
    let video_end: f64 = probe("v:0", "stream=duration").parse().unwrap();
    // The sound ends within a few packets of the picture: each piece keeps whole packets.
    assert!(
        (audio - seconds(shown)).abs() < 0.1 * runs.len() as f64,
        "sound {audio} s, picture {} s",
        seconds(shown)
    );
    assert!((video_end - seconds(shown)).abs() < 0.05, "{video_end}");
}

/// What a take in each codec goes through after it: the process dies mid-write, recovery makes
/// the ordinary file, and the trim editor cuts that. The sample entry, with HDR10's boxes, is
/// the recording's own at every step, and so is every byte of the pictures.
#[test]
fn every_codec_and_hdr10_keep_their_entry_and_bytes_through_recovery_and_a_cut() {
    use crate::entry::{Colour, ColourBoxes, LightLevel, Mastering};
    use crate::fragment::{FragmentWriter, VideoFormat, VideoSample};

    let hdr10 = ColourBoxes {
        colour: Some(Colour::hdr10()),
        mastering: Some(Mastering {
            primaries: [(13_250, 34_500), (7_500, 3_000), (34_000, 16_000)],
            white_point: (15_635, 16_450),
            max_luminance: 10_000_000,
            min_luminance: 1,
        }),
        light: Some(LightLevel {
            max_content: 0,
            max_frame_average: 0,
        }),
    };
    let sdr = ColourBoxes {
        colour: Some(Colour::bt709()),
        ..Default::default()
    };
    for (codec, ten, colour) in [
        (Codec::H264, false, sdr),
        (Codec::Hevc, false, sdr),
        (Codec::Av1, false, sdr),
        (Codec::Hevc, true, hdr10),
        (Codec::Av1, true, hdr10),
    ] {
        let source = frames(codec, 240, 30, 60, ten);
        let mut writer =
            FragmentWriter::new(VideoFormat { codec, colour }, None, Cutting::Caller).unwrap();
        let mut file = Vec::new();
        for frame in &source {
            let bytes = writer.push_video(VideoSample {
                data: &frame.data,
                time: frame.time,
                decode_time: None,
                key: frame.key,
                cut_here: frame.key,
            });
            file.extend(bytes.unwrap());
        }
        let context = format!("{codec:?} ten bits {ten}");
        // The process died: the last fragment is torn and no finish was written.
        file.truncate(file.len() - 9);
        let scanned = crate::scan::scan(&file);
        assert!(scanned.fragments > 2, "{context}: {}", scanned.fragments);
        let recovered = scanned.movie.expect("whole fragments");
        let entry = recovered.video().unwrap().entry.clone();
        let boxes: Vec<_> = crate::boxes::children(&entry[86..])
            .iter()
            .map(|found| found.kind)
            .collect();
        if codec != Codec::H264 {
            // The synthetic H.264 stream's own colour cannot be verified, so none is stated.
            assert!(boxes.contains(b"colr"), "{context}");
        }
        for kind in [b"mdcv", b"clli"] {
            assert_eq!(boxes.contains(kind), ten, "{context}");
        }
        let whole = crate::movie::progressive(&recovered)
            .unwrap()
            .assemble(&file)
            .unwrap();
        let ordinary = crate::reader::read_index(&mut std::io::Cursor::new(&whole)).unwrap();
        let track = ordinary.video().unwrap();
        assert_eq!(track.entry, entry, "{context}");
        for (sample, frame) in track.samples.iter().zip(&source) {
            let bytes = &whole[sample.offset as usize..][..sample.size as usize];
            // H.264 as `avc3` carries its parameter sets in the key samples too.
            assert!(bytes.ends_with(&frame.expected), "{context}");
            assert!(codec == Codec::H264 || bytes.len() == frame.expected.len());
        }
        let cut = cut_frame_end(&ordinary, SEC, 2 * SEC).unwrap();
        let output = cut.rewrite.assemble(&whole).unwrap();
        let reopened = crate::reader::read_index(&mut std::io::Cursor::new(&output)).unwrap();
        let track = reopened.video().unwrap();
        assert_eq!(track.entry, entry, "{context}");
        assert!(
            track.samples[0].key && track.samples.len() > 10,
            "{context}"
        );
        // What a decoder is given from the cut file names the codec and the depth.
        let feed = crate::feed::SampleFeed::from_entry(&track.entry).unwrap();
        assert_eq!((feed.codec(), feed.ten_bit()), (codec, ten));
    }
}
