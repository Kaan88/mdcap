//! The matrix retains raw MFT traces alongside each input so failed checks are reproducible.
use crate::{fail, out, survival};
use std::{
    fs,
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use windows::core::*;
const CASES: [(&str, u32, u32, u32, bool); 9] = [
    ("av1", 3440, 1440, 143, false),
    ("hevc", 3440, 1440, 143, false),
    ("h264", 3440, 1440, 143, false),
    ("av1", 1280, 720, 60, false),
    ("hevc", 1280, 720, 60, false),
    ("h264", 1280, 720, 60, false),
    ("av1", 1280, 720, 60, true),
    ("hevc", 1280, 720, 60, true),
    ("h264", 1280, 720, 60, true),
];
unsafe fn capture(dir: &Path, codec: &str, w: u32, h: u32, fps: u32, variable: bool) -> Result<()> {
    fs::create_dir(dir)?;
    for (name, kill) in [("source", None), ("killed", Some(4.65))] {
        let mut args = vec![
            "--mux".into(),
            "mdcap".into(),
            "--synthetic".into(),
            "--tone".into(),
            "--codec".into(),
            codec.into(),
            "--region".into(),
            format!("{w}x{h}"),
            "--fps".into(),
            fps.to_string(),
            "--seconds".into(),
            "10".into(),
        ];
        if variable {
            args.extend(["--variable".into(), "--offset-ms".into(), "137".into()]);
        }
        let (file, wall) = survival::child_record(&args, kill, true)?;
        for ext in ["mp4", "trace", "header"] {
            fs::rename(file.with_extension(ext), dir.join(name).with_extension(ext))?;
        }
        if kill.is_none() {
            fs::rename(
                file.with_extension("plain.mp4"),
                dir.join("writer-plain.mp4"),
            )?;
        }
        fs::write(dir.join(name).with_extension("wall"), wall.to_string())?;
    }
    Ok(())
}
pub unsafe fn run(args: &[String]) -> Result<()> {
    let (reused, selected) = match args {
        [] => (false, None),
        [option, _] if option == "--check" => (true, None),
        [option, case] if option == "--case" => {
            if !CASES.iter().any(|&(codec, width, _, _, variable)| {
                let timing = if variable { "VFR" } else { "CFR" };
                *case == format!("{codec}-{width}-{timing}")
            }) {
                return Err(fail("unknown matrix case"));
            }
            (false, Some(case.as_str()))
        }
        _ => {
            return Err(fail(
                "mux-test [--check RUN | --case CODEC-WIDTH-CFR_or_VFR]",
            ))
        }
    };
    let dir = if reused {
        let name = args
            .get(1)
            .ok_or_else(|| fail("--check requires a mux run directory name"))?;
        if !name.starts_with("mux-") || Path::new(name).components().count() != 1 {
            return Err(fail("invalid run directory"));
        }
        out().join(name)
    } else {
        let name = format!(
            "mux-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis()
        );
        let d = out().join(name);
        fs::create_dir(&d)?;
        d
    };
    println!("MATRIX {}", dir.display());
    let mut rows = Vec::new();
    for (codec, w, h, fps, variable) in CASES {
        let timing = if variable { "VFR" } else { "CFR" };
        let name = format!("{codec}-{w}-{timing}");
        if selected.is_some_and(|selected| selected != name) {
            continue;
        }
        let case = dir.join(name);
        let result = (|| -> Result<()> {
            if crate::disk_bytes(&out())? > 2_800_000_000 {
                return Err(fail("insufficient space in 3 GB spike budget"));
            }
            if !reused {
                capture(&case, codec, w, h, fps, variable)?;
            }
            checks(&case, codec, w, h, variable)?;
            Ok(())
        })();
        rows.push((codec, w, h, timing, result));
    }
    let mut f = fs::File::create(dir.join("summary.txt"))?;
    let mut failed = false;
    for (codec, w, h, timing, result) in rows {
        let status = match result {
            Ok(()) => "PASS".to_string(),
            Err(e) => {
                failed = true;
                format!("FAIL {e}")
            }
        };
        let row = format!("{codec:5} {w}x{h} {timing} {status}");
        println!("{row}");
        writeln!(f, "{row}")?;
    }
    if failed {
        return Err(fail("mux matrix failed"));
    }
    Ok(())
}
fn progressive(file: &Path, bytes: &[u8], movie: &mdcap_mux::movie::Movie) -> Result<()> {
    let plan = mdcap_mux::movie::progressive(movie).map_err(|e| fail(&e.to_string()))?;
    let data = plan
        .assemble(bytes)
        .ok_or_else(|| fail("rewrite range outside source"))?;
    fs::write(file, data)?;
    Ok(())
}
unsafe fn checks(dir: &Path, codec: &str, w: u32, h: u32, variable: bool) -> Result<()> {
    use crate::{
        mux_check::Case,
        mux_oracle::{require, Expected},
    };
    use mdcap_mux::{
        cut::{cut, Snap},
        scan::scan,
    };
    let mut results = Vec::new();
    let source = dir.join("source.mp4");
    let data = fs::read(&source)?;
    let reference = Expected::load(&source, false, variable)?;
    let scan_result = scan(&data);
    require(
        scan_result.problem.is_none() && scan_result.whole_end == data.len() as u64,
        "normal recording scan failed",
    )?;
    let movie = scan_result
        .movie
        .ok_or_else(|| fail("no normal movie index"))?;
    let mut check = |file: &Path,
                     expected: &Expected,
                     fragment: bool,
                     seq: &[u8],
                     hashes: &crate::mux_check::Hashes| {
        let case = Case {
            codec,
            w,
            h,
            seq: seq.into(),
        };
        let result = case.check(file, expected, fragment, hashes);
        let name = file.file_name().unwrap().to_string_lossy();
        let row = format!(
            "{name:<24} {}",
            match &result {
                Ok(s) => format!("PASS {s}"),
                Err(e) => format!("FAIL {e}"),
            }
        );
        println!("{row}");
        results.push((result.is_ok(), row));
    };
    let seq = fs::read(source.with_extension("header"))?;
    let hashes = Case::hashes(&source)?;
    check(&source, &reference, true, &seq, &hashes);
    let plain = dir.join("plain.mp4");
    progressive(&plain, &data, &movie)?;
    let live = dir.join("writer-plain.mp4");
    require(
        fs::read(&live)? == fs::read(&plain)?,
        "writer and recovered indices disagree on normal finish",
    )?;
    check(&live, &reference, false, &seq, &hashes);
    check(&plain, &reference, false, &seq, &hashes);
    let ranges = reference.requested_ranges()?;
    fs::write(
        dir.join("ranges.txt"),
        format!("requested ranges in 100 ns units: {ranges:?}\n"),
    )?;
    for (tag, mode) in [("outward", Snap::Outward), ("inward", Snap::Inward)] {
        let (expected, runs) = reference.cut(&ranges, mode == Snap::Outward)?;
        let trimmed = cut(&movie, &ranges, mode).map_err(|e| fail(&e.to_string()))?;
        let actual: Vec<_> = trimmed
            .kept
            .iter()
            .map(|&(a, b)| {
                (
                    crate::mux_oracle::ticks(a, 90000),
                    crate::mux_oracle::ticks(b, 90000),
                )
            })
            .collect();
        require(
            actual == runs,
            "kept ranges disagree with encoder key-frame oracle",
        )?;
        let path = dir.join(format!("{tag}.mp4"));
        fs::write(
            &path,
            trimmed
                .rewrite
                .assemble(&data)
                .ok_or_else(|| fail("cut copy plan"))?,
        )?;
        check(&path, &expected, false, &seq, &hashes);
    }
    let killed = dir.join("killed.mp4");
    let raw = fs::read(&killed)?;
    let seq = fs::read(killed.with_extension("header"))?;
    let mut prefix = Expected::load(&killed, true, variable)?;
    let scanned = scan(&raw);
    let committed = scanned
        .movie
        .as_ref()
        .and_then(|m| m.video())
        .map_or(0, |v| v.samples.len());
    if scanned.problem.is_some() {
        // A kill inside a write can also discard the last submitted complete GOP.
        if committed < prefix.video.len() {
            shorten(&mut prefix)?;
        }
    }
    require(
        committed == prefix.video.len(),
        "unexpected recovered prefix",
    )?;
    let repaired = dir.join("recovered.mp4");
    fs::copy(&killed, &repaired)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&repaired)?
        .set_len(scanned.whole_end)?;
    let hashes = Case::hashes(&repaired)?;
    // Report the untouched file independently, even when recovery removed a torn tail.
    check(&killed, &prefix, true, &seq, &hashes);
    check(&repaired, &prefix, true, &seq, &hashes);
    let finish = dir.join("recovered-plain.mp4");
    progressive(
        &finish,
        &raw[..scanned.whole_end as usize],
        scanned.movie.as_ref().unwrap(),
    )?;
    check(&finish, &prefix, false, &seq, &hashes);
    // Kill timing rarely catches a partial write. Also cut one byte inside the last real mdat.
    let repaired_data = fs::read(&repaired)?;
    let torn = &repaired_data[..repaired_data.len() - 1];
    let prior = scan(torn);
    require(
        prior.problem.is_some() && prior.fragments + 1 == scanned.fragments,
        "torn final mdat was not discarded",
    )?;
    let torn_path = dir.join("torn-recovered.mp4");
    fs::write(&torn_path, torn)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&torn_path)?
        .set_len(prior.whole_end)?;
    shorten(&mut prefix)?;
    check(&torn_path, &prefix, true, &seq, &hashes);
    if variable {
        for name in [
            "source.mp4",
            "plain.mp4",
            "recovered-plain.mp4",
            "outward.mp4",
            "inward.mp4",
        ] {
            let result = crate::vlc::play(&dir.join(name), true);
            let message = match &result {
                Ok(s) => format!("{name} PASS {s}"),
                Err(e) => format!("{name} FAIL VLC {e}"),
            };
            println!("{message}");
            results.push((result.is_ok(), message));
        }
    }
    fs::write(
        dir.join("checks.txt"),
        results
            .iter()
            .map(|r| r.1.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    )?;
    require(
        results.iter().all(|r| r.0),
        "see checks.txt for failed artifacts",
    )
}
fn shorten(e: &mut crate::mux_oracle::Expected) -> Result<()> {
    let last = e
        .video
        .iter()
        .rposition(|f| f.key)
        .filter(|&i| i > 0)
        .ok_or_else(|| fail("recovery needs two prior fragments"))?;
    e.end = e.video[last].dts;
    e.video.truncate(last);
    e.audio.retain(|t| t * 90000 < e.end * 48000);
    e.audio_indices.truncate(e.audio.len());
    Ok(())
}
