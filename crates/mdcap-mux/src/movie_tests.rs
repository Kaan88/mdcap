use super::*;
use crate::fragment::{Codec, Cutting};
use crate::scan::scan;
use crate::test_support::*;

fn sample(offset: u64, size: u32, time: u64, duration: u32, key: bool) -> Sample {
    Sample {
        offset,
        size,
        time,
        duration,
        cto: 0,
        key,
    }
}

fn track(id: u32, kind: Kind, timescale: u32, samples: Vec<Sample>) -> Track {
    let entry = if kind == Kind::Video {
        b"\0\0\0\x08avc1".to_vec()
    } else {
        b"\0\0\0\x08mp4a".to_vec()
    };
    Track {
        id,
        kind,
        timescale,
        width: 64,
        height: 48,
        entry,
        samples,
    }
}

#[test]
fn times_convert_between_100ns_and_timescales_with_rounding() {
    assert_eq!(from_100ns(10_000_000, 90_000), 90_000);
    assert_eq!(from_100ns(166_667, 90_000), 1500);
    assert_eq!(from_100ns(-5, 90_000), 0);
    assert_eq!(
        from_100ns(i64::MAX, 90_000),
        (i64::MAX as u128 * 9 / 1000) as u64
    );
    assert_eq!(to_100ns(1500, 90_000), 166_667);
    assert_eq!(to_100ns(1024, 48_000), 213_333);
    assert_eq!(to_100ns(5, 0), 0);
    for t in [0i64, 1, 333_333, 9_999_999, 123_456_789] {
        assert!((to_100ns(from_100ns(t, 90_000), 90_000) - t).abs() <= 56);
    }
}

#[test]
fn the_ordinary_file_has_its_index_first_and_every_table_entry_points_at_the_sample_bytes() {
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let fr = frames(codec, 150, 30, 60, false);
        let (file, w, aud) = record(codec, &fr, true, Cutting::After(10_000_000));
        let r = progressive(w.movie()).unwrap();
        let out = r.assemble(&file).unwrap();
        assert_eq!(out.len() as u64, r.len());
        assert!(!r.is_empty());
        let top: Vec<[u8; 4]> = tboxes(&out, 0, out.len()).iter().map(|b| b.kind).collect();
        assert_eq!(top, vec![*b"ftyp", *b"moov", *b"mdat"]);
        assert!(find(&out, &["moov", "mvex"]).is_empty());
        let vs = table_samples(&out, 0);
        assert_eq!(vs.len(), fr.len());
        let ws = &w.movie().tracks[0].samples;
        for (i, v) in vs.iter().enumerate() {
            assert_eq!(&out[v.0 as usize..][..v.1 as usize], &fr[i].expected[..]);
            assert_eq!(v.2, ws[i].time, "decode times survive");
            assert_eq!(v.3, fr[i].key);
        }
        let as_ = table_samples(&out, 1);
        assert_eq!(as_.len(), aud.len());
        for (i, a) in as_.iter().enumerate() {
            assert_eq!(&out[a.0 as usize..][..a.1 as usize], &aud[i].0[..]);
        }
        // Each fragment's video and sound are one copy: the media data, run by run.
        assert_eq!(r.copies.len(), find(&file, &["mdat"]).len());
        // The sound starts 5 ms after the picture: an edit list says so.
        let elst = find(&out, &["moov", "trak", "edts", "elst"]);
        assert_eq!(elst.len(), 1);
        assert_eq!(rd32(&out, elst[0].body + 4), 2);
        assert_eq!(rd32(&out, elst[0].body + 8), MOVIE_TIMESCALE / 200);
        assert_eq!(rd32(&out, elst[0].body + 12), u32::MAX);
        // The same file made from the scan of the fragmented bytes is the same.
        assert_eq!(progressive(scan(&file).movie.as_ref().unwrap()).unwrap(), r);
    }
}

#[test]
fn durations_in_the_headers_match_the_samples() {
    let fr = frames(Codec::H264, 60, 30, 60, false);
    let (file, w, _) = record(Codec::H264, &fr, false, Cutting::After(10_000_000));
    let out = progressive(w.movie()).unwrap().assemble(&file).unwrap();
    let mdhd = find(&out, &["moov", "trak", "mdia", "mdhd"])[0];
    assert_eq!(rd32(&out, mdhd.body + 12), 90_000);
    assert_eq!(rd32(&out, mdhd.body + 16) as u64, w.movie().tracks[0].end());
    let mvhd = find(&out, &["moov", "mvhd"])[0];
    assert_eq!(
        rd32(&out, mvhd.body + 16) as u64,
        w.movie().tracks[0].end_100ns() as u64
    );
    assert!(find(&out, &["moov", "trak", "edts"]).is_empty());
}

#[test]
fn past_4_gib_the_offsets_are_64_bit_and_the_media_box_has_a_large_size() {
    let big = 3u32 << 30;
    let v = vec![
        sample(100, big, 0, 3000, true),
        sample(100 + big as u64, big, 3000, 3000, false),
    ];
    let m = Movie {
        tracks: vec![track(1, Kind::Video, 90_000, v)],
    };
    let r = progressive(&m).unwrap();
    let h = &r.header;
    assert_eq!(
        r.copies,
        vec![Copy {
            offset: 100,
            len: 2 * big as u64
        }]
    );
    let co64 = find(h, &["moov", "trak", "mdia", "minf", "stbl", "co64"]);
    assert_eq!(co64.len(), 1);
    assert_eq!(rd64(h, co64[0].body + 8), h.len() as u64);
    assert_eq!(&h[h.len() - 12..h.len() - 8], b"mdat");
    assert_eq!(rd32(h, h.len() - 16), 1);
    assert_eq!(rd64(h, h.len() - 8), 16 + 2 * big as u64);
    let stss = find(h, &["moov", "trak", "mdia", "minf", "stbl", "stss"])[0];
    assert_eq!((rd32(h, stss.body + 4), rd32(h, stss.body + 8)), (1, 1));
}

#[test]
fn composition_offsets_keep_the_first_presentation_and_extend_the_track_duration() {
    let mut v = vec![sample(0, 4, 0, 3000, true), sample(4, 4, 3000, 3000, false)];
    v[0].cto = 3000;
    v[1].cto = 6000;
    let m = Movie {
        tracks: vec![track(1, Kind::Video, 90_000, v)],
    };
    let h = progressive(&m).unwrap().header;
    let ctts = find(&h, &["moov", "trak", "mdia", "minf", "stbl", "ctts"])[0];
    assert_eq!(h[ctts.body], 0);
    assert_eq!(rd32(&h, ctts.body + 4), 2);
    assert!(find(&h, &["moov", "trak", "edts", "elst"]).is_empty());
    let mdhd = find(&h, &["moov", "trak", "mdia", "mdhd"])[0];
    assert_eq!(rd32(&h, mdhd.body + 16), 12_000);
}

#[test]
fn chunks_follow_runs_of_one_track_and_stsc_compresses_equal_runs() {
    let v = (0..6)
        .map(|i| sample(i * 10, 10, i * 100, 100, i % 3 == 0))
        .collect::<Vec<_>>();
    let a = (0..4)
        .map(|i| sample(1000 + i * 5, 5, i * 50, 50, true))
        .collect::<Vec<_>>();
    let mut v2 = v.clone();
    v2[3..].iter_mut().for_each(|s| s.offset += 2000);
    let m = Movie {
        tracks: vec![
            track(1, Kind::Video, 1000, v2),
            track(2, Kind::Audio, 1000, a),
        ],
    };
    let r = progressive(&m).unwrap();
    assert_eq!(
        r.copies,
        vec![
            Copy { offset: 0, len: 30 },
            Copy {
                offset: 1000,
                len: 20
            },
            Copy {
                offset: 2030,
                len: 30
            }
        ]
    );
    let h = &r.header;
    let stsc = find(h, &["moov", "trak", "mdia", "minf", "stbl", "stsc"]);
    assert_eq!(
        (rd32(h, stsc[0].body + 4), rd32(h, stsc[0].body + 12)),
        (1, 3)
    );
    let stco = find(h, &["moov", "trak", "mdia", "minf", "stbl", "stco"]);
    let base = h.len() as u32;
    assert_eq!(
        (rd32(h, stco[0].body + 8), rd32(h, stco[0].body + 12)),
        (base, base + 50)
    );
    assert_eq!(rd32(h, stco[1].body + 8), base + 30);
}

#[test]
fn overlapping_samples_backward_times_and_no_video_are_refused() {
    let v = vec![sample(0, 10, 0, 1, true), sample(5, 10, 1, 1, false)];
    assert!(
        progressive(&Movie {
            tracks: vec![track(1, Kind::Video, 1000, v)]
        })
        .is_err()
    );
    let v = vec![sample(0, 10, 5, 1, true), sample(10, 10, 5, 1, false)];
    assert!(
        progressive(&Movie {
            tracks: vec![track(1, Kind::Video, 1000, v)]
        })
        .is_err()
    );
    let a = vec![sample(0, 10, 0, 1, true)];
    let v = vec![sample(5, 10, 0, 1, true)];
    let m = Movie {
        tracks: vec![
            track(1, Kind::Video, 1000, v),
            track(2, Kind::Audio, 1000, a),
        ],
    };
    assert_eq!(progressive(&m), Err(Error::Malformed("samples overlap")));
    assert_eq!(progressive(&Movie::default()), Err(Error::NoVideo));
    let r = Rewrite {
        header: vec![1],
        copies: vec![Copy { offset: 5, len: 10 }],
    };
    assert_eq!(r.assemble(&[0; 8]), None);
    assert_eq!(r.len(), 11);
    assert!(Movie::default().video().is_none());
}

#[test]
fn the_fragmented_header_lists_every_track_with_empty_tables_and_a_trex() {
    let m = Movie {
        tracks: vec![
            track(1, Kind::Video, 90_000, vec![]),
            track(2, Kind::Audio, 48_000, vec![]),
        ],
    };
    let h = init_segment(&m);
    assert_eq!(find(&h, &["moov", "trak"]).len(), 2);
    let trex = find(&h, &["moov", "mvex", "trex"]);
    assert_eq!(
        (rd32(&h, trex[1].body + 4), rd32(&h, trex[1].body + 8)),
        (2, 1)
    );
    for b in find(&h, &["moov", "trak", "mdia", "minf", "stbl", "stsz"]) {
        assert_eq!(rd32(&h, b.body + 8), 0);
    }
    assert_eq!(
        &find(&h, &["moov", "trak", "mdia", "hdlr"])[1].kind,
        b"hdlr"
    );
}

#[test]
fn desktop_aac_edit_preserves_the_first_sample_after_rewrite() {
    use crate::fragment::{FragmentWriter, VideoFormat, VideoSample};
    let avc = [
        include_bytes!("../tests/fixtures/h264-720.header").as_slice(),
        include_bytes!("../tests/fixtures/h264-720-idr.annexb").as_slice(),
    ]
    .concat();
    let mut writer = FragmentWriter::new(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        Some(&[0x11, 0x90]),
        Cutting::Caller,
    )
    .unwrap();
    let origin = 23_170_000;
    let mut file = writer
        .push_video(VideoSample {
            data: &avc,
            time: origin,
            decode_time: None,
            key: true,
            cut_here: false,
        })
        .unwrap();
    writer.push_audio(
        include_bytes!("../tests/fixtures/aac-lc.raw"),
        origin + 123_750,
    );
    file.extend(writer.finish(Some(origin + 333_333)));
    let scanned = scan(&file).movie.unwrap();
    assert_eq!(scanned.tracks[1].samples[0].time, 594);
    let plain = progressive(&scanned).unwrap().assemble(&file).unwrap();
    let mvhd = find(&plain, &["moov", "mvhd"])[0];
    let elst = find(&plain, &["moov", "trak", "edts", "elst"])[0];
    let scale = rd32(&plain, mvhd.body + 12) as u64;
    let delay = rd32(&plain, elst.body + 8) as u64;
    assert_eq!((delay * 48_000 + scale / 2) / scale, 594);
}

#[test]
fn desktop_sequence_headers_agree_with_the_decoded_720p_formats() {
    let av1 = crate::av1::config(include_bytes!("../tests/fixtures/av1-720.header")).unwrap();
    assert_eq!((av1.1.width, av1.1.height), (1280, 720));
    assert_eq!(&av1.0[..4], &[0x81, 9, 0x0c, 0]);
    let hevc = crate::hevc::access_unit(include_bytes!("../tests/fixtures/hevc-720.header"));
    let (_, s) = crate::hevc::config(&hevc.vps, &hevc.sps, &hevc.pps).unwrap();
    assert_eq!(
        (s.width, s.height, s.chroma_format, s.bit_depth_luma),
        (1280, 720, 1, 8)
    );
    let avc = crate::avc::access_unit(include_bytes!("../tests/fixtures/h264-720.header"));
    let (_, s) = crate::avc::config(&avc.sps, &avc.pps).unwrap();
    assert_eq!(
        (s.width, s.height, s.profile, s.bit_depth_luma),
        (1280, 720, 100, 8)
    );
}

#[test]
fn explicit_origin_keeps_late_av1_picture_in_fragments_and_edits() {
    use crate::fragment::{FragmentWriter, VideoFormat, VideoSample};
    let mut w = FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::Av1,
            colour: Default::default(),
        },
        None,
        Cutting::Caller,
        200_000_000,
    )
    .unwrap();
    let s = VideoSample {
        data: include_bytes!("../tests/fixtures/av1-720-key.obu"),
        time: 201_370_000,
        decode_time: None,
        key: true,
        cut_here: true,
    };
    let mut input = w.push_video(s).unwrap();
    input.extend(w.finish(Some(s.time + 166_667)));
    let recovered = scan(&input).movie.unwrap();
    assert_eq!(recovered.tracks[0].samples[0].time, 12_330);
    let plain = progressive(&recovered).unwrap().assemble(&input).unwrap();
    let mvhd = find(&plain, &["moov", "mvhd"])[0];
    let elst = find(&plain, &["moov", "trak", "edts", "elst"])[0];
    let scale = rd32(&plain, mvhd.body + 12);
    assert_eq!(
        rd32(&plain, elst.body + 8) as u64 * 1000,
        scale as u64 * 137
    );
}

#[test]
fn av1_sync_samples_need_the_sequence_obu_and_cannot_carry_cto() {
    use crate::fragment::{FragmentWriter, VideoFormat, VideoSample};
    let mut w = FragmentWriter::new(
        VideoFormat {
            codec: Codec::Av1,
            colour: Default::default(),
        },
        None,
        Cutting::Caller,
    )
    .unwrap();
    let data = include_bytes!("../tests/fixtures/av1-720-key.obu");
    let sample = VideoSample {
        data,
        time: 0,
        decode_time: None,
        key: true,
        cut_here: true,
    };
    assert!(
        w.push_video(VideoSample {
            decode_time: Some(-1000),
            ..sample
        })
        .is_err()
    );
    w.push_video(sample).unwrap();
    // Surround a real temporal unit with an optional redundant header and padding.
    let mut padded = data.to_vec();
    padded.extend([0x3a, 1, 0x80, 0x7a, 1, 0]);
    assert_eq!(
        crate::av1::temporal_unit(&padded),
        crate::av1::temporal_unit(data)
    );
    let no_seq: Vec<u8> = crate::av1::obus(data)
        .iter()
        .filter(|o| o.kind != 1)
        .flat_map(|o| o.whole.iter().copied())
        .collect();
    assert_eq!(
        w.push_video(VideoSample {
            data: &no_seq,
            time: 166667,
            ..sample
        }),
        Err(Error::MissingParameterSets)
    );
    w.finish(Some(166667));
    let mut invalid = w.movie().clone();
    invalid.tracks[0].samples[0].cto = 10;
    assert!(progressive(&invalid).is_err());
}

/// Keep the MFT's decode clock and a controlled one-frame presentation delay through finish.
#[test]
#[ignore = "requires ffprobe on PATH"]
fn ffprobe_preserves_h264_composition_delay_when_finishing() {
    use crate::fragment::{FragmentWriter, VideoFormat, VideoSample};
    let access_unit = [
        include_bytes!("../tests/fixtures/h264-720.header").as_slice(),
        include_bytes!("../tests/fixtures/h264-720-idr.annexb").as_slice(),
    ]
    .concat();
    let mut writer = FragmentWriter::new(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        None,
        Cutting::Caller,
    )
    .unwrap();
    let mut fragmented = Vec::new();
    for i in 0..3 {
        let dts = i * 1_000_000;
        fragmented.extend(
            writer
                .push_video(VideoSample {
                    data: &access_unit,
                    time: dts + 1_000_000,
                    decode_time: Some(dts),
                    key: true,
                    cut_here: true,
                })
                .unwrap(),
        );
    }
    fragmented.extend(writer.finish(Some(3_000_000)));
    let finished = progressive(writer.movie())
        .unwrap()
        .assemble(&fragmented)
        .unwrap();
    for (name, bytes) in [("fragmented", fragmented), ("finished", finished)] {
        let file =
            std::env::temp_dir().join(format!("mdcap-mux-cto-{}-{name}.mp4", std::process::id()));
        std::fs::write(&file, bytes).unwrap();
        let probe = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-of",
                "csv=p=0",
                "-show_packets",
                "-show_entries",
                "packet=pts,dts",
            ])
            .arg(&file)
            .output()
            .unwrap();
        std::fs::remove_file(file).unwrap();
        assert!(probe.status.success() && probe.stderr.is_empty());
        assert_eq!(
            String::from_utf8(probe.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            ["9000,0", "18000,9000", "27000,18000"],
            "{name}"
        );
    }
}
