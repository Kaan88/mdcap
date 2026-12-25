//! Streaming export; all file and mux work runs on the export worker.
#[path = "export/chat.rs"]
pub(super) mod chat;
use super::Range;
use mdcap_library::FreeSpace;
use mdcap_mux::{
    cut::Run,
    movie::{Movie, Rewrite},
};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(test)]
#[allow(clippy::too_many_arguments)] // The worker owns these independent export inputs.
pub(super) fn run(
    source: &Path,
    folder: &Path,
    name: &str,
    movie: &Movie,
    range: Range,
    full: bool,
    cancel: &AtomicBool,
    progress: impl FnMut(u8),
) -> io::Result<PathBuf> {
    run_validated(
        source,
        folder,
        name,
        movie,
        &[range],
        full,
        None,
        None,
        cancel,
        progress,
    )
}

/// Exports the kept pieces (all of the source when `full`). `resolved` is the pieces already
/// resolved against this movie's video track, when the window has them.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_validated(
    source: &Path,
    folder: &Path,
    name: &str,
    movie: &Movie,
    kept: &[Range],
    full: bool,
    validated_end: Option<u64>,
    resolved: Option<Vec<Run>>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u8),
) -> io::Result<PathBuf> {
    let mut input = File::open(source)?;
    let rewrite = if full {
        None
    } else {
        let pieces: Vec<(i64, i64)> = kept.iter().map(|r| (r.start, r.end)).collect();
        Some(
            resolved
                .map_or_else(
                    || mdcap_mux::cut::cut_frame_ends(movie, &pieces),
                    |runs| mdcap_mux::cut::build_frame_ends(movie, &runs),
                )
                .map_err(io::Error::other)?
                .rewrite,
        )
    };
    let total = rewrite
        .as_ref()
        .map_or(
            validated_end.unwrap_or(input.metadata()?.len()),
            Rewrite::len,
        )
        .max(1);
    std::fs::create_dir_all(folder)?;
    check_space(folder, total, &mdcap_library::SystemFreeSpace)?;
    let result = mdcap_library::publish_stream(folder, name, cancel, |out| {
        let mut done = rewrite.as_ref().map_or(0, |r| r.header.len() as u64);
        let mut last = 255;
        let mut copy = |offset: u64, len: u64, out: &mut File| -> io::Result<()> {
            input.seek(SeekFrom::Start(offset))?;
            let mut remaining = len;
            let mut buf = [0u8; 65536];
            while remaining > 0 {
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Export cancelled",
                    ));
                }
                let n = usize::try_from(remaining.min(buf.len() as u64)).unwrap();
                input.read_exact(&mut buf[..n])?;
                out.write_all(&buf[..n])?;
                remaining -= n as u64;
                done += n as u64;
                let percent = ((u128::from(done) * 100 / u128::from(total)).min(99)) as u8;
                if percent != last {
                    progress(percent);
                    last = percent;
                }
            }
            Ok(())
        };
        if let Some(rewrite) = &rewrite {
            out.write_all(&rewrite.header)?;
            for range in &rewrite.copies {
                copy(range.offset, range.len, out)?;
            }
        } else {
            copy(0, total, out)?;
        }
        Ok(())
    });
    if result.is_ok() {
        progress(100);
    }
    result
}

fn check_space(folder: &Path, total: u64, space: &dyn FreeSpace) -> io::Result<()> {
    let free = space.free_bytes(folder)?;
    let required = total.saturating_add(mdcap_library::SCRATCH_MARGIN);
    if free < required {
        return Err(io::Error::other(format!(
            "Not enough free space: {free} bytes available, {required} needed"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    #[test]
    fn space_check_includes_scratch_margin() {
        struct Space(u64);
        impl FreeSpace for Space {
            fn free_bytes(&self, _: &Path) -> io::Result<u64> {
                Ok(self.0)
            }
        }
        let needed = mdcap_library::SCRATCH_MARGIN + 42;
        assert!(check_space(Path::new("."), 42, &Space(needed - 1)).is_err());
        assert!(check_space(Path::new("."), 42, &Space(needed)).is_ok());
    }
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "mdcap-export-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    const SOURCE: &[u8] =
        include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.progressive.mp4");
    fn hash(bytes: &[u8]) -> u64 {
        bytes.iter().fold(14695981039346656037u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(1099511628211)
        })
    }
    fn fixture(dir: &Path) -> (PathBuf, Movie) {
        let path = dir.join("source.mp4");
        fs::write(&path, SOURCE).unwrap();
        let movie = mdcap_mux::reader::read_index(&mut File::open(&path).unwrap()).unwrap();
        (path, movie)
    }
    #[test]
    fn export_reopens_with_matching_packets_and_offsets_and_never_overwrites() {
        let tmp = Temp::new();
        let (source, movie) = fixture(&tmp.0);
        let video = movie.video().unwrap();
        let end = mdcap_mux::movie::to_100ns(
            video.samples[video.samples.len() / 2].time,
            video.timescale,
        );
        let range = Range { start: 0, end };
        let cut = mdcap_mux::cut::cut_frame_end(&movie, 0, end).unwrap();
        let cancel = AtomicBool::new(false);
        let folder = tmp.0.join("out");
        let first = run(
            &source,
            &folder,
            "clip (trimmed).mp4",
            &movie,
            range,
            false,
            &cancel,
            |_| {},
        )
        .unwrap();
        let second = run(
            &source,
            &folder,
            "clip (trimmed).mp4",
            &movie,
            range,
            false,
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_ne!(first, second);
        assert_eq!(second.file_name().unwrap(), "clip (trimmed) (2).mp4");
        let bytes = fs::read(&first).unwrap();
        let result = mdcap_mux::reader::read_index(&mut std::io::Cursor::new(&bytes)).unwrap();
        let (start, end) = cut.kept[0];
        for track in &result.tracks {
            let original = movie.tracks.iter().find(|t| t.kind == track.kind).unwrap();
            let selected: Vec<_> = original
                .samples
                .iter()
                .filter(|s| {
                    let pts = mdcap_mux::movie::to_100ns(
                        s.time.saturating_add_signed(i64::from(s.cto)),
                        original.timescale,
                    );
                    pts >= start && pts < end
                })
                .collect();
            assert_eq!(track.samples.len(), selected.len());
            for (actual, expected) in track.samples.iter().zip(selected) {
                assert_eq!(
                    hash(&bytes[actual.offset as usize..][..actual.size as usize]),
                    hash(&SOURCE[expected.offset as usize..][..expected.size as usize])
                );
                let src = mdcap_mux::movie::to_100ns(expected.time, original.timescale);
                let dst = mdcap_mux::movie::to_100ns(actual.time, track.timescale);
                assert!((src - dst - start).abs() <= 1);
            }
        }
        assert_eq!(hash(&fs::read(&source).unwrap()), hash(SOURCE));
    }
    #[test]
    fn cancelled_export_removes_the_stage() {
        let tmp = Temp::new();
        let (source, movie) = fixture(&tmp.0);
        let cancel = AtomicBool::new(false);
        let folder = tmp.0.join("out");
        let range = Range {
            start: 0,
            end: movie.video().unwrap().presentation_end_100ns(),
        };
        let result = run(
            &source,
            &folder,
            "clip.mp4",
            &movie,
            range,
            true,
            &cancel,
            |_| cancel.store(true, Ordering::Relaxed),
        );
        assert!(result.is_err());
        assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
        assert_eq!(hash(&fs::read(source).unwrap()), hash(SOURCE));
    }
    #[test]
    fn close_cancellation_finishes_before_deadline_and_cleans_stage() {
        use std::sync::{Arc, mpsc};
        let tmp = Temp::new();
        let (source, movie) = fixture(&tmp.0);
        let end = movie.video().unwrap().presentation_end_100ns();
        let folder = tmp.0.join("out");
        let target = folder.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = run(
                &source,
                &target,
                "clip.mp4",
                &movie,
                Range { start: 0, end },
                true,
                &worker_cancel,
                |_| {
                    let _ = started_tx.send(());
                    while !worker_cancel.load(Ordering::Relaxed) {
                        std::thread::yield_now();
                    }
                },
            );
            done_tx.send(result).unwrap();
        });
        started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(
            done_rx
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .is_err()
        );
        worker.join().unwrap();
        assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
    }
    #[test]
    fn middle_cut_export_streams_the_closed_up_pieces_and_leaves_the_source() {
        let tmp = Temp::new();
        let (source, movie) = fixture(&tmp.0);
        let end = movie.video().unwrap().presentation_end_100ns();
        let kept = [
            Range {
                start: 0,
                end: end / 4,
            },
            Range {
                start: end / 2,
                end: end * 3 / 4,
            },
        ];
        let pieces = [(0, end / 4), (end / 2, end * 3 / 4)];
        let expected = mdcap_mux::cut::cut_frame_ends(&movie, &pieces).unwrap();
        let runs = mdcap_mux::cut::FrameBoundaries::new(movie.video().unwrap())
            .resolve(&pieces)
            .unwrap();
        for resolved in [None, Some(runs)] {
            let output = run_validated(
                &source,
                &tmp.0.join("out"),
                "cut.mp4",
                &movie,
                &kept,
                false,
                None,
                resolved,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
            let bytes = fs::read(&output).unwrap();
            assert_eq!(bytes, expected.rewrite.assemble(SOURCE).unwrap());
            assert!(mdcap_mux::reader::read_index(&mut std::io::Cursor::new(&bytes)).is_ok());
            fs::remove_file(output).unwrap();
        }
        assert_eq!(fs::read(source).unwrap(), SOURCE);
    }
    #[test]
    fn torn_fragment_export_copies_only_the_validated_prefix() {
        let tmp = Temp::new();
        let source = tmp.0.join("torn.mp4");
        let mut bytes =
            include_bytes!("../../../mdcap-mux/tests/fixtures/no-pause-56930bc.fragmented.mp4")
                .to_vec();
        bytes.extend_from_slice(b"torn-tail");
        fs::write(&source, &bytes).unwrap();
        let indexed =
            mdcap_mux::reader_frag::read_fragmented_index(&mut File::open(&source).unwrap())
                .unwrap();
        assert!(indexed.lost_bytes() > 0);
        let end = indexed.movie.video().unwrap().presentation_end_100ns();
        let mut progress = Vec::new();
        let output = run_validated(
            &source,
            &tmp.0.join("out"),
            "out.mp4",
            &indexed.movie,
            &[Range { start: 0, end }],
            true,
            Some(indexed.whole_end),
            None,
            &AtomicBool::new(false),
            |p| progress.push(p),
        )
        .unwrap();
        assert_eq!(
            fs::read(output).unwrap(),
            bytes[..indexed.whole_end as usize]
        );
        assert_eq!(progress.last(), Some(&100));
        assert!(progress[..progress.len() - 1].iter().all(|&p| p < 100));
        assert_eq!(fs::read(source).unwrap(), bytes);
    }
    #[test]
    fn trimmed_progress_finishes_after_publishing() {
        let tmp = Temp::new();
        let (source, movie) = fixture(&tmp.0);
        let end = movie.video().unwrap().presentation_end_100ns();
        let folder = tmp.0.join("out");
        let mut progress = Vec::new();
        run(
            &source,
            &folder,
            "out.mp4",
            &movie,
            Range { start: 0, end },
            false,
            &AtomicBool::new(false),
            |p| {
                if p == 100 {
                    assert!(folder.join("out.mp4").exists());
                }
                progress.push(p);
            },
        )
        .unwrap();
        assert_eq!(progress.last(), Some(&100));
    }
    #[test]
    fn reads_packet_offsets_past_four_gib_from_sparse_file() {
        let tmp = Temp::new();
        let (_, mut movie) = fixture(&tmp.0);
        let source = tmp.0.join("sparse.mp4");
        File::create(&source).unwrap();
        let status = std::process::Command::new("fsutil")
            .args(["sparse", "setflag"])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let mut file = File::options().write(true).open(&source).unwrap();
        for track in &mut movie.tracks {
            for sample in &mut track.samples {
                let from = sample.offset as usize;
                let data = &SOURCE[from..][..sample.size as usize];
                sample.offset += 1u64 << 32;
                file.seek(SeekFrom::Start(sample.offset)).unwrap();
                file.write_all(data).unwrap();
            }
        }
        drop(file);
        let range = Range {
            start: 0,
            end: movie.video().unwrap().presentation_end_100ns(),
        };
        let output = run(
            &source,
            &tmp.0.join("out"),
            "sparse.mp4",
            &movie,
            range,
            false,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let bytes = fs::read(output).unwrap();
        let result = mdcap_mux::reader::read_index(&mut std::io::Cursor::new(&bytes)).unwrap();
        for (t, original) in result.tracks.iter().zip(&movie.tracks) {
            for (a, b) in t.samples.iter().zip(&original.samples) {
                let from = (b.offset - (1u64 << 32)) as usize;
                assert_eq!(
                    hash(&bytes[a.offset as usize..][..a.size as usize]),
                    hash(&SOURCE[from..][..b.size as usize])
                );
            }
        }
    }
    #[test]
    fn exports_from_a_reopened_sparse_co64_movie() {
        let tmp = Temp::new();
        let (_, movie) = fixture(&tmp.0);
        let mut track = movie.video().unwrap().clone();
        let original = track.samples[0];
        let data = &SOURCE[original.offset as usize..][..original.size as usize];
        track.timescale = 1000;
        track.samples = vec![
            mdcap_mux::movie::Sample {
                offset: 0,
                size: u32::MAX,
                time: 0,
                duration: 100,
                cto: 0,
                key: true,
            },
            mdcap_mux::movie::Sample {
                offset: 1u64 << 32,
                size: original.size,
                time: 100,
                duration: 100,
                cto: 0,
                key: true,
            },
        ];
        let layout = mdcap_mux::movie::progressive(&Movie {
            tracks: vec![track],
        })
        .unwrap();
        assert!(layout.header.windows(4).any(|w| w == b"co64"));
        let source = tmp.0.join("co64.mp4");
        File::create(&source).unwrap();
        assert!(
            std::process::Command::new("fsutil")
                .args(["sparse", "setflag"])
                .arg(&source)
                .status()
                .unwrap()
                .success()
        );
        let mut file = File::options().write(true).open(&source).unwrap();
        file.write_all(&layout.header).unwrap();
        file.set_len(layout.len()).unwrap();
        file.seek(SeekFrom::Start(
            layout.header.len() as u64 + u64::from(u32::MAX),
        ))
        .unwrap();
        file.write_all(data).unwrap();
        drop(file);
        let movie = mdcap_mux::reader::read_index(&mut File::open(&source).unwrap()).unwrap();
        assert!(movie.video().unwrap().samples[1].offset > (1u64 << 32));
        let output = run(
            &source,
            &tmp.0.join("out"),
            "co64.mp4",
            &movie,
            Range {
                start: 1_000_000,
                end: 2_000_000,
            },
            false,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let bytes = fs::read(output).unwrap();
        let reopened = mdcap_mux::reader::read_index(&mut std::io::Cursor::new(&bytes)).unwrap();
        let sample = &reopened.video().unwrap().samples[0];
        assert_eq!(
            hash(&bytes[sample.offset as usize..][..sample.size as usize]),
            hash(data)
        );
    }
    #[test]
    #[ignore = "requires ffprobe on PATH"]
    fn ffprobe_reads_export() {
        let tmp = Temp::new();
        let (source, movie) = fixture(&tmp.0);
        let end = movie.video().unwrap().presentation_end_100ns();
        let output = run(
            &source,
            &tmp.0.join("out"),
            "clip.mp4",
            &movie,
            Range { start: 0, end },
            false,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let status = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-show_streams"])
            .arg(output)
            .status()
            .unwrap();
        assert!(status.success());
    }
}
