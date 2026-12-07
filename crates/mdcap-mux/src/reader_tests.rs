use super::*;
use crate::cut::groups;
use crate::fragment::{Codec, Cutting};
use crate::movie::{Rewrite, progressive};
use crate::scan::scan;
use crate::test_support::*;
use std::fs::File;
use std::io::{Cursor, Write};
use std::path::Path;

/// Writes a rewrite to disk the way the recorder does: the header, then each range streamed
/// from the old file.
fn stream(r: &Rewrite, old: &Path, new: &Path) {
    let mut src = File::open(old).unwrap();
    let mut dst = File::create(new).unwrap();
    dst.write_all(&r.header).unwrap();
    for c in &r.copies {
        src.seek(SeekFrom::Start(c.offset)).unwrap();
        let n = io::copy(&mut Read::by_ref(&mut src).take(c.len), &mut dst).unwrap();
        assert_eq!(n, c.len);
    }
    dst.sync_all().unwrap();
}

#[test]
fn a_reopened_finished_file_gives_back_the_writers_index_and_payloads() {
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let dir = TestDir::new();
        let fr = frames(codec, 150, 30, 60, false);
        let (file, w, _) = record(codec, &fr, true, Cutting::After(10_000_000));
        let part = dir.path().join("clip.part.mp4");
        std::fs::write(&part, &file).unwrap();
        let r = progressive(w.movie()).unwrap();
        let done = dir.path().join("clip.mp4");
        stream(&r, &part, &done);

        let mut f = File::open(&done).unwrap();
        let m = read_index(&mut f).unwrap();
        let mut old = File::open(&part).unwrap();
        let wm = w.movie();
        assert_eq!(m.tracks.len(), wm.tracks.len());
        for (t, wt) in m.tracks.iter().zip(&wm.tracks) {
            assert_eq!(
                (t.id, t.kind, t.timescale, t.width, t.height, &t.entry),
                (wt.id, wt.kind, wt.timescale, wt.width, wt.height, &wt.entry)
            );
            assert_eq!(t.samples.len(), wt.samples.len());
            for (i, (s, ws)) in t.samples.iter().zip(&wt.samples).enumerate() {
                assert_eq!(
                    (s.size, s.time, s.cto, s.key),
                    (ws.size, ws.time, ws.cto, ws.key)
                );
                let next = t.samples.get(i + 1).map_or(ws.duration as u64, |n| n.time);
                let expect = if i + 1 < t.samples.len() {
                    next - s.time
                } else {
                    ws.duration as u64
                };
                assert_eq!(s.duration as u64, expect);
                assert_eq!(
                    read_sample(&mut f, s).unwrap(),
                    read_sample(&mut old, ws).unwrap(),
                    "payload of sample {i}"
                );
            }
            assert_eq!(t.end(), wt.end());
        }
        assert_eq!(groups(m.video().unwrap()), groups(wm.video().unwrap()));
        // The index read back rebuilds the very same header.
        assert_eq!(progressive(&m).unwrap().header, r.header);
    }
}

#[test]
fn composition_offsets_sync_samples_and_a_start_delay_survive() {
    let dir = TestDir::new();
    let old: Vec<u8> = (0..4000u32).map(|i| (i * 7 % 251) as u8).collect();
    let part = dir.path().join("old.bin");
    std::fs::write(&part, &old).unwrap();
    let s = |offset, size, time, duration, cto, key| Sample {
        offset,
        size,
        time,
        duration,
        cto,
        key,
    };
    let entry = |k: &[u8; 4]| [&[0, 0, 0, 8][..], k].concat();
    let movie = Movie {
        tracks: vec![
            Track {
                id: 1,
                kind: Kind::Video,
                timescale: 90_000,
                width: 64,
                height: 48,
                entry: entry(b"avc1"),
                samples: vec![
                    s(10, 100, 3000, 3000, 3000, true),
                    s(110, 50, 6000, 3000, 6000, false),
                    s(400, 70, 9000, 3000, -3000, false),
                    s(470, 90, 12000, 2500, 0, true),
                ],
            },
            Track {
                id: 2,
                kind: Kind::Audio,
                timescale: 48_000,
                width: 0,
                height: 0,
                entry: entry(b"mp4a"),
                samples: vec![
                    s(160, 200, 1919, 1024, 0, true),
                    s(360, 40, 2943, 1024, 0, true),
                ],
            },
        ],
    };
    let r = progressive(&movie).unwrap();
    let done = dir.path().join("clip.mp4");
    stream(&r, &part, &done);
    let mut f = File::open(&done).unwrap();
    let m = read_index(&mut f).unwrap();
    for (t, ot) in m.tracks.iter().zip(&movie.tracks) {
        for (a, b) in t.samples.iter().zip(&ot.samples) {
            assert_eq!(
                (a.size, a.time, a.duration, a.cto, a.key),
                (b.size, b.time, b.duration, b.cto, b.key)
            );
            let want = &old[b.offset as usize..][..b.size as usize];
            assert_eq!(read_sample(&mut f, a).unwrap(), want);
        }
    }
}

#[test]
fn past_4_gib_the_64_bit_offsets_are_read_without_touching_the_media() {
    let big = 3u32 << 30;
    let s = |offset, time, key| Sample {
        offset,
        size: big,
        time,
        duration: 3000,
        cto: 0,
        key,
    };
    let movie = Movie {
        tracks: vec![Track {
            id: 1,
            kind: Kind::Video,
            timescale: 90_000,
            width: 64,
            height: 48,
            entry: b"\0\0\0\x08avc1".to_vec(),
            samples: vec![s(100, 0, true), s(100 + big as u64, 3000, false)],
        }],
    };
    let r = progressive(&movie).unwrap();
    assert!(!find(&r.header, &["moov", "trak", "mdia", "minf", "stbl", "co64"]).is_empty());
    // A file of the full length whose bytes past the header are never asked for.
    let mut rd = Reader::new(r.len());
    while let Need::Read { offset, len } = rd.need() {
        let a = offset as usize;
        assert!(
            a + len as usize <= r.header.len(),
            "the reader asked for media bytes"
        );
        rd.supply(&r.header[a..a + len as usize]);
    }
    let m = rd.result().unwrap();
    let h = r.header.len() as u64;
    let got: Vec<(u64, u64, bool)> = m.tracks[0]
        .samples
        .iter()
        .map(|s| (s.offset, s.time, s.key))
        .collect();
    assert_eq!(got, vec![(h, 0, true), (h + big as u64, 3000, false)]);
}

fn finished_clip() -> (Vec<u8>, Movie) {
    let fr = frames(Codec::H264, 40, 10, 60, false);
    let (file, w, _) = record(Codec::H264, &fr, true, Cutting::After(10_000_000));
    let r = progressive(w.movie()).unwrap();
    // Small synthetic fixture: assembled in memory on purpose.
    (r.assemble(&file).unwrap(), w.movie().clone())
}

fn read_bytes(d: &[u8]) -> Result<Movie, Error> {
    let mut r = Reader::new(d.len() as u64);
    while let Need::Read { offset, len } = r.need() {
        let a = offset as usize;
        r.supply(&d[a..(a + len as usize).min(d.len())]);
    }
    r.result()
}

#[test]
fn damaged_or_foreign_files_are_refused() {
    let (good, _) = finished_clip();
    assert!(read_bytes(&good).is_ok());
    assert!(read_bytes(&[]).is_err());
    // Cut short: the mdat claims more than the file holds.
    assert!(read_bytes(&good[..good.len() - 1]).is_err());
    // A chunk offset pointing past the media data.
    let mut bad = good.clone();
    let stco = find(&bad, &["moov", "trak", "mdia", "minf", "stbl", "stco"])[0];
    let at = stco.body + 8;
    bad[at..at + 4].copy_from_slice(&(good.len() as u32 - 4).to_be_bytes());
    assert_eq!(
        read_bytes(&bad),
        Err(Error::Malformed("a sample lies outside the media data"))
    );
    // A chunk offset pointing into the moov.
    let mut bad = good.clone();
    bad[at..at + 4].copy_from_slice(&40u32.to_be_bytes());
    assert!(read_bytes(&bad).is_err());
    // stsz counting one more sample than the tables describe.
    let mut bad = good.clone();
    let stsz = find(&bad, &["moov", "trak", "mdia", "minf", "stbl", "stsz"])[0];
    let n = rd32(&bad, stsz.body + 8);
    bad[stsz.body + 8..stsz.body + 12].copy_from_slice(&(n + 1).to_be_bytes());
    assert!(read_bytes(&bad).is_err());
    // An edit that starts the media later is not ours.
    let mut bad = good.clone();
    let elst = find(&bad, &["moov", "trak", "edts", "elst"])[0];
    let v1 = bad[elst.body] == 1;
    let last_media = elst.end - if v1 { 12 } else { 8 };
    bad[last_media + 3] = 1;
    assert_eq!(
        read_bytes(&bad),
        Err(Error::Malformed("an edit list other than a start delay"))
    );
    // A fragmented recording goes to scan instead.
    let fr = frames(Codec::H264, 20, 10, 60, false);
    let (frag, _, _) = record(Codec::H264, &fr, false, Cutting::After(10_000_000));
    assert!(scan(&frag).movie.is_some());
    assert!(read_bytes(&frag).is_err());
    // Any truncation of the header is refused, never a panic.
    let moov = find(&good, &["moov"])[0];
    for cut in 0..moov.end {
        assert!(read_bytes(&good[..cut]).is_err(), "cut at {cut}");
    }
}

#[test]
fn read_index_reports_malformed_files_as_invalid_data() {
    let e = read_index(&mut Cursor::new(vec![0u8; 3])).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    let (good, wm) = finished_clip();
    let m = read_index(&mut Cursor::new(&good)).unwrap();
    assert_eq!(
        m.video().unwrap().samples.len(),
        wm.video().unwrap().samples.len()
    );
}
