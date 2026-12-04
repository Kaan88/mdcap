//! Video-only fragmented ISO BMFF for the NVIDIA Main-8 Annex B output.
//! Only compressed bytes cross the MF buffer lock. Each fragment starts at an IRAP.
use crate::fail;
use std::{fs::File, io::Write, path::Path};
use windows::{core::*, Win32::Media::MediaFoundation::*};

fn atom(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = ((data.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend(name);
    out.extend(data);
    out
}
fn full(name: &[u8; 4], flags: u32, data: &[u8]) -> Vec<u8> {
    atom(name, &[flags.to_be_bytes().as_slice(), data].concat())
}
fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}
fn container(name: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
    atom(name, &children.concat())
}
fn units(buf: &[u8]) -> Vec<&[u8]> {
    let mut result = Vec::new();
    let mut start = None;
    let mut zeros = 0;
    for (i, &byte) in buf.iter().enumerate() {
        if byte == 0 {
            zeros += 1;
            continue;
        }
        if byte == 1 && zeros >= 2 {
            if let Some(n) = start {
                result.push(&buf[n..i - zeros]);
            }
            start = Some(i + 1);
        }
        zeros = 0;
    }
    if let Some(n) = start {
        result.push(&buf[n..]);
    }
    result
}
fn kind(n: &[u8]) -> u8 {
    (n[0] >> 1) & 63
}
fn hvcc(header: &[u8]) -> Result<Vec<u8>> {
    let nals = units(header);
    if nals.iter().any(|n| n.len() < 3) {
        return Err(fail("short HEVC header NAL"));
    }
    let sps = nals
        .iter()
        .find(|n| kind(n) == 33)
        .ok_or_else(|| fail("missing SPS"))?;
    let mut rbsp = Vec::new();
    let mut zeros = 0;
    for &b in &sps[2..] {
        if zeros == 2 && b == 3 {
            zeros = 0;
            continue;
        }
        rbsp.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    if rbsp.len() < 13 {
        return Err(fail("short profile_tier_level"));
    }
    let mut conf = vec![1];
    conf.extend(&rbsp[1..13]); // profile space/tier/idc, compatibility, constraints, level
    let layers = 1 + ((rbsp[0] >> 1) & 7);
    conf.extend([
        0xf0,
        0,
        0xfc,
        0xfd,
        0xf8,
        0xf8,
        0,
        0,
        (layers << 3) | ((rbsp[0] & 1) << 2) | 3,
        3,
    ]);
    for k in [32, 33, 34] {
        let n = nals
            .iter()
            .find(|n| kind(n) == k)
            .ok_or_else(|| fail("missing parameter set"))?;
        let len = u16::try_from(n.len()).map_err(|_| fail("oversize parameter set"))?;
        conf.extend([0x80 | k, 0, 1]);
        conf.extend(len.to_be_bytes());
        conf.extend_from_slice(n);
    }
    Ok(atom(b"hvcC", &conf))
}
fn init(w: u32, h: u32, config: Vec<u8>) -> Vec<u8> {
    let matrix = words(&[65536, 0, 0, 0, 65536, 0, 0, 0, 1 << 30]);
    let mvhd = full(
        b"mvhd",
        0,
        &[
            words(&[0, 0, 10_000_000, 0, 65536, 1 << 24, 0, 0]),
            matrix.clone(),
            vec![0; 24],
            words(&[2]),
        ]
        .concat(),
    );
    let tkhd = full(
        b"tkhd",
        7,
        &[
            words(&[0, 0, 1, 0, 0, 0, 0, 0, 0]),
            matrix,
            words(&[w << 16, h << 16]),
        ]
        .concat(),
    );
    let mdhd = full(b"mdhd", 0, &words(&[0, 0, 10_000_000, 0, 0x55c40000]));
    let hdlr = full(
        b"hdlr",
        0,
        &[&[0u8; 4][..], b"vide", &[0; 12], b"Video\0"].concat(),
    );
    let mut entry = vec![0; 78];
    entry[7] = 1;
    entry[24..26].copy_from_slice(&(w as u16).to_be_bytes());
    entry[26..28].copy_from_slice(&(h as u16).to_be_bytes());
    entry[28..36].copy_from_slice(&words(&[72 << 16, 72 << 16]));
    entry[41] = 1;
    entry[75] = 24;
    entry[76..78].fill(255);
    entry.extend(config);
    let stsd = full(b"stsd", 0, &[words(&[1]), atom(b"hvc1", &entry)].concat());
    let stbl = container(
        b"stbl",
        &[
            stsd,
            full(b"stts", 0, &words(&[0])),
            full(b"stsc", 0, &words(&[0])),
            full(b"stsz", 0, &words(&[0, 0])),
            full(b"stco", 0, &words(&[0])),
        ],
    );
    let dref = full(b"dref", 0, &[words(&[1]), full(b"url ", 1, &[])].concat());
    let minf = container(
        b"minf",
        &[full(b"vmhd", 1, &[0; 8]), atom(b"dinf", &dref), stbl],
    );
    let trak = container(b"trak", &[tkhd, container(b"mdia", &[mdhd, hdlr, minf])]);
    let moov = container(
        b"moov",
        &[
            mvhd,
            trak,
            atom(b"mvex", &full(b"trex", 0, &words(&[1, 1, 0, 0, 0]))),
        ],
    );
    [atom(b"ftyp", b"iso6\0\0\0\x01iso6mp41hvc1"), moov].concat()
}
struct Unit {
    pts: i64,
    duration: u32,
    size: u32,
    key: bool,
}
pub struct Hevc {
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
    disk: std::thread::JoinHandle<std::io::Result<()>>,
    sequence: u32,
    samples: Vec<Unit>,
    data: Vec<u8>,
}
impl Hevc {
    pub unsafe fn new(path: &Path, ty: &IMFMediaType) -> Result<Self> {
        let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let mut header = vec![0; ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)? as usize];
        ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None)?;
        let init = init((size >> 32) as u32, size as u32, hvcc(&header)?);
        let mut file = File::create_new(path)?;
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
        let disk = std::thread::Builder::new()
            .name("HEVC fragments".into())
            .spawn(move || {
                file.write_all(&init)?;
                file.sync_data()?;
                for fragment in rx {
                    file.write_all(&fragment)?;
                    file.sync_data()?;
                }
                Ok(())
            })?;
        Ok(Self {
            tx,
            disk,
            sequence: 1,
            samples: Vec::new(),
            data: Vec::new(),
        })
    }
    pub unsafe fn push(&mut self, s: &IMFSample) -> Result<()> {
        let pts = s.GetSampleTime()?;
        let dts = s
            .GetUINT64(&MFSampleExtension_DecodeTimestamp)
            .unwrap_or(pts as u64);
        if dts != pts as u64 {
            return Err(fail("HEVC mux requires zero reordering"));
        }
        let buf = s.ConvertToContiguousBuffer()?;
        let mut ptr = std::ptr::null_mut();
        let mut len = 0;
        buf.Lock(&mut ptr, None, Some(&mut len))?;
        let r = self.append(
            pts,
            s.GetSampleDuration().unwrap_or(1) as u32,
            std::slice::from_raw_parts(ptr, len as usize),
        );
        buf.Unlock()?;
        r
    }
    fn append(&mut self, pts: i64, duration: u32, bytes: &[u8]) -> Result<()> {
        let nals = units(bytes);
        if nals.is_empty() || nals.iter().any(|n| n.len() < 2) {
            return Err(fail("expected complete Annex B access unit"));
        }
        let key = nals.iter().any(|n| (16..=23).contains(&kind(n)));
        if let Some(last) = self.samples.last_mut() {
            last.duration = u32::try_from(pts - last.pts).map_err(|_| fail("invalid DTS delta"))?;
        }
        if key {
            self.flush()?;
        }
        if self.samples.is_empty() && !key {
            return Err(fail("fragment must start at IRAP"));
        }
        let before = self.data.len();
        for n in nals {
            if (32..=34).contains(&kind(n)) {
                continue;
            } // parameter sets live in hvcC
            self.data.extend((n.len() as u32).to_be_bytes());
            self.data.extend(n);
        }
        self.samples.push(Unit {
            pts,
            duration,
            size: (self.data.len() - before) as u32,
            key,
        });
        Ok(())
    }
    pub fn finish(mut self) -> Result<()> {
        let flushed = self.flush();
        drop(self.tx);
        self.disk
            .join()
            .map_err(|_| fail("fragment writer panicked"))??;
        flushed
    }
    fn flush(&mut self) -> Result<()> {
        let Some(first) = self.samples.first() else {
            return Ok(());
        };
        let mfhd = full(b"mfhd", 0, &words(&[self.sequence]));
        let tfhd = full(b"tfhd", 0x020000, &words(&[1]));
        let tfdt = full(b"tfdt", 1 << 24, &(first.pts as u64).to_be_bytes());
        let mut trun = words(&[self.samples.len() as u32, 0]);
        for s in &self.samples {
            trun.extend(words(&[
                s.duration,
                s.size,
                if s.key { 0x02000000 } else { 0x01010000 },
            ]));
        }
        let moof_size = 8 + mfhd.len() + 8 + tfhd.len() + tfdt.len() + 12 + trun.len();
        trun[4..8].copy_from_slice(&((moof_size + 8) as u32).to_be_bytes());
        let moof = container(
            b"moof",
            &[
                mfhd,
                container(b"traf", &[tfhd, tfdt, full(b"trun", 0x701, &trun)]),
            ],
        );
        let mut fragment = moof;
        fragment.extend(((self.data.len() + 8) as u32).to_be_bytes());
        fragment.extend(b"mdat");
        fragment.extend(&self.data);
        self.tx
            .try_send(fragment)
            .map_err(|e| fail(&format!("fragment writer unavailable: {e}")))?;
        self.samples.clear();
        self.data.clear();
        self.sequence += 1;
        Ok(())
    }
}
