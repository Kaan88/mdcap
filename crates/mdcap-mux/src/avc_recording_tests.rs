use super::*;
use crate::avc::DecoderConfig;
use crate::entry::Colour;
use crate::reader_frag::read_fragmented_index;
use crate::sink::{FragmentBatch, FragmentFile};
use crate::test_support::{TestDir, annex_b, h264_pps, h264_sps_with_transfer, headless_avc_units};
use std::io::Cursor;

fn writer(cutting: Cutting, visible: (u32, u32)) -> FragmentWriter {
    FragmentWriter::new(
        VideoFormat {
            codec: Codec::H264,
            colour: ColourBoxes {
                colour: Some(Colour::desktop_sdr()),
                ..Default::default()
            },
        },
        None,
        cutting,
    )
    .unwrap()
    .with_colour_edits()
    .with_visible_size(visible.0, visible.1)
}

#[test]
fn an_append_only_consumer_gets_no_colour_box_to_go_stale() {
    let format = VideoFormat {
        codec: Codec::H264,
        colour: ColourBoxes {
            colour: Some(Colour::desktop_sdr()),
            ..Default::default()
        },
    };
    // Bytes are concatenated and no batch is ever taken: the retirement cannot be applied.
    let mut writer = FragmentWriter::new(format, None, Cutting::Caller).unwrap();
    let mut file = Vec::new();
    for (index, transfer) in [Some(1), None].into_iter().enumerate() {
        let sps = h264_sps_with_transfer(64, 64, true, transfer);
        let bytes = writer
            .push_video(VideoSample {
                data: &access_unit(&sps),
                time: index as i64 * 10_000_000,
                decode_time: None,
                key: true,
                cut_here: true,
            })
            .unwrap();
        file.extend_from_slice(&bytes);
        assert_eq!(writer.take_avc_colour_removal(), None);
    }
    file.extend_from_slice(&writer.finish(None));
    let entry = &writer.movie().video().unwrap().entry;
    assert_eq!(&entry[4..8], b"avc3");
    assert_eq!(colour(entry), None);
    assert!(!file.windows(4).any(|kind| kind == b"colr"));
    // The same samples through the sink keep the box until it has to be retired.
    let mut editable = FragmentWriter::new(format, None, Cutting::Caller)
        .unwrap()
        .with_colour_edits();
    let init = editable
        .push_video(VideoSample {
            data: &access_unit(&h264_sps_with_transfer(64, 64, true, Some(1))),
            time: 0,
            decode_time: None,
            key: true,
            cut_here: false,
        })
        .unwrap();
    assert!(init.windows(4).any(|kind| kind == b"colr"));
}

fn access_unit(sps: &[u8]) -> Vec<u8> {
    annex_b(&[sps, &h264_pps(), &[0x65, 1]])
}

fn write_sample(writer: &mut FragmentWriter, sink: &mut FragmentFile, sample: VideoSample<'_>) {
    let bytes = writer.push_video(sample).unwrap();
    sink.write_batch(FragmentBatch::take(writer, bytes))
        .unwrap();
}

fn colour(entry: &[u8]) -> Option<&[u8]> {
    crate::boxes::child(&entry[86..], b"colr")
}

fn stored_sps(entry: &[u8]) -> Vec<Vec<u8>> {
    let config = DecoderConfig::from_entry(entry).unwrap();
    avc::access_unit(&config.parameter_sets).sps
}

#[test]
fn uncertain_sps_keeps_original_bytes_and_matching_or_no_colr() {
    let mut unreadable_tail = h264_sps_with_transfer(64, 64, true, Some(1));
    unreadable_tail.push(0x80);
    let mut unknown_profile = unreadable_tail.clone();
    unknown_profile[1] = 200;
    let unknown_colour = [0x67, 100, 0, 42, 0x80]; // truncated after the SPS ID
    for (sps, expected_colour) in [
        (
            unreadable_tail.as_slice(),
            Some(b"nclx\0\x01\0\x01\0\x01\0".as_slice()),
        ),
        (&unknown_profile, None),
        (&unknown_colour, None),
    ] {
        assert!(avc::desktop_srgb_sps(sps).is_none());
        let data = access_unit(sps);
        let mut writer = writer(Cutting::Caller, (64, 64));
        writer
            .push_video(VideoSample {
                data: &data,
                time: 0,
                decode_time: None,
                key: true,
                cut_here: false,
            })
            .unwrap();
        let track = writer.movie().video().unwrap();
        assert_eq!((track.width, track.height), (64, 64));
        assert_eq!(colour(&track.entry), expected_colour);
        assert_eq!(stored_sps(&track.entry), [sps]);
        assert_eq!(
            writer.video[0].data,
            avc::length_prefixed(&[sps, &h264_pps(), &[0x65, 1]])
        );
    }
}

#[test]
fn subset_sps_is_preserved_without_using_base_sps_colour_for_the_whole_track() {
    let base = h264_sps_with_transfer(64, 64, true, Some(1));
    let subset = [0x6f, 118, 0, 42, 0x80];
    let pps = h264_pps();
    let slice = [0x65, 1];
    let data = annex_b(&[&base, &subset, &pps, &slice]);
    let mut writer = writer(Cutting::Caller, (64, 64));
    writer
        .push_video(VideoSample {
            data: &data,
            time: 0,
            decode_time: None,
            key: true,
            cut_here: false,
        })
        .unwrap();
    let track = writer.movie().video().unwrap();
    let normalized = avc::desktop_srgb_sps(&base).unwrap();
    assert_eq!(colour(&track.entry), None);
    assert_eq!(stored_sps(&track.entry), std::slice::from_ref(&normalized));
    assert_eq!(
        writer.video[0].data,
        avc::length_prefixed(&[&normalized, &subset, &pps, &slice])
    );
}

#[test]
fn late_sps_fallback_retires_colr_before_its_sample_becomes_durable() {
    let temp = TestDir::new();
    let path = temp.path().join("part.mp4");
    let mut sink = FragmentFile::create(&path).unwrap();
    let mut writer = writer(Cutting::After(1), (64, 64));
    let mut incompatible = h264_sps_with_transfer(64, 64, true, Some(1));
    let normal = access_unit(&incompatible);
    incompatible.push(0x80);
    let fallback = access_unit(&incompatible);
    for (seq, data) in [&normal, &normal, &fallback, &normal]
        .into_iter()
        .enumerate()
    {
        write_sample(
            &mut writer,
            &mut sink,
            VideoSample {
                data,
                time: seq as i64 * 10_000_000,
                decode_time: None,
                key: true,
                cut_here: false,
            },
        );
        let bytes = std::fs::read(&path).unwrap();
        // A normal init remains tagged until the first fallback. The ambiguous sample has
        // only been buffered at seq 2, so the on-disk box is retired ahead of it.
        if seq > 0 {
            let scanned = read_fragmented_index(&mut Cursor::new(&bytes)).unwrap();
            let video = scanned.movie.video().unwrap();
            assert_eq!(video.samples.len(), seq);
            assert_eq!(colour(&video.entry).is_some(), seq < 2);
            if seq == 3 {
                assert!(crate::boxes::child(&video.entry[86..], b"free").is_some());
                assert_eq!(sample_sps(&bytes, video, 2), [incompatible.clone()]);
                let progressive = movie::progressive(&scanned.movie)
                    .unwrap()
                    .assemble(&bytes)
                    .unwrap();
                let index = crate::reader::read_index(&mut Cursor::new(&progressive)).unwrap();
                let track = index.video().unwrap();
                assert_eq!(colour(&track.entry), None);
                assert_eq!(sample_sps(&progressive, track, 2), [incompatible.clone()]);
            }
        }
    }
}

fn sample_sps(bytes: &[u8], track: &movie::Track, index: usize) -> Vec<Vec<u8>> {
    let mut annex_b = Vec::new();
    let sample = &track.samples[index];
    let start = sample.offset as usize;
    let data = &bytes[start..start + sample.size as usize];
    DecoderConfig::from_entry(&track.entry)
        .unwrap()
        .append_sample(data, &mut annex_b)
        .unwrap();
    avc::access_unit(&annex_b).sps
}

/// The recovered prefix and the progressive rewrite of the same hardware-encoded take,
/// next to the encoder's own stream. The paths are in the returned directory.
struct HeadlessClips {
    _temp: TestDir,
    original: std::path::PathBuf,
    /// Each clip with the number of pictures it holds.
    clips: [(std::path::PathBuf, usize); 2],
}

#[test]
fn headless_h264_keeps_identical_samples_in_progressive_and_recovered_files() {
    headless_clips();
}

/// The same files decoded: the pictures of the encoder's stream, hash for hash, and the
/// colour a player reads. It needs FFmpeg and FFprobe and fails without them: the live
/// batch lists it with those tools and reports it as skipped where they are missing.
#[test]
#[ignore = "requires ffmpeg and ffprobe on PATH"]
fn decoded_h264_pixels_are_identical_in_progressive_and_recovered_files() {
    let (probe, ffmpeg) = (
        required_tool("ffprobe", "MDCAP_TEST_FFPROBE"),
        required_tool("ffmpeg", "MDCAP_TEST_FFMPEG"),
    );
    let HeadlessClips {
        _temp,
        original,
        clips,
    } = headless_clips();
    let before = decoded_hashes(&ffmpeg, &original);
    assert_eq!(before.len(), 9);
    assert!(before.windows(2).all(|pair| pair[0] != pair[1]));
    for (clip, count) in &clips {
        let fields = command_output(
            std::process::Command::new(&probe)
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "stream=color_transfer,color_primaries,color_space,color_range",
                    "-of",
                    "default=nw=1",
                ])
                .arg(clip),
        );
        for field in [
            "color_transfer=iec61966-2-1",
            "color_primaries=bt709",
            "color_space=bt709",
            "color_range=tv",
        ] {
            assert!(
                fields.lines().any(|line| line == field),
                "{clip:?}: {fields}"
            );
        }
        assert_eq!(decoded_hashes(&ffmpeg, clip), before[..*count]);
    }
}

fn headless_clips() -> HeadlessClips {
    let parts = headless_avc_units();
    assert_eq!(parts.len(), 9);
    let initial = avc::access_unit(parts[0]).sps;
    assert_eq!(
        avc::parse_sps(&initial[0])
            .unwrap()
            .colour
            .unwrap()
            .transfer,
        0
    );
    let temp = TestDir::new();
    let path = temp.path().join("hardware.mp4");
    let mut sink = FragmentFile::create(&path).unwrap();
    let mut writer = writer(Cutting::Caller, (320, 180));
    for (i, data) in parts.iter().enumerate() {
        let key = i % 3 == 0;
        write_sample(
            &mut writer,
            &mut sink,
            VideoSample {
                data,
                time: i as i64 * 166_667,
                decode_time: None,
                key,
                cut_here: key,
            },
        );
    }
    let flushed = std::fs::read(&path).unwrap();
    let tail = writer.finish(Some(9 * 166_667));
    let with_torn_tail = [&flushed, &tail[..tail.len() - 1]].concat();
    let recovered = read_fragmented_index(&mut Cursor::new(&with_torn_tail)).unwrap();
    assert_eq!(recovered.whole_end as usize, flushed.len());
    assert_eq!(recovered.fragments, 2);
    let recovered_path = temp.path().join("recovered.mp4");
    std::fs::write(
        &recovered_path,
        &with_torn_tail[..recovered.whole_end as usize],
    )
    .unwrap();

    sink.write_batch(FragmentBatch::take(&mut writer, tail))
        .unwrap();
    let finished = std::fs::read(&path).unwrap();
    let progressive = movie::progressive(writer.movie())
        .unwrap()
        .assemble(&finished)
        .unwrap();
    let progressive_path = temp.path().join("progressive.mp4");
    std::fs::write(&progressive_path, &progressive).unwrap();
    let progressive_index = crate::reader::read_index(&mut Cursor::new(&progressive)).unwrap();

    for (bytes, movie, count) in [
        (&flushed, &recovered.movie, 6),
        (&progressive, &progressive_index, 9),
    ] {
        let track = movie.video().unwrap();
        assert_eq!(track.samples.len(), count);
        assert_eq!(&track.entry[4..8], b"avc3");
        assert_eq!(
            colour(&track.entry),
            Some(b"nclx\0\x01\0\x0d\0\x01\0".as_slice())
        );
        let config = DecoderConfig::from_entry(&track.entry).unwrap();
        let stored = avc::access_unit(&config.parameter_sets);
        assert_eq!(stored.sps, [avc::desktop_srgb_sps(&initial[0]).unwrap()]);
        assert_eq!(stored.pps, avc::access_unit(parts[0]).pps);
        for (original, sample) in parts.iter().zip(&track.samples) {
            let start = sample.offset as usize;
            let mut annex_b = Vec::new();
            config
                .append_sample(&bytes[start..start + sample.size as usize], &mut annex_b)
                .unwrap();
            let old = avc::access_unit(original);
            let new = avc::access_unit(&annex_b);
            assert_eq!(new.pps, old.pps);
            assert_eq!(new.sample, old.sample); // slices and SEI byte-for-byte
            assert_eq!(
                new.sps,
                old.sps
                    .iter()
                    .map(|sps| avc::desktop_srgb_sps(sps).unwrap())
                    .collect::<Vec<_>>()
            );
        }
    }

    let original = temp.path().join("original.h264");
    std::fs::write(&original, parts.concat()).unwrap();
    HeadlessClips {
        _temp: temp,
        original,
        clips: [(recovered_path, 6), (progressive_path, 9)],
    }
}

/// The tool named by `variable`, or `tool` on the path. A test that needs it fails when it
/// cannot be run: it never passes by leaving its checks out.
fn required_tool(tool: &str, variable: &str) -> std::ffi::OsString {
    let path = std::env::var_os(variable).unwrap_or_else(|| tool.into());
    match std::process::Command::new(&path).arg("-version").output() {
        Ok(output) if output.status.success() => path,
        other => panic!("this test requires {tool} ({variable} or the path): {other:?}"),
    }
}

fn command_output(command: &mut std::process::Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn decoded_hashes(ffmpeg: &std::ffi::OsStr, clip: &std::path::Path) -> Vec<String> {
    command_output(
        std::process::Command::new(ffmpeg)
            .args(["-v", "error", "-xerror", "-threads", "1", "-i"])
            .arg(clip)
            .args([
                "-map",
                "0:v:0",
                "-fps_mode",
                "passthrough",
                "-f",
                "framemd5",
                "-",
            ]),
    )
    .lines()
    .filter(|line| !line.starts_with('#') && !line.is_empty())
    .map(|line| line.rsplit_once(',').unwrap().1.trim().to_owned())
    .collect()
}

fn sei_nal(messages: &[(u32, &[u8])]) -> Vec<u8> {
    let rbsp = crate::test_support::sei_rbsp(messages);
    [&[0x06][..], &crate::test_support::escape(&rbsp)].concat()
}

#[test]
fn a_preferred_transfer_in_an_sei_is_made_to_say_srgb_like_the_sps() {
    // The encoder's SPS says BT.709 and its SEI prefers HLG. Both would contradict the
    // file's sRGB. Other messages, before and after, are kept byte for byte.
    let timing = [1u8, 2, 3];
    let sei = sei_nal(&[(1, &timing), (147, &[18]), (5, &[0, 0, 1, 0, 0, 3])]);
    let fixed = sei_nal(&[(1, &timing), (147, &[13]), (5, &[0, 0, 1, 0, 0, 3])]);
    assert_ne!(sei, fixed);
    let sps = h264_sps_with_transfer(64, 64, true, Some(1));
    let normalized = avc::desktop_srgb_sps(&sps).unwrap();
    let data = annex_b(&[&sps, &h264_pps(), &sei, &[0x65, 1]]);
    let mut writer = writer(Cutting::Caller, (64, 64));
    writer
        .push_video(VideoSample {
            data: &data,
            time: 0,
            decode_time: None,
            key: true,
            cut_here: false,
        })
        .unwrap();
    assert_eq!(
        writer.video[0].data,
        avc::length_prefixed(&[&normalized, &h264_pps(), &fixed, &[0x65, 1]])
    );
    let track = writer.movie().video().unwrap();
    assert_eq!(
        colour(&track.entry),
        Some(b"nclx\0\x01\0\x0d\0\x01\0".as_slice())
    );
    // The stored SEI reads back as sRGB and nothing else states a transfer.
    assert_eq!(
        avc::alternative_transfers(&annex_b(&[&fixed])),
        Ok(vec![13])
    );
    // A later picture's SEI is reconciled as well, and the colour box stays.
    let later = annex_b(&[&sei_nal(&[(147, &[1])]), &[0x41, 1]]);
    writer
        .push_video(VideoSample {
            data: &later,
            time: 10_000_000,
            decode_time: None,
            key: false,
            cut_here: false,
        })
        .unwrap();
    assert_eq!(
        writer.video[1].data,
        avc::length_prefixed(&[&sei_nal(&[(147, &[13])]), &[0x41, 1]])
    );
    assert_eq!(writer.take_avc_colour_removal(), None);
}

#[test]
fn an_sei_that_cannot_be_read_is_left_out_of_the_recording() {
    let sps = h264_sps_with_transfer(64, 64, true, Some(1));
    let normalized = avc::desktop_srgb_sps(&sps).unwrap();
    // A message that claims more payload than the unit holds: it may hide anything.
    let torn = [0x06, 147, 9, 18, 0x80];
    let data = annex_b(&[&sps, &h264_pps(), &torn, &[0x65, 1]]);
    let mut writer = writer(Cutting::Caller, (64, 64));
    writer
        .push_video(VideoSample {
            data: &data,
            time: 0,
            decode_time: None,
            key: true,
            cut_here: false,
        })
        .unwrap();
    assert_eq!(
        writer.video[0].data,
        avc::length_prefixed(&[&normalized, &h264_pps(), &[0x65, 1]])
    );
}

#[test]
fn a_preserved_sps_keeps_its_colour_box_only_where_the_sei_agrees() {
    // This SPS cannot be rewritten, so it keeps saying BT.709 and the file says the same.
    let mut preserved = h264_sps_with_transfer(64, 64, true, Some(1));
    preserved.push(0x80);
    assert!(avc::desktop_srgb_sps(&preserved).is_none());
    let sei = sei_nal(&[(147, &[18])]);
    // With a preferred transfer in the first access unit there is no box from the start.
    let mut writer = writer(Cutting::Caller, (64, 64));
    writer
        .push_video(VideoSample {
            data: &annex_b(&[&preserved, &h264_pps(), &sei, &[0x65, 1]]),
            time: 0,
            decode_time: None,
            key: true,
            cut_here: false,
        })
        .unwrap();
    assert_eq!(colour(&writer.movie().video().unwrap().entry), None);

    // When it first arrives later, the box on disk is retired before that sample.
    let temp = TestDir::new();
    let path = temp.path().join("part.mp4");
    let mut sink = FragmentFile::create(&path).unwrap();
    let mut writer = self::writer(Cutting::After(1), (64, 64));
    let plain = access_unit(&preserved);
    let preferring = annex_b(&[&preserved, &h264_pps(), &sei, &[0x65, 1]]);
    for (seq, data) in [&plain, &plain, &preferring, &plain]
        .into_iter()
        .enumerate()
    {
        write_sample(
            &mut writer,
            &mut sink,
            VideoSample {
                data,
                time: seq as i64 * 10_000_000,
                decode_time: None,
                key: true,
                cut_here: false,
            },
        );
        if seq > 0 {
            let bytes = std::fs::read(&path).unwrap();
            let scanned = read_fragmented_index(&mut Cursor::new(&bytes)).unwrap();
            let video = scanned.movie.video().unwrap();
            assert_eq!(video.samples.len(), seq);
            assert_eq!(
                colour(&video.entry),
                (seq < 2).then_some(b"nclx\0\x01\0\x01\0\x01\0".as_slice()),
                "sample {seq}"
            );
        }
    }
}
