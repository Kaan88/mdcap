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

// ---- Hand-built files for the cases the writer never produces ----

fn bx(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    [&((body.len() + 8) as u32).to_be_bytes()[..], kind, &body].concat()
}

fn full(kind: &[u8; 4], v: u8, words: &[u32]) -> Vec<u8> {
    let mut b = vec![v, 0, 0, 0];
    words
        .iter()
        .for_each(|w| b.extend_from_slice(&w.to_be_bytes()));
    bx(kind, &[&b])
}

/// The parts of one hand-built track; each table is a whole box.
struct T {
    id: u32,
    hdlr: [u8; 4],
    timescale: u32,
    edts: Vec<u8>,
    tables: Vec<Vec<u8>>,
}

fn t(tables: Vec<Vec<u8>>) -> T {
    T {
        id: 1,
        hdlr: *b"vide",
        timescale: 90_000,
        edts: Vec::new(),
        tables,
    }
}

/// Three 10-byte video samples in one chunk, 3000 ticks apart, all keys.
fn plain_tables() -> Vec<Vec<u8>> {
    vec![
        full(b"stsz", 0, &[0, 3, 10, 10, 10]),
        full(b"stts", 0, &[1, 3, 3000]),
        full(b"stsc", 0, &[1, 1, 3, 1]),
    ]
}

/// ftyp, moov (with `extra` boxes), then a 100-byte mdat; chunk offsets point at the mdat.
fn file(tracks: &[T], extra: &[u8]) -> Vec<u8> {
    let ftyp = bx(b"ftyp", &[b"isom\0\0\x02\0isom"]);
    let build = |mdat_at: u32| {
        let mut moov = vec![full(b"mvhd", 0, &[0, 0, 10_000_000, 0])];
        for tr in tracks {
            let mut tk = vec![0u8; 4 + 8];
            tk.extend_from_slice(&tr.id.to_be_bytes());
            tk.extend_from_slice(&[0; 60]);
            tk.extend_from_slice(&(64u32 << 16).to_be_bytes());
            tk.extend_from_slice(&(48u32 << 16).to_be_bytes());
            let stsd = bx(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, 1], b"\0\0\0\x08avc1"]);
            let mut tables = tr.tables.clone();
            if !tables
                .iter()
                .any(|b| &b[4..8] == b"stco" || &b[4..8] == b"co64")
            {
                tables.push(full(b"stco", 0, &[1, mdat_at + 8]));
            }
            let stbl = bx(b"stbl", &[&stsd, &tables.concat()]);
            let hdlr = bx(b"hdlr", &[&[0; 8], &tr.hdlr, &[0; 12]]);
            let mdhd = full(b"mdhd", 0, &[0, 0, tr.timescale, 0, 0]);
            let mdia = bx(b"mdia", &[&mdhd, &hdlr, &bx(b"minf", &[&stbl])]);
            moov.push(bx(b"trak", &[&bx(b"tkhd", &[&tk]), &tr.edts, &mdia]));
        }
        moov.push(extra.to_vec());
        bx(b"moov", &[&moov.concat()])
    };
    let len = ftyp.len() + build(0).len();
    let moov = build(len as u32);
    [ftyp, moov, bx(b"mdat", &[&[7u8; 100]])].concat()
}

fn ok(tracks: &[T]) -> Movie {
    read_bytes(&file(tracks, &[])).unwrap()
}

fn refused(tracks: &[T]) -> Error {
    read_bytes(&file(tracks, &[])).unwrap_err()
}

#[test]
fn the_hand_built_baseline_reads() {
    let m = ok(&[t(plain_tables())]);
    let s = &m.tracks[0].samples;
    assert_eq!(
        s.iter().map(|s| s.time).collect::<Vec<_>>(),
        [0, 3000, 6000]
    );
    assert_eq!(s[1].offset, s[0].offset + 10);
}

#[test]
fn a_fixed_size_stsz_gives_every_sample_that_size() {
    let mut tb = plain_tables();
    tb[0] = full(b"stsz", 0, &[20, 3]);
    let m = ok(&[t(tb)]);
    assert!(m.tracks[0].samples.iter().all(|s| s.size == 20));
    // More fixed-size samples than the media data holds, or than the cap, are refused.
    let mut tb = plain_tables();
    tb[0] = full(b"stsz", 0, &[60, 3]);
    assert!(read_bytes(&file(&[t(tb)], &[])).is_err());
    let mut tb = plain_tables();
    tb[0] = full(b"stsz", 0, &[1, u32::MAX]);
    assert_eq!(
        refused(&[t(tb)]),
        Error::Malformed("a track has too many samples")
    );
}

#[test]
fn ctts_version_0_reads_offsets_as_signed() {
    let mut tb = plain_tables();
    tb.push(full(b"ctts", 0, &[2, 2, 3000, 1, (-3000i32) as u32]));
    let m = ok(&[t(tb)]);
    let c: Vec<i32> = m.tracks[0].samples.iter().map(|s| s.cto).collect();
    assert_eq!(c, [3000, 3000, -3000]);
}

#[test]
fn several_empty_edits_in_a_version_1_list_add_up() {
    let mut tr = t(plain_tables());
    let mut e = vec![1u8, 0, 0, 0, 0, 0, 0, 3];
    for (d, mt) in [
        (1_000_000u64, u64::MAX),
        (500_000, u64::MAX),
        (3_333_333, 0),
    ] {
        e.extend_from_slice(&d.to_be_bytes());
        e.extend_from_slice(&mt.to_be_bytes());
        e.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    }
    tr.edts = bx(b"edts", &[&bx(b"elst", &[&e])]);
    let m = ok(&[tr]);
    assert_eq!(m.tracks[0].samples[0].time, 13_500); // 150 ms at 90 kHz
    // An empty edit after the media edit is not a start delay.
    let mut tr = t(plain_tables());
    let words = [2, 1000, 0, 0x0001_0000, 1000, u32::MAX, 0x0001_0000];
    tr.edts = bx(b"edts", &[&full(b"elst", 0, &words)]);
    assert_eq!(
        refused(&[tr]),
        Error::Malformed("an edit list other than a start delay")
    );
}

#[test]
fn table_inconsistencies_are_refused() {
    // (index to replace, or 9 to add; the table)
    let cases: Vec<(usize, Vec<u8>)> = vec![
        (9, full(b"stss", 0, &[2, 3, 1])),    // out of order
        (9, full(b"stss", 0, &[1, 4])),       // out of range
        (1, full(b"stts", 0, &[1, 2, 3000])), // fewer than stsz
        (1, full(b"stts", 0, &[1, 4, 3000])), // more than stsz
        (9, full(b"ctts", 0, &[1, 2, 0])),    // fewer than stsz
        (9, full(b"ctts", 0, &[1, 4, 0])),    // more than stsz
        (2, full(b"stsc", 0, &[1, 2, 2, 1])), // two chunks, one offset
        (2, full(b"stsc", 0, &[1, 0, 3, 1])), // empty chunk
        (2, full(b"stsc", 0, &[1, 1, 3, 2])), // second description
    ];
    for (i, (at, b)) in cases.into_iter().enumerate() {
        let mut tb = plain_tables();
        if at == 9 {
            tb.push(b)
        } else {
            tb[at] = b
        }
        assert!(read_bytes(&file(&[t(tb)], &[])).is_err(), "case {i}");
    }
}

#[test]
fn bad_track_headers_are_refused_and_foreign_tracks_skipped() {
    let mut tr = t(plain_tables());
    tr.timescale = 0;
    assert_eq!(
        refused(&[tr]),
        Error::Malformed("a track's timescale is zero")
    );
    for id in [0, u32::MAX] {
        let mut tr = t(plain_tables());
        tr.id = id;
        assert!(read_bytes(&file(&[tr], &[])).is_err(), "id {id}");
    }
    // A broken subtitle track (no tables at all, zero timescale) is skipped.
    let mut text = t(Vec::new());
    text.hdlr = *b"text";
    text.timescale = 0;
    text.id = 2;
    let m = ok(&[t(plain_tables()), text]);
    assert_eq!(m.tracks.len(), 1);
    // Only sound: no video.
    let mut snd = t(plain_tables());
    snd.hdlr = *b"soun";
    assert_eq!(refused(&[snd]), Error::NoVideo);
}

#[test]
fn an_mvex_marks_a_fragmented_file_even_without_fragments() {
    let mvex = bx(b"mvex", &[&full(b"trex", 0, &[1, 1, 0, 0, 0])]);
    assert!(read_bytes(&file(&[t(plain_tables())], &mvex)).is_err());
}

/// Every 4-byte window of the moov set to boundary values, and every bit flipped, over two
/// fixtures: the reader must refuse or read, never panic.
#[test]
fn moov_mutations_never_panic() {
    let synth = {
        let old: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let s = |offset, size, time, cto, key| Sample {
            offset,
            size,
            time,
            duration: 3000,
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
                        s(10, 100, 3000, 3000, true),
                        s(110, 50, 6000, -3000, false),
                        s(400, 70, 9000, 0, true),
                    ],
                },
                Track {
                    id: 2,
                    kind: Kind::Audio,
                    timescale: 48_000,
                    width: 0,
                    height: 0,
                    entry: entry(b"mp4a"),
                    samples: vec![s(160, 200, 1919, 0, true)],
                },
            ],
        };
        progressive(&movie).unwrap().assemble(&old).unwrap()
    };
    let small = {
        let fr = frames(Codec::H264, 6, 3, 60, false);
        let (file, w, _) = record(Codec::H264, &fr, true, Cutting::After(10_000_000));
        progressive(w.movie()).unwrap().assemble(&file).unwrap()
    };
    let vals = [
        0u32,
        1,
        2,
        3,
        8,
        16,
        255,
        0x0001_0000,
        0x0100_0000,
        0x7FFF_FFFF,
        0x8000_0000,
        0xFFFF_FFFE,
        0xFFFF_FFFF,
    ];
    for good in [synth, small] {
        let moov = find(&good, &["moov"])[0];
        let mut b = good.clone();
        for at in moov.start..moov.end {
            if at + 4 <= moov.end {
                for v in vals {
                    b[at..at + 4].copy_from_slice(&v.to_be_bytes());
                    let _ = read_bytes(&b);
                }
                b[at..at + 4].copy_from_slice(&good[at..at + 4]);
            }
            for bit in 0..8 {
                b[at] ^= 1 << bit;
                let _ = read_bytes(&b);
                b[at] ^= 1 << bit;
            }
        }
    }
}
