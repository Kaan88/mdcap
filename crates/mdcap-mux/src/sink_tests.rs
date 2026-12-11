use super::*;

#[test]
fn mandatory_colour_edit_failure_prevents_the_append() {
    let temp = crate::test_support::TestDir::new();
    let path = temp.path().join("colour-edit.mp4");
    let mut sink = FragmentFile::create(&path).unwrap();
    sink.write_batch(FragmentBatch {
        bytes: b"original".to_vec(),
        patches: Vec::new(),
        remove_avc_colr: None,
    })
    .unwrap();
    assert!(
        sink.write_batch(FragmentBatch {
            bytes: b"incompatible samples".to_vec(),
            patches: Vec::new(),
            remove_avc_colr: Some(6),
        })
        .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
}
use crate::fragment::{AudioOutcome, Codec, Cutting, VideoFormat, VideoSample};
use crate::movie::{self, progressive};
use crate::scan::scan;
use crate::test_support::{ASC, TestDir, find, one, rd32};

#[derive(Clone, Copy, PartialEq, Eq)]
enum PatchMode {
    Apply,
    Omit,
    Tear,
}

fn write_checkpoint_file(path: &Path, mode: PatchMode, resume_video: bool) {
    let key = [
        include_bytes!("../tests/fixtures/h264-720.header").as_slice(),
        include_bytes!("../tests/fixtures/h264-720-idr.annexb").as_slice(),
    ]
    .concat();
    let aac = include_bytes!("../tests/fixtures/aac-lc.raw");
    let mut writer = FragmentWriter::new_at(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        Some(&ASC),
        Cutting::Caller,
        0,
    )
    .unwrap();
    let sample = |time| VideoSample {
        data: &key,
        time,
        decode_time: None,
        key: true,
        cut_here: false,
    };
    let at = |i: u64| movie::to_100ns(i * 1024, 48_000);
    let mut sink = FragmentFile::create(path).unwrap();
    let bytes = writer.push_video(sample(0)).unwrap();
    sink.write_batch(FragmentBatch::take(&mut writer, bytes))
        .unwrap();
    assert_eq!(writer.push_audio(aac, 0), AudioOutcome::Accepted);
    let bytes = writer.checkpoint(at(1)).unwrap();
    sink.write_batch(FragmentBatch::take(&mut writer, bytes))
        .unwrap();
    let prefix = std::fs::read(path).unwrap();
    for i in 1..4 {
        assert_eq!(writer.push_audio(aac, at(i)), AudioOutcome::Accepted);
    }
    let mut offset = None;
    if resume_video {
        let bytes = writer.push_video(sample(at(3))).unwrap();
        let mut batch = FragmentBatch::take(&mut writer, bytes);
        assert!(batch.bytes.is_empty());
        offset = Some(batch.patches[0].offset);
        if mode != PatchMode::Apply {
            batch.patches.clear();
        }
        sink.write_batch(batch).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), prefix);
    }
    let bytes = writer.finish(Some(at(4)));
    let mut batch = FragmentBatch::take(&mut writer, bytes);
    if !resume_video {
        offset = Some(batch.patches[0].offset);
        if mode != PatchMode::Apply {
            batch.patches.clear();
        }
    }
    assert_eq!(sink.write_batch(batch).unwrap(), WriteReport::default());
    drop(sink);
    let offset = offset.unwrap();
    if mode == PatchMode::Tear {
        let mut damage = OpenOptions::new().write(true).open(path).unwrap();
        damage.seek(SeekFrom::Start(offset)).unwrap();
        damage.write_all(&0xf123_4567u32.to_be_bytes()).unwrap();
        damage.sync_data().unwrap();
    }
    let expected_raw = match mode {
        PatchMode::Apply => {
            if resume_video {
                5760
            } else {
                7680
            }
        }
        PatchMode::Omit => 1920,
        PatchMode::Tear => 0xf123_4567,
    };
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(rd32(&bytes, offset as usize), expected_raw);
    assert_eq!(bytes.len() as u64, writer.bytes_written());
    let recovered = scan(&bytes);
    assert_eq!(recovered.problem, None);
    assert_eq!(recovered.duration_100ns, at(4));
    let m = recovered.movie.unwrap();
    assert_eq!(&m, writer.movie());
    assert_eq!(m.tracks[0].end(), 7680);
    assert_eq!(m.tracks[1].end(), 4096);
    let ordinary = progressive(&m).unwrap().assemble(&bytes).unwrap();
    let mvhd = one(&ordinary, None, &["moov", "mvhd"]);
    assert_eq!(rd32(&ordinary, mvhd.body + 16), at(4) as u32);
    let mdhd = find(&ordinary, &["moov", "trak", "mdia", "mdhd"]);
    assert_eq!(rd32(&ordinary, mdhd[0].body + 16), 7680);
    assert_eq!(rd32(&ordinary, mdhd[1].body + 16), 4096);
}

#[test]
fn real_file_sink_applies_patch_after_writing_the_timing_boundary() {
    let temp = TestDir::new();
    for resume in [true, false] {
        let path = temp.path().join(format!("applied-{resume}.mp4"));
        write_checkpoint_file(&path, PatchMode::Apply, resume);
        assert_eq!(
            FragmentFile::create(&path).err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
    }
}

#[test]
fn real_file_recovery_restores_missing_duration_patch() {
    let temp = TestDir::new();
    for resume in [true, false] {
        write_checkpoint_file(
            &temp.path().join(format!("missing-{resume}.mp4")),
            PatchMode::Omit,
            resume,
        );
    }
}

#[test]
fn real_file_recovery_clamps_torn_duration_patch() {
    let temp = TestDir::new();
    for resume in [true, false] {
        write_checkpoint_file(
            &temp.path().join(format!("torn-{resume}.mp4")),
            PatchMode::Tear,
            resume,
        );
    }
}

#[test]
fn real_file_scanner_caps_audio_duration_at_next_tfdt() {
    let temp = TestDir::new();
    let path = temp.path().join("large-aac-duration.mp4");
    write_checkpoint_file(&path, PatchMode::Apply, true);
    let bytes = std::fs::read(&path).unwrap();
    let runs = find(&bytes, &["moof", "traf", "trun"]);
    let first_audio_duration = runs[1].body + 12;
    assert_eq!(rd32(&bytes, first_audio_duration), 1024);
    let mut damage = OpenOptions::new().write(true).open(&path).unwrap();
    damage
        .seek(SeekFrom::Start(first_audio_duration as u64))
        .unwrap();
    damage.write_all(&u32::MAX.to_be_bytes()).unwrap();
    drop(damage);
    let recovered = scan(&std::fs::read(path).unwrap());
    let sound = recovered.movie.unwrap().tracks.pop().unwrap();
    assert_eq!(
        sound
            .samples
            .iter()
            .map(|s| (s.time, s.duration))
            .collect::<Vec<_>>(),
        [(0, 1024), (1024, 1024), (2048, 1024), (3072, 1024)]
    );
}

#[test]
#[ignore = "requires ffprobe on PATH"]
fn ffprobe_reads_a_paused_finish_with_a_video_timing_boundary() {
    let temp = TestDir::new();
    let path = temp.path().join("audio-tail.mp4");
    write_checkpoint_file(&path, PatchMode::Apply, false);
    let result = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_packets",
            "-show_entries",
            "stream=duration_ts,nb_read_packets",
            "-of",
            "compact",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{result:?}"
    );
    let fields = String::from_utf8(result.stdout).unwrap();
    assert_eq!(
        fields.lines().collect::<Vec<_>>(),
        [
            "stream|duration_ts=7680|nb_read_packets=1",
            "stream|duration_ts=4096|nb_read_packets=4",
        ]
    );
}

#[test]
fn out_of_bounds_patch_is_reported_without_damaging_the_append() {
    let temp = TestDir::new();
    let path = temp.path().join("bounds.mp4");
    let mut sink = FragmentFile::create(&path).unwrap();
    sink.write_batch(FragmentBatch {
        bytes: vec![1, 2, 3, 4],
        patches: Vec::new(),
        remove_avc_colr: None,
    })
    .unwrap();
    let report = sink
        .write_batch(FragmentBatch {
            bytes: vec![5, 6, 7, 8],
            remove_avc_colr: None,
            patches: vec![VideoDurationPatch {
                offset: 2,
                duration: 9,
            }],
        })
        .unwrap();
    assert_eq!(report.failed_patches, 1);
    assert_eq!(std::fs::read(&path).unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);
}
