use super::*;
use crate::cut::{Snap, cut, groups};
use crate::fragment::{Codec, Cutting};
use crate::movie::{Rewrite, progressive};
use crate::reader::{read_index, read_sample};
use crate::scan::scan;
use crate::test_support::*;
use std::fs::File;
use std::io::{Cursor, Write};
use std::path::Path;

fn stream(r: &Rewrite, old: &Path, new: &Path) {
    let mut src = File::open(old).unwrap();
    let mut dst = File::create(new).unwrap();
    dst.write_all(&r.header).unwrap();
    for c in &r.copies {
        src.seek(SeekFrom::Start(c.offset)).unwrap();
        let n = io::copy(&mut Read::by_ref(&mut src).take(c.len), &mut dst).unwrap();
        assert_eq!(n, c.len);
    }
}

fn same_index(a: &Movie, b: &Movie) {
    assert_eq!(a.tracks.len(), b.tracks.len());
    for (t, u) in a.tracks.iter().zip(&b.tracks) {
        assert_eq!(
            (t.id, t.kind, t.timescale, t.width, t.height, &t.entry),
            (u.id, u.kind, u.timescale, u.width, u.height, &u.entry)
        );
        let key = |m: &Track| -> Vec<_> {
            m.samples
                .iter()
                .map(|s| (s.size, s.time, s.duration, s.cto, s.key))
                .collect()
        };
        assert_eq!(key(t), key(u));
    }
}

use crate::movie::Track;

#[test]
fn init_only_rejects_media_before_the_header() {
    let fr = frames(Codec::H264, 4, 30, 30, false);
    let (file, _, _) = record(Codec::H264, &fr, false, Cutting::Caller);
    let moof = file.windows(4).position(|word| word == b"moof").unwrap() - 4;
    let init = &file[..moof];
    assert!(is_init_only(&mut Cursor::new(init)).unwrap());
    let mut with_media = b"\0\0\0\x09mdatX".to_vec();
    with_media.extend_from_slice(init);
    assert!(!is_init_only(&mut Cursor::new(with_media)).unwrap());
}

#[test]
fn a_fragmented_clip_reads_like_its_finished_version() {
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        let dir = TestDir::new();
        let fr = frames(codec, 150, 30, 60, false);
        let (file, w, _) = record(codec, &fr, true, Cutting::After(10_000_000));
        let part = dir.path().join("clip.mp4");
        std::fs::write(&part, &file).unwrap();
        let mut pf = File::open(&part).unwrap();
        let frag = read_fragmented_index(&mut pf).unwrap().movie;

        let r = progressive(w.movie()).unwrap();
        let done = dir.path().join("done.mp4");
        stream(&r, &part, &done);
        let mut df = File::open(&done).unwrap();
        let prog = read_index(&mut df).unwrap();

        same_index(&frag, &prog);
        for (t, u) in frag.tracks.iter().zip(&prog.tracks) {
            for (i, (s, ps)) in t.samples.iter().zip(&u.samples).enumerate() {
                assert_eq!(
                    read_sample(&mut pf, s).unwrap(),
                    read_sample(&mut df, ps).unwrap(),
                    "payload of sample {i}"
                );
            }
        }
        // Trim and export see the same thing.
        assert_eq!(groups(frag.video().unwrap()), groups(prog.video().unwrap()));
        assert_eq!(progressive(&frag).unwrap().header, r.header);
        let keep = [(2_000_000, 15_000_000)];
        let a = cut(&frag, &keep, Snap::Outward).unwrap();
        let b = cut(&prog, &keep, Snap::Outward).unwrap();
        assert_eq!(a.rewrite.header, b.rewrite.header);
        let total = |r: &Rewrite| r.copies.iter().map(|c| c.len).sum::<u64>();
        assert_eq!(total(&a.rewrite), total(&b.rewrite));
    }
}

#[test]
fn a_torn_tail_is_ignored() {
    let fr = frames(Codec::H264, 150, 30, 60, false);
    let (file, _, _) = record(Codec::H264, &fr, true, Cutting::After(10_000_000));
    let whole = read_fragmented_index(&mut Cursor::new(&file)).unwrap();
    assert_eq!((whole.problem, whole.lost_bytes()), (None, 0));
    assert!(!whole.truncated_at_eof);
    let whole = whole.movie;
    for cut_at in [file.len() - 1, file.len() - 500, file.len() * 2 / 3] {
        let torn = &file[..cut_at];
        let f = read_fragmented_index(&mut Cursor::new(torn)).unwrap();
        let sc = scan(torn);
        assert_eq!(
            (f.whole_end, f.fragments, f.problem, f.file_len),
            (sc.whole_end, sc.fragments, sc.problem, cut_at as u64)
        );
        assert!(f.problem.is_some() && f.lost_bytes() > 0);
        if cut_at == file.len() - 1 {
            assert!(f.truncated_at_eof);
        }
        let m = f.movie;
        // Exactly what the in-memory scan keeps (small fixture), and a prefix of the whole.
        assert_eq!(Some(&m), scan(torn).movie.as_ref());
        let v = m.video().unwrap();
        assert!(v.samples.len() < whole.video().unwrap().samples.len());
        assert!(!v.samples.is_empty());
    }
}

#[test]
fn a_torn_fragment_separated_from_the_prefix_is_not_a_discardable_tail() {
    let fr = frames(Codec::H264, 150, 30, 60, false);
    let (file, _, _) = record(Codec::H264, &fr, true, Cutting::After(10_000_000));
    let last = find(&file, &["moof"]).last().unwrap().start;
    let mut gap = file[..last].to_vec();
    gap.extend(b"\0\0\0\x08free");
    gap.extend_from_slice(&file[last..file.len() - 1]);

    let index = read_fragmented_index(&mut Cursor::new(gap)).unwrap();
    assert_eq!(index.whole_end, last as u64);
    assert!(index.problem.is_some());
    assert!(!index.truncated_at_eof);
}

#[test]
fn a_header_alone_or_a_finished_file_has_no_fragments_to_read() {
    let fr = frames(Codec::H264, 40, 10, 60, false);
    let (file, w, _) = record(Codec::H264, &fr, false, Cutting::After(10_000_000));
    let moov = find(&file, &["moov"])[0];
    let header_only = &file[..moov.end];
    let e = read_fragmented_index(&mut Cursor::new(header_only)).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    let done = progressive(w.movie()).unwrap().assemble(&file).unwrap();
    assert!(read_fragmented_index(&mut Cursor::new(&done)).is_err());
    assert!(read_fragmented_index(&mut Cursor::new(&file[..10])).is_err());
}

/// A file of `head`, then a 64-bit-sized `free` box whose body is `gap` bytes that must never
/// be read, then `tail`.
struct Sparse {
    head: Vec<u8>,
    gap: u64,
    tail: Vec<u8>,
    pos: u64,
}

impl Sparse {
    fn len(&self) -> u64 {
        self.head.len() as u64 + self.gap + self.tail.len() as u64
    }
}

impl Read for Sparse {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let h = self.head.len() as u64;
        let (src, at) = if self.pos < h {
            (&self.head, self.pos)
        } else if self.pos < h + self.gap {
            panic!("read inside the skipped media at {}", self.pos);
        } else if self.pos < self.len() {
            (&self.tail, self.pos - h - self.gap)
        } else {
            return Ok(0);
        };
        let rest = &src[at as usize..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Sparse {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        self.pos = match p {
            SeekFrom::Start(o) => o,
            SeekFrom::End(d) => self.len().checked_add_signed(d).unwrap(),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d).unwrap(),
        };
        Ok(self.pos)
    }
}

#[test]
fn fragments_past_4_gib_keep_64_bit_offsets_and_the_media_is_never_read() {
    let fr = frames(Codec::H264, 60, 30, 60, false);
    let (file, _, _) = record(Codec::H264, &fr, true, Cutting::After(10_000_000));
    let moov = find(&file, &["moov"])[0];
    let gap = 5u64 << 30;
    let mut head = file[..moov.end].to_vec();
    head.extend(1u32.to_be_bytes());
    head.extend(b"free");
    head.extend((gap + 16).to_be_bytes());
    let shift = gap + 16;
    let mut f = Sparse {
        head,
        gap,
        tail: file[moov.end..].to_vec(),
        pos: 0,
    };
    let m = read_fragmented_index(&mut f).unwrap().movie;
    let small = read_fragmented_index(&mut Cursor::new(&file))
        .unwrap()
        .movie;
    same_index(&m, &small);
    for (t, u) in m.tracks.iter().zip(&small.tracks) {
        for (s, us) in t.samples.iter().zip(&u.samples) {
            assert_eq!(s.offset, us.offset + shift);
            assert!(s.offset > u32::MAX as u64);
            assert_eq!(
                read_sample(&mut f, s).unwrap(),
                read_sample(&mut Cursor::new(&file), us).unwrap()
            );
        }
    }
    // Export copies from past 4 GiB and writes the same compact file as from the small one.
    let (r, rs) = (progressive(&m).unwrap(), progressive(&small).unwrap());
    assert_eq!(r.header, rs.header);
    assert!(r.copies.iter().all(|c| c.offset > u32::MAX as u64));
}

/// Sets every track ID 2 in the file's tkhd, trex and tfhd boxes to `to`.
fn renumber(file: &mut [u8], to: u32) {
    let mut at = Vec::new();
    for t in find(file, &["moov", "trak", "tkhd"]) {
        at.push(t.body + 12);
    }
    for t in find(file, &["moov", "mvex", "trex"]) {
        at.push(t.body + 4);
    }
    for t in find(file, &["moof", "traf", "tfhd"]) {
        at.push(t.body + 4);
    }
    for a in at {
        if rd32(file, a) == 2 {
            file[a..a + 4].copy_from_slice(&to.to_be_bytes());
        }
    }
}

#[test]
fn duplicate_track_ids_in_a_file_are_refused() {
    let fr = frames(Codec::H264, 20, 10, 60, false);
    let (good, _, _) = record(Codec::H264, &fr, true, Cutting::After(10_000_000));
    let mut moved = good.clone();
    renumber(&mut moved, 3);
    let ok = read_fragmented_index(&mut Cursor::new(&moved)).unwrap();
    assert_eq!(ok.movie.tracks[1].id, 3);
    let mut dup = good.clone();
    renumber(&mut dup, 1);
    let e = read_fragmented_index(&mut Cursor::new(&dup)).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    assert!(e.to_string().contains("share an ID"), "{e}");
}

#[test]
fn damage_mid_file_is_reported_apart_from_a_torn_tail() {
    let fr = frames(Codec::H264, 150, 30, 60, false);
    let (mut file, _, _) = record(Codec::H264, &fr, true, Cutting::After(10_000_000));
    let tfhd = find(&file, &["moof", "traf", "tfhd"])[2];
    file[tfhd.body + 4..tfhd.body + 8].copy_from_slice(&99u32.to_be_bytes());
    let f = read_fragmented_index(&mut Cursor::new(&file)).unwrap();
    assert_eq!(f.problem, Some("a fragment header is damaged"));
    assert!(!f.truncated_at_eof);
    assert!(f.fragments >= 1);
    // Most of the file is lost, unlike a torn last box.
    assert!(f.lost_bytes() > file.len() as u64 / 3, "{}", f.lost_bytes());
    assert_eq!(f.whole_end + f.lost_bytes(), file.len() as u64);
}

#[test]
fn duplicate_track_ids_are_refused() {
    let fr = frames(Codec::H264, 20, 10, 60, false);
    let (file, w, _) = record(Codec::H264, &fr, true, Cutting::After(10_000_000));
    let mut m = read_fragmented_index(&mut Cursor::new(&file))
        .unwrap()
        .movie;
    assert_eq!(&m, w.movie());
    m.tracks[1].id = m.tracks[0].id;
    assert!(crate::reader::validate(&m).is_err());
    m.tracks[1].id = 0;
    assert!(crate::reader::validate(&m).is_err());
}

/// Every 4-byte window of the moov and first moof set to boundary values, and every bit
/// flipped: the reader must refuse or read, never panic.
#[test]
fn header_and_fragment_mutations_never_panic() {
    let fr = frames(Codec::H264, 6, 3, 60, false);
    let (good, _, _) = record(Codec::H264, &fr, true, Cutting::After(10_000_000));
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
    let read = |b: &[u8]| {
        let _ = read_fragmented_index(&mut Cursor::new(b));
    };
    let mut b = good.clone();
    for region in [find(&good, &["moov"])[0], find(&good, &["moof"])[0]] {
        for at in region.start..region.end {
            if at + 4 <= region.end {
                for v in vals {
                    b[at..at + 4].copy_from_slice(&v.to_be_bytes());
                    read(&b);
                }
                b[at..at + 4].copy_from_slice(&good[at..at + 4]);
            }
            for bit in 0..8 {
                b[at] ^= 1 << bit;
                read(&b);
                b[at] ^= 1 << bit;
            }
        }
    }
}
