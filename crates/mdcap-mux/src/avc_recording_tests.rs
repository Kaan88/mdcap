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
    .with_visible_size(visible.0, visible.1)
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

#[test]
fn headless_h264_keeps_identical_pixels_in_progressive_and_recovered_files() {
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
    if let (Some(probe), Some(ffmpeg)) = (
        media_tool("ffprobe", "MDCAP_TEST_FFPROBE"),
        media_tool("ffmpeg", "MDCAP_TEST_FFMPEG"),
    ) {
        let before = decoded_hashes(&ffmpeg, &original);
        assert_eq!(before.len(), 9);
        assert!(before.windows(2).all(|pair| pair[0] != pair[1]));
        for (clip, count) in [(&recovered_path, 6), (&progressive_path, 9)] {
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
            assert_eq!(decoded_hashes(&ffmpeg, clip), before[..count]);
        }
    }
}

fn media_tool(tool: &str, variable: &str) -> Option<std::ffi::OsString> {
    let explicit = std::env::var_os(variable);
    let path = explicit.clone().unwrap_or_else(|| tool.into());
    match std::process::Command::new(&path).arg("-version").output() {
        Ok(output) if output.status.success() => Some(path),
        Err(error) if explicit.is_none() && error.kind() == std::io::ErrorKind::NotFound => None,
        other => panic!("cannot run {tool}: {other:?}"),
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
