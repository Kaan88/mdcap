//! Independent inspection of the exact box layouts emitted by this writer.
use crate::{
    fail,
    mux_oracle::{require, Expected},
};
use windows::core::Result;
pub struct Atom<'a> {
    pub kind: &'a [u8],
    pub data: &'a [u8],
}
fn u32at(b: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(
        b.get(i..i + 4)
            .ok_or_else(|| fail("short box field"))?
            .try_into()
            .unwrap(),
    ))
}
fn u64at(b: &[u8], i: usize) -> Result<u64> {
    Ok(u64::from_be_bytes(
        b.get(i..i + 8)
            .ok_or_else(|| fail("short wide field"))?
            .try_into()
            .unwrap(),
    ))
}
pub fn boxes(mut bytes: &[u8]) -> Result<Vec<Atom<'_>>> {
    let mut out = vec![];
    while !bytes.is_empty() {
        let n = u32at(bytes, 0)? as usize;
        require(n >= 8 && n <= bytes.len(), "invalid short-run box length")?;
        out.push(Atom {
            kind: &bytes[4..8],
            data: &bytes[8..n],
        });
        bytes = &bytes[n..];
    }
    Ok(out)
}
fn child<'a>(b: &'a [u8], kind: &[u8]) -> Result<&'a [u8]> {
    boxes(b)?
        .into_iter()
        .find(|a| a.kind == kind)
        .map(|a| a.data)
        .ok_or_else(|| fail(&format!("missing {}", String::from_utf8_lossy(kind))))
}
fn path<'a>(mut b: &'a [u8], names: &[&[u8]]) -> Result<&'a [u8]> {
    for n in names {
        b = child(b, n)?;
    }
    Ok(b)
}
fn inspect_traf(traf: &[u8], end: &mut [u64; 2]) -> Result<()> {
    let tfhd = child(traf, b"tfhd")?;
    let id = u32at(tfhd, 4)? as usize;
    require((1..=2).contains(&id), "track id")?;
    let track_end = &mut end[id - 1];
    let tfdt = child(traf, b"tfdt")?;
    require(tfdt.first() == Some(&1), "tfdt version")?;
    let start = u64at(tfdt, 4)?;
    let run = boxes(traf)?.into_iter().find(|b| b.kind == b"trun");
    if u32at(tfhd, 0)? & 0x01_0000 != 0 {
        require(id == 1 && run.is_none(), "invalid empty video boundary")?;
        return require(
            start == *track_end,
            "empty video boundary differs from preceding track end",
        );
    }
    require(start == *track_end, "tfdt discontinuity")?;
    let trun = run.ok_or_else(|| fail("missing trun"))?.data;
    require(
        u32at(trun, 0)? == 0x701,
        "unexpected trun version/flags on low-latency stream",
    )?;
    for i in 0..u32at(trun, 4)? as usize {
        *track_end += u32at(trun, 12 + i * 12)? as u64;
    }
    Ok(())
}

#[test]
fn box_checker_accepts_empty_video_boundary_without_trun() {
    let mut traf = b"\0\0\0\x10tfhd\0\x03\0\0\0\0\0\x01\0\0\0\x14tfdt\x01\0\0\0".to_vec();
    traf.extend_from_slice(&4200_u64.to_be_bytes());
    let mut end = [4200, 1024];
    inspect_traf(&traf, &mut end).unwrap();
    assert_eq!(end, [4200, 1024]);
    let mut missing_patch_end = [4000, 1024];
    let error = inspect_traf(&traf, &mut missing_patch_end).unwrap_err();
    assert!(error
        .message()
        .contains("empty video boundary differs from preceding track end"));
    assert_eq!(missing_patch_end, [4000, 1024]);
    assert!(inspect_traf(&traf, &mut [4201, 1024]).is_err());
    traf[9] = 2;
    assert!(inspect_traf(&traf, &mut end).is_err());
    traf[9] = 3;
    traf.extend_from_slice(b"\0\0\0\x10trun\0\0\0\0\0\0\0\0");
    assert!(inspect_traf(&traf, &mut end).is_err());
}

fn seq_arrays(config: &[u8], seq: &[u8]) -> Result<()> {
    let mut p = 23;
    require(
        config.len() >= 23
            && config[0] == 1
            && config[13] & 0xf0 == 0xf0
            && config[15] & 0xfc == 0xfc
            && config[16] == 0xfd
            && config[17..19] == [0xf8, 0xf8]
            && config[21] & 3 == 3,
        "hvcC reserved fields or 8-bit format",
    )?;
    let mut params = vec![];
    for _ in 0..config[22] {
        require(
            p + 3 <= config.len() && config[p] & 0x80 != 0,
            "hvc1 incomplete parameter array",
        )?;
        let kind = config[p] & 63;
        let count = u16::from_be_bytes([config[p + 1], config[p + 2]]);
        p += 3;
        for _ in 0..count {
            let n = u16::from_be_bytes(
                config
                    .get(p..p + 2)
                    .ok_or_else(|| fail("short NAL length"))?
                    .try_into()
                    .unwrap(),
            ) as usize;
            p += 2;
            let nal = config
                .get(p..p + n)
                .ok_or_else(|| fail("short hvcC array"))?;
            p += n;
            require(
                nal.first().is_some_and(|h| (h >> 1) & 63 == kind),
                "hvcC array type",
            )?;
            params.push(nal);
        }
    }
    require(
        p == config.len() && params == mdcap_mux::avc::nal_units(seq),
        "hvcC differs from original VPS/SPS/PPS",
    )
}
pub fn inspect(
    bytes: &[u8],
    codec: &str,
    fragment: bool,
    seq: &[u8],
    level: u8,
    e: &Expected,
) -> Result<()> {
    let top = boxes(bytes)?;
    let tags: Vec<_> = top.iter().map(|a| a.kind).collect();
    require(
        tags.starts_with(&[b"ftyp", b"moov"]),
        "moov missing from front",
    )?;
    require(
        !tags.iter().any(|&k| k == b"sidx" || k == b"mfra"),
        "unexpected fragment index",
    )?;
    let f = top[0].data;
    let (brands, _) = f
        .get(8..)
        .ok_or_else(|| fail("short ftyp"))?
        .as_chunks::<4>();
    require(
        f.starts_with(b"isom")
            && brands.contains(b"mp41")
            && brands.contains(if fragment { b"iso6" } else { b"iso2" })
            && (codec != "av1" || brands.contains(b"av01")),
        "ftyp brands",
    )?;
    let moov = top[1].data;
    let tracks: Vec<_> = boxes(moov)?
        .into_iter()
        .filter(|b| b.kind == b"trak")
        .collect();
    require(tracks.len() == 2, "expected two tracks")?;
    let ts = |trak: &Atom| {
        path(trak.data, &[b"mdia", b"mdhd"]).and_then(|m| u32at(m, if m[0] == 0 { 12 } else { 20 }))
    };
    require(
        ts(&tracks[0])? == 90000 && ts(&tracks[1])? == 48000,
        "media timescales",
    )?;
    let stsd = path(tracks[0].data, &[b"mdia", b"minf", b"stbl", b"stsd"])?;
    let entry = &boxes(stsd.get(8..).ok_or_else(|| fail("short stsd"))?)?[0];
    let cfg = entry
        .data
        .get(78..)
        .ok_or_else(|| fail("short visual entry"))?;
    let tag = match codec {
        "av1" => b"av01",
        "hevc" => b"hvc1",
        _ => b"avc1",
    };
    require(
        entry.kind == tag && child(cfg, b"colr")? == b"nclx\x00\x01\x00\x01\x00\x01\x00",
        "sample entry or nclx",
    )?;
    match codec {
        "av1" => {
            let c = child(cfg, b"av1C")?;
            require(
                c.len() >= 4 && c[..4] == [0x81, level, 0x0c, 0] && &c[4..] == seq,
                "av1C vs decoded Main/8-bit/4:2:0 and original sequence OBU",
            )?;
        }
        "hevc" => seq_arrays(child(cfg, b"hvcC")?, seq)?,
        _ => {
            let c = child(cfg, b"avcC")?;
            require(
                c.starts_with(&[1, 100, seq[6], level, 255, 225])
                    && c.ends_with(&[253, 248, 248, 0]),
                "High avcC fields",
            )?;
            for n in mdcap_mux::avc::nal_units(seq) {
                require(
                    c.windows(n.len()).any(|v| v == n),
                    "avcC lost parameter set",
                )?;
            }
        }
    }
    let a = path(tracks[1].data, &[b"mdia", b"minf", b"stbl", b"stsd"])?;
    let body = child(&a[8..], b"mp4a")?;
    require(
        u32at(body, 24)? == 48000 << 16 && !child(&body[28..], b"esds")?.is_empty(),
        "mp4a/esds",
    )?;
    if !fragment {
        require(
            tags == [b"ftyp", b"moov", b"mdat"],
            "unexpected ordinary file layout",
        )?;
        let edit = path(tracks[1].data, &[b"edts", b"elst"])?;
        let mvhd = child(moov, b"mvhd")?;
        let clock = u32at(mvhd, if mvhd[0] == 0 { 12 } else { 20 })? as i64;
        require(
            edit[0] == 0
                && u32at(edit, 4)? == 2
                && u32at(edit, 12)? == u32::MAX
                && u32at(edit, 24)? == 0,
            "audio empty edit and media origin",
        )?;
        if e.video[0].dts > 0 {
            let video_edit = path(tracks[0].data, &[b"edts", b"elst"])?;
            require(
                video_edit[0] == 0
                    && u32at(video_edit, 4)? == 2
                    && u32at(video_edit, 12)? == u32::MAX
                    && u32at(video_edit, 24)? == 0
                    && (i64::from(u32at(video_edit, 8)?) * 90_000 - e.video[0].dts * clock).abs()
                        <= clock,
                "video empty edit does not retain the recording clock",
            )?;
        }
        let delay = u32at(edit, 8)? as i64;
        require(
            (delay * 48000 - e.audio[0] * clock).abs() <= clock,
            "elst loses more than one audio tick",
        )?;
        return Ok(());
    }
    require(
        tags.len() > 3 && (tags.len() - 2) % 2 == 0,
        "fragment count",
    )?;
    let mut end = [e.video[0].dts as u64, e.audio[0] as u64];
    let (pairs, _) = top[2..].as_chunks::<2>();
    for (index, pair) in pairs.iter().enumerate() {
        require(
            pair[0].kind == b"moof" && pair[1].kind == b"mdat",
            "fragment pairing",
        )?;
        require(
            u32at(child(pair[0].data, b"mfhd")?, 4)? == index as u32 + 1,
            "fragment sequence",
        )?;
        for traf in boxes(pair[0].data)?
            .into_iter()
            .filter(|b| b.kind == b"traf")
        {
            inspect_traf(traf.data, &mut end)?;
        }
    }
    require(
        end[1] as i64 == e.audio.last().unwrap() + 1024,
        "tfdt/trun AAC end",
    )?;
    require(end[0] as i64 == e.end, "tfdt/trun video end")
}
