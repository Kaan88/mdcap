//! Test helpers: hand-built codec headers and streams, and a box parser written apart from the
//! crate's own, so the tests do not check the crate against itself.

use crate::fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("mdcap-mux-{}-{id}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create test directory {}: {e}", dir.display()),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ffprobe_test_directory_is_removed_on_drop() {
    let path = {
        let dir = TestDir::new();
        let path = dir.path().join("clip.mp4");
        std::fs::write(&path, b"test output").unwrap();
        assert!(path.is_file());
        dir.path().to_owned()
    };
    assert!(!path.exists());
}

/// Writes bit fields, most significant first, for building codec headers.
#[derive(Default)]
pub struct BitW {
    bytes: Vec<u8>,
    n: usize,
}

impl BitW {
    pub fn bit(&mut self, b: u32) {
        if self.n.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if b != 0 {
            *self.bytes.last_mut().unwrap() |= 0x80 >> (self.n % 8);
        }
        self.n += 1;
    }
    pub fn bits(&mut self, n: u32, v: u64) {
        for i in (0..n).rev() {
            self.bit(((v >> i) & 1) as u32);
        }
    }
    pub fn ue(&mut self, v: u32) {
        let x = v as u64 + 1;
        let len = 64 - x.leading_zeros();
        self.bits(len - 1, 0);
        self.bits(len, x);
    }
    /// Zero bits to the byte boundary, without a stop bit (AV1's `byte_alignment()`).
    pub fn aligned(mut self) -> Vec<u8> {
        while !self.n.is_multiple_of(8) {
            self.bit(0);
        }
        self.bytes
    }
    /// The stop bit and zero bits to the byte boundary.
    pub fn finish(mut self) -> Vec<u8> {
        self.bit(1);
        while !self.n.is_multiple_of(8) {
            self.bit(0);
        }
        self.bytes
    }
}

/// Inserts emulation-prevention bytes.
pub fn escape(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

pub fn annex_b(units: &[&[u8]]) -> Vec<u8> {
    let mut v = Vec::new();
    for u in units {
        v.extend_from_slice(&[0, 0, 0, 1]);
        v.extend_from_slice(u);
    }
    v
}

pub fn h264_sps(w: u32, h: u32, high: bool) -> Vec<u8> {
    h264_sps_with_transfer(w, h, high, None)
}

pub fn h264_sps_with_transfer(w: u32, h: u32, high: bool, transfer: Option<u8>) -> Vec<u8> {
    let mut b = BitW::default();
    b.bits(8, if high { 100 } else { 66 });
    b.bits(8, if high { 0 } else { 0xc0 });
    b.bits(8, 42);
    b.ue(0);
    if high {
        b.ue(1);
        b.ue(0);
        b.ue(0);
        b.bit(0);
        b.bit(0);
    }
    b.ue(0);
    b.ue(2);
    b.ue(1);
    b.bit(0);
    let (wm, hm) = (w.div_ceil(16), h.div_ceil(16));
    b.ue(wm - 1);
    b.ue(hm - 1);
    b.bit(1);
    b.bit(1);
    let (pw, ph) = (wm * 16 - w, hm * 16 - h);
    if pw + ph > 0 {
        b.bit(1);
        b.ue(0);
        b.ue(pw / 2);
        b.ue(0);
        b.ue(ph / 2);
    } else {
        b.bit(0);
    }
    b.bit(u32::from(transfer.is_some()));
    if let Some(transfer) = transfer {
        b.bits(2, 0); // aspect and overscan absent
        b.bit(1); // video signal type present
        b.bits(3, 5);
        b.bit(0); // limited range
        b.bit(1); // colour description present
        b.bits(8, 1);
        b.bits(8, u64::from(transfer));
        b.bits(8, 1);
        b.bits(6, 0); // remaining optional VUI fields
    }
    [vec![0x67], escape(&b.finish())].concat()
}

pub fn headless_avc_units() -> Vec<&'static [u8]> {
    let mut bytes = include_bytes!("../tests/fixtures/nvidia-srgb-review.aunits").as_slice();
    let mut units = Vec::new();
    while !bytes.is_empty() {
        let size = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let (unit, rest) = bytes[4..].split_at(size);
        units.push(unit);
        bytes = rest;
    }
    units
}

pub fn h264_pps() -> Vec<u8> {
    vec![0x68, 0xce, 0x3c, 0x80]
}

pub fn hevc_vps() -> Vec<u8> {
    vec![0x40, 0x01, 0x0c, 0x01, 0xff, 0xff]
}

pub fn hevc_pps() -> Vec<u8> {
    vec![0x44, 0x01, 0xc1, 0x72]
}

pub fn hevc_sps(w: u32, h: u32, depth: u32) -> Vec<u8> {
    let mut b = BitW::default();
    b.bits(4, 0);
    b.bits(3, 0);
    b.bit(1);
    b.bits(8, 2);
    b.bits(32, 0x2000_0000);
    b.bits(48, 0x9000_0000_0000);
    b.bits(8, 153);
    b.ue(0);
    b.ue(1);
    let (pw, ph) = (w.div_ceil(8) * 8, h.div_ceil(8) * 8);
    b.ue(pw);
    b.ue(ph);
    if pw != w || ph != h {
        b.bit(1);
        b.ue(0);
        b.ue((pw - w) / 2);
        b.ue(0);
        b.ue((ph - h) / 2);
    } else {
        b.bit(0);
    }
    b.ue(depth - 8);
    b.ue(depth - 8);
    b.ue(4); // POC bits minus four
    b.bit(0); // ordering info for the top sublayer
    for _ in 0..9 {
        b.ue(0);
    } // ordering info and block sizes
    b.bits(4, 0); // scaling lists, AMP, SAO, PCM
    b.ue(0); // short-term reference sets
    b.bits(4, 0); // long-term refs, temporal MVP, smoothing, VUI
    [vec![0x42, 0x01], escape(&b.finish())].concat()
}

/// An SEI RBSP of the given messages (payload type and payload), ending in its trailing bits.
pub fn sei_rbsp(messages: &[(u32, &[u8])]) -> Vec<u8> {
    let mut rbsp = Vec::new();
    for (kind, payload) in messages {
        for mut number in [*kind, payload.len() as u32] {
            while number >= 255 {
                rbsp.push(0xff);
                number -= 255;
            }
            rbsp.push(number as u8);
        }
        rbsp.extend_from_slice(payload);
    }
    rbsp.push(0x80);
    rbsp
}

pub fn obu(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![(kind << 3) | 2];
    crate::bits::put_leb128(&mut v, payload.len() as u64);
    v.extend_from_slice(payload);
    v
}

pub fn av1_sequence_header_obu(w: u32, h: u32, ten: bool) -> Vec<u8> {
    let mut b = BitW::default();
    b.bits(3, 0);
    b.bit(0);
    b.bit(0);
    b.bit(0);
    b.bit(0);
    b.bits(5, 0);
    b.bits(12, 0);
    b.bits(5, 8);
    b.bit(0);
    b.bits(4, 11);
    b.bits(4, 11);
    b.bits(12, w as u64 - 1);
    b.bits(12, h as u64 - 1);
    b.bit(0); // frame ids
    b.bits(3, 0); // 128x128, filter intra, intra edge
    b.bits(4, 0); // interintra, masked, warped, dual filter
    b.bit(1); // order hint
    b.bits(2, 0);
    b.bit(1); // choose screen content tools
    b.bit(1); // choose integer mv
    b.bits(3, 6);
    b.bits(3, 0b011); // superres, cdef, restoration
    b.bit(ten as u32);
    b.bit(0); // mono
    b.bit(1);
    let (cp, tc, mc) = if ten { (9, 16, 9) } else { (1, 1, 1) };
    b.bits(8, cp);
    b.bits(8, tc);
    b.bits(8, mc);
    b.bit(0);
    b.bits(2, 0);
    b.bit(0);
    b.bit(0);
    obu(1, &b.finish())
}

/// The frame header of a shown key frame for [`av1_sequence_header_obu`] of the same size,
/// with `2^tile_columns_log2` uniform tile columns in one tile row.
pub fn av1_key_frame_header(w: u32, h: u32, tile_columns_log2: u32) -> BitW {
    let superblocks = |pixels: u32| (2 * ((pixels + 7) >> 3) + 15) >> 4;
    let log2 = |count: u32| count.next_power_of_two().trailing_zeros();
    let (max_columns_log2, max_rows_log2) = (log2(superblocks(w)), log2(superblocks(h)));
    assert!(superblocks(w) <= 64 && superblocks(w) * superblocks(h) <= 2304);
    assert!(tile_columns_log2 <= max_columns_log2);
    let mut b = BitW::default();
    b.bit(0); // show_existing_frame
    b.bits(2, 0); // KEY_FRAME
    b.bit(1); // show_frame
    b.bit(0); // disable_cdf_update
    b.bit(0); // allow_screen_content_tools
    b.bit(0); // frame_size_override_flag
    b.bits(7, 0); // order_hint
    b.bit(0); // render_and_frame_size_different
    b.bit(0); // disable_frame_end_update_cdf
    b.bit(1); // uniform_tile_spacing_flag
    for _ in 0..tile_columns_log2 {
        b.bit(1); // increment_tile_cols_log2
    }
    if tile_columns_log2 < max_columns_log2 {
        b.bit(0);
    }
    if max_rows_log2 > 0 {
        b.bit(0); // increment_tile_rows_log2
    }
    if tile_columns_log2 > 0 {
        b.bits(tile_columns_log2, 0); // context_update_tile_id
        b.bits(2, 0); // tile_size_bytes_minus_1
    }
    b.bits(8, 100); // base_q_idx
    b.bits(3, 0); // no delta for the luma DC or the chroma DC and AC
    b.bit(0); // using_qmatrix
    b.bit(0); // segmentation_enabled
    b.bit(0); // delta_q_present
    b.bits(12, 0); // loop filter levels
    b.bits(3, 0); // loop_filter_sharpness
    b.bit(0); // loop_filter_delta_enabled
    b.bits(4, 0); // cdef damping and cdef_bits
    b.bits(12, 0); // one pair of luma and chroma strengths
    b.bits(6, 0); // lr_type of each plane
    b.bit(0); // tx_mode_select
    b.bit(0); // reduced_tx_set
    b
}

/// A whole shown key frame in one OBU, with `tile` as the data of its only tile.
pub fn av1_key_frame(w: u32, h: u32, tile: &[u8]) -> Vec<u8> {
    obu(
        6,
        &[av1_key_frame_header(w, h, 0).aligned(), tile.to_vec()].concat(),
    )
}

/// A byte string of the given length that never holds two zero bytes in a row, different for
/// each `seed`.
pub fn payload(seed: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|k| ((seed * 31 + k * 7) % 250 + 1) as u8)
        .collect()
}

/// One synthetic encoded frame: what the encoder gives, what the sample must hold in the file,
/// its time in 100 ns units and whether it is a key frame.
pub struct Frame {
    pub data: Vec<u8>,
    pub expected: Vec<u8>,
    pub time: i64,
    pub key: bool,
}

/// A stream of `n` frames with a key frame every `gop`, at irregular times near `fps`.
pub fn frames(codec: Codec, n: usize, gop: usize, fps: i64, ten: bool) -> Vec<Frame> {
    let mut out = Vec::new();
    let mut t = 1_234_567i64;
    for i in 0..n {
        let key = i % gop == 0;
        let body = payload(i, 20 + (i * 13) % 60);
        let (data, expected) = match codec {
            Codec::H264 => {
                let slice = [vec![if key { 0x65 } else { 0x41 }], body].concat();
                let mut u: Vec<Vec<u8>> = vec![vec![0x09, 0xf0]];
                if key {
                    u.push(h264_sps(1278, 718, true));
                    u.push(h264_pps());
                }
                u.push(slice.clone());
                let r: Vec<&[u8]> = u.iter().map(|x| &x[..]).collect();
                (annex_b(&r), crate::avc::length_prefixed(&[&slice]))
            }
            Codec::Hevc => {
                let slice = [
                    vec![
                        if key { 0x26 } else { 0x02 },
                        0x01,
                        if key { 0xa0 } else { 0xc0 },
                    ],
                    body,
                ]
                .concat();
                let mut u: Vec<Vec<u8>> = vec![vec![0x46, 0x01, 0x50]];
                if key {
                    u.extend([
                        hevc_vps(),
                        hevc_sps(1278, 718, if ten { 10 } else { 8 }),
                        hevc_pps(),
                    ]);
                }
                u.push(slice.clone());
                let r: Vec<&[u8]> = u.iter().map(|x| &x[..]).collect();
                (annex_b(&r), crate::avc::length_prefixed(&[&slice]))
            }
            Codec::Av1 => {
                let frame = if key {
                    av1_key_frame(1278, 718, &body)
                } else {
                    obu(6, &body)
                };
                let seq = av1_sequence_header_obu(1278, 718, ten);
                let exp = if key {
                    [seq.clone(), frame.clone()].concat()
                } else {
                    frame.clone()
                };
                let data = if key {
                    [obu(2, &[]), seq, frame].concat()
                } else {
                    [obu(2, &[]), frame].concat()
                };
                (data, exp)
            }
        };
        out.push(Frame {
            data,
            expected,
            time: t,
            key,
        });
        // Irregular: every fifth frame waits three frame times (a still screen).
        t += 10_000_000 / fps * if i % 5 == 4 { 3 } else { 1 } + (i as i64 % 3) * 17;
    }
    out
}

/// AAC frames of 1024 samples at 48 kHz from `start` to `end` (100 ns units).
pub fn aac_frames(start: i64, end: i64) -> Vec<(Vec<u8>, i64)> {
    let mut out = Vec::new();
    let mut k = 0i64;
    loop {
        let t = start + k * 1024 * 10_000_000 / 48_000;
        if t >= end {
            return out;
        }
        out.push((payload(10_000 + k as usize, 9 + (k as usize % 5)), t));
        k += 1;
    }
}

pub const ASC: [u8; 2] = [0x11, 0x90];

/// Writes a whole recording and returns the file, the writer, and the audio frames given.
pub type Recorded = (Vec<u8>, FragmentWriter, Vec<(Vec<u8>, i64)>);

pub fn record(codec: Codec, fr: &[Frame], audio: bool, cutting: Cutting) -> Recorded {
    let format = VideoFormat {
        codec,
        colour: Default::default(),
    };
    let mut w = FragmentWriter::new(format, audio.then_some(&ASC[..]), cutting).unwrap();
    let end = fr.last().map_or(0, |f| f.time + 166_666);
    let aud = if audio {
        aac_frames(fr[0].time + 50_000, end)
    } else {
        Vec::new()
    };
    let mut file = Vec::new();
    let mut ai = 0;
    for f in fr {
        while ai < aud.len() && aud[ai].1 <= f.time {
            assert_eq!(
                w.push_audio(&aud[ai].0, aud[ai].1),
                crate::fragment::AudioOutcome::Accepted
            );
            ai += 1;
        }
        let s = VideoSample {
            data: &f.data,
            time: f.time,
            decode_time: None,
            key: f.key,
            cut_here: f.key,
        };
        file.extend(w.push_video(s).unwrap());
    }
    for a in &aud[ai..] {
        assert_eq!(
            w.push_audio(&a.0, a.1),
            crate::fragment::AudioOutcome::Accepted
        );
    }
    file.extend(w.finish(Some(end)));
    (file, w, aud)
}

/// A box found by the test parser: type, start, header length and end, as file offsets.
#[derive(Debug, Clone, Copy)]
pub struct TBox {
    pub kind: [u8; 4],
    pub start: usize,
    pub body: usize,
    pub end: usize,
}

pub fn rd32(d: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

pub fn rd64(d: &[u8], at: usize) -> u64 {
    ((rd32(d, at) as u64) << 32) | rd32(d, at + 4) as u64
}

/// The boxes in `d[from..to]`; panics on a box that does not fit, which is a test failure.
pub fn tboxes(d: &[u8], from: usize, to: usize) -> Vec<TBox> {
    let mut v = Vec::new();
    let mut p = from;
    while p < to {
        let mut size = rd32(d, p) as usize;
        let mut hdr = 8;
        if size == 1 {
            size = rd64(d, p + 8) as usize;
            hdr = 16;
        }
        assert!(size >= hdr && p + size <= to, "box at {p} does not fit");
        v.push(TBox {
            kind: d[p + 4..p + 8].try_into().unwrap(),
            start: p,
            body: p + hdr,
            end: p + size,
        });
        p += size;
    }
    v
}

/// Every box at the end of a path of types from the top of the file, e.g. `["moov", "trak"]`.
pub fn find(d: &[u8], path: &[&str]) -> Vec<TBox> {
    // The top level may end in a media data box whose payload is not there (a header alone).
    let mut level = tboxes_lenient(d, 0, d.len());
    let mut found = Vec::new();
    for (i, name) in path.iter().enumerate() {
        let hits: Vec<TBox> = level
            .into_iter()
            .filter(|b| b.kind == name.as_bytes())
            .collect();
        if i + 1 == path.len() {
            found = hits;
            break;
        }
        level = hits
            .iter()
            .flat_map(|b| {
                // Sample description children start after version, flags and count.
                let skip = if name == &"stsd" { 8 } else { 0 };
                tboxes(d, b.body + skip, b.end)
            })
            .collect();
    }
    found
}

/// The single box at the end of a path, within the box `inside` when given.
pub fn one(d: &[u8], inside: Option<TBox>, path: &[&str]) -> TBox {
    let (from, to) = inside.map_or((0, d.len()), |b| (b.body, b.end));
    let mut cur: Vec<TBox> = tboxes(d, from, to);
    let mut last = None;
    for name in path {
        let b = *cur
            .iter()
            .find(|b| b.kind == name.as_bytes())
            .unwrap_or_else(|| panic!("no {name}"));
        let skip = if name == &"stsd" { 8 } else { 0 };
        cur = if b.end > b.body + skip && name != &"mdat" {
            tboxes_lenient(d, b.body + skip, b.end)
        } else {
            Vec::new()
        };
        last = Some(b);
    }
    last.unwrap()
}

fn tboxes_lenient(d: &[u8], from: usize, to: usize) -> Vec<TBox> {
    let mut v = Vec::new();
    let mut p = from;
    while p + 8 <= to {
        let size = rd32(d, p) as usize;
        if size < 8 || p + size > to {
            break;
        }
        v.push(TBox {
            kind: d[p + 4..p + 8].try_into().unwrap(),
            start: p,
            body: p + 8,
            end: p + size,
        });
        p += size;
    }
    v
}

/// Reads an ordinary MP4's tables for the track at `index` (in `moov` order) and returns each
/// sample's (offset, size, decode time, key) by walking stsz, stsc, stco/co64, stts and stss.
pub fn table_samples(d: &[u8], index: usize) -> Vec<(u64, u32, u64, bool)> {
    let trak = find(d, &["moov", "trak"])[index];
    let stbl = one(d, Some(trak), &["mdia", "minf", "stbl"]);
    let kids = tboxes(d, stbl.body, stbl.end);
    let get = |k: &str| kids.iter().find(|b| b.kind == k.as_bytes()).copied();
    let stsz = get("stsz").unwrap();
    let n = rd32(d, stsz.body + 8) as usize;
    let sizes: Vec<u32> = (0..n).map(|i| rd32(d, stsz.body + 12 + 4 * i)).collect();
    let (chunks, wide) = match get("stco") {
        Some(b) => (b, false),
        None => (get("co64").unwrap(), true),
    };
    let nc = rd32(d, chunks.body + 4) as usize;
    let offs: Vec<u64> = (0..nc)
        .map(|i| {
            if wide {
                rd64(d, chunks.body + 8 + 8 * i)
            } else {
                rd32(d, chunks.body + 8 + 4 * i) as u64
            }
        })
        .collect();
    let stsc = get("stsc").unwrap();
    let ne = rd32(d, stsc.body + 4) as usize;
    let ent: Vec<(u32, u32)> = (0..ne)
        .map(|i| {
            (
                rd32(d, stsc.body + 8 + 12 * i),
                rd32(d, stsc.body + 12 + 12 * i),
            )
        })
        .collect();
    let mut out = Vec::new();
    let mut s = 0;
    for (c, &off) in offs.iter().enumerate() {
        let per = ent.iter().rev().find(|e| e.0 as usize <= c + 1).unwrap().1;
        let mut o = off;
        for _ in 0..per {
            out.push((o, sizes[s], 0, true));
            o += sizes[s] as u64;
            s += 1;
        }
    }
    assert_eq!(s, n, "stsc covers every sample");
    let stts = get("stts").unwrap();
    let mut t = 0u64;
    let mut i = 0;
    for e in 0..rd32(d, stts.body + 4) as usize {
        let (c, dl) = (
            rd32(d, stts.body + 8 + 8 * e),
            rd32(d, stts.body + 12 + 8 * e),
        );
        for _ in 0..c {
            out[i].2 = t;
            t += dl as u64;
            i += 1;
        }
    }
    assert_eq!(i, n, "stts covers every sample");
    if let Some(stss) = get("stss") {
        out.iter_mut().for_each(|x| x.3 = false);
        for e in 0..rd32(d, stss.body + 4) as usize {
            out[rd32(d, stss.body + 8 + 4 * e) as usize - 1].3 = true;
        }
    }
    out
}
