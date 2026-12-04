//! Runs short capture scripts in real child processes on a normal Windows desktop.
//! All files go under this crate's target directory. The clipboard is always disabled.

use mdcap_capture::{Clock, process_usage};
use mdcap_model::{
    ids::CaptureId,
    journal,
    keytable::{After, Mode},
};
use mdcap_proto::{FromChild, Outcome, ToChild};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type ResultBox<T> = Result<T, Box<dyn std::error::Error>>;

pub(crate) fn hdr_selftest() -> i32 {
    if let Some((idle, Some(limit))) = mdcap_capture::display_idle_ms()
        && idle >= limit
    {
        println!(
            "SKIP HDR desktop tests: display idle timeout passed ({idle} ms idle, limit {limit} ms)"
        );
        return 0;
    }
    match check_hdr() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("HDR selftest: {error}");
            1
        }
    }
}

fn check_hdr() -> ResultBox<()> {
    use mdcap_capture::{Witness, display_bounds};
    use mdcap_model::geom::Rect;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/hdr-selftest")
        .join(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_nanos()
                .to_string(),
        );
    fs::create_dir_all(&root)?;
    println!("HDR test files: {}", root.display());
    let display = display_bounds()?
        .into_iter()
        .find(|r| r.w > 500 && r.h > 350)
        .ok_or("No usable desktop display")?;
    let region = Rect::new(display.x + 30, display.bottom() - 236, 340, 160);
    let mut mismatches = Vec::new();
    for (name, disable, animate) in [
        ("still", false, false),
        ("changed", false, true),
        ("disabled", true, false),
    ] {
        let dir = root.join(name);
        fs::create_dir_all(&dir)?;
        let lib = dir.join("library");
        let folder = dir.join("export");
        let script = dir.join("events.txt");
        fs::write(
            &script,
            format!(
                "0 down {} {} ctrl\n35 up {} {} ctrl\n420 key enter\n",
                region.x,
                region.y,
                region.right(),
                region.bottom()
            ),
        )?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "shot",
                "--standby",
                "--no-clipboard",
                "--hdr-copy-test",
                "--library",
            ])
            .arg(&lib)
            .arg("--folder")
            .arg(&folder)
            .arg("--script")
            .arg(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(0x0800_0000);
        if disable {
            command.arg("--no-gpu");
        }
        let mut child = command.spawn()?;
        let mut witness = animate
            .then(|| Witness::new(Rect::new(region.x + 30, region.y + 22, 64, 64)))
            .transpose()?;
        if animate {
            thread::sleep(Duration::from_millis(22));
        }
        let mut stdout = BufReader::new(child.stdout.take().ok_or("Missing stdout")?);
        let mut line = String::new();
        stdout.read_line(&mut line)?;
        if FromChild::decode(&line)? != FromChild::Ready {
            return Err("No Ready for HDR test".into());
        }
        child.stdin.take().ok_or("Missing stdin")?.write_all(
            ToChild::Shot {
                mode: Mode::Select,
                after: After::Annotate,
                hotkey_qpc: Clock::new()?.now(),
            }
            .encode()
            .as_bytes(),
        )?;
        line.clear();
        stdout.read_line(&mut line)?;
        if matches!(FromChild::decode(&line), Ok(FromChild::Visible { .. }))
            && let Some(w) = witness.as_mut()
        {
            w.colour(true)?;
        }
        thread::sleep(Duration::from_millis(425));
        drop(witness);
        wait(&mut child, Duration::from_secs(3))?;
        let output = child.wait_with_output()?;
        let log = String::from_utf8_lossy(&output.stderr);
        fs::write(dir.join("child.log"), log.as_bytes())?;
        let decision = log
            .lines()
            .find_map(|l| l.strip_prefix("picture="))
            .ok_or_else(|| log.to_string())?;
        let timing = log
            .lines()
            .find(|l| l.starts_with("notice_ready_ms="))
            .ok_or_else(|| log.to_string())?;
        println!("{name}: {decision}; {timing}");
        if !output.status.success() || !log.contains("activation_messages=0") {
            return Err(log.into_owned().into());
        }
        let replay = journal::replay(&fs::read_to_string(lib.join("journal.txt"))?);
        let capture = replay
            .captures
            .first()
            .ok_or("No stored HDR test capture")?;
        if !capture.used
            || !capture
                .extras
                .used
                .iter()
                .any(|v| v.strip_prefix("picture=") == Some(decision))
        {
            return Err("HDR decision was not saved to the capture journal".into());
        }
        let exported = capture
            .copied_to
            .as_ref()
            .ok_or("No exported HDR test picture")?;
        let mut expected = false;
        if disable {
            expected = decision.contains("disabled");
        } else if animate {
            expected = decision.starts_with("screen changed, GDI copy used");
        } else if decision.starts_with("GPU frame used")
            && decision.contains("sampled_before_confirm=true")
        {
            let original = original_directory(&lib, &capture.id.to_text())?;
            expected = fs::read(original.join("exact.png"))? == fs::read(exported)?;
        }
        if !expected {
            mismatches.push(format!("Unexpected {name} decision: {decision}"));
        }
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(mismatches.join("\n").into())
    }
}

fn original_directory(library: &Path, id: &str) -> ResultBox<PathBuf> {
    let mut paths = vec![library.to_owned()];
    while let Some(path) = paths.pop() {
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(id))
        {
            return Ok(path);
        }
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                paths.push(entry.path());
            }
        }
    }
    Err("Missing original directory".into())
}

const RECTANGLE: &str = "0 down 300 240 ctrl\n20 drag 460 330 ctrl\n40 up 460 330 ctrl\n60 down 460 330 ctrl\n80 up 500 360 ctrl\n100 key save\n";
const STANDBY: &str = "0 down 300 240 ctrl\n15 up 460 330 ctrl\n30 down 460 330 ctrl\n45 up 500 360 ctrl\n65 key enter\n";

pub(crate) fn gdi_bench() -> i32 {
    match mdcap_capture::benchmark_gdi(12) {
        Ok(rows) => {
            for row in rows {
                println!("{row}");
            }
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

pub(crate) fn run() -> i32 {
    match check() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("selftest: {error}");
            1
        }
    }
}

fn check() -> ResultBox<()> {
    let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("selftest")
        .join(id.to_string());
    fs::create_dir_all(&folder)?;
    println!("Test files: {}", folder.display());
    let cases = [
        (
            "rectangle",
            RECTANGLE,
            Mode::Select,
            After::Annotate,
            Outcome::Saved,
            Some("300,240,200,120"),
            true,
        ),
        (
            "folder-failure",
            RECTANGLE,
            Mode::Select,
            After::Annotate,
            Outcome::Saved,
            Some("300,240,200,120"),
            false,
        ),
        (
            "window",
            "0 window-down\n25 window-up\n50 key enter\n",
            Mode::Window,
            After::Annotate,
            Outcome::Saved,
            None,
            false,
        ),
        (
            "full",
            "0 key f\n25 key f\n50 key save\n",
            Mode::Select,
            After::Annotate,
            Outcome::Saved,
            None,
            true,
        ),
        (
            "quiet",
            "0 key f\n",
            Mode::Display,
            After::Quiet,
            Outcome::Saved,
            None,
            true,
        ),
        (
            "display-change",
            "0 close\n",
            Mode::Select,
            After::Annotate,
            Outcome::Cancelled,
            Some(""),
            false,
        ),
        (
            "escape",
            "0 key escape\n",
            Mode::Select,
            After::Annotate,
            Outcome::Cancelled,
            Some(""),
            false,
        ),
    ];
    let benchmark = std::env::var_os("MDCAP_PROFILE").is_some();
    for (name, script, mode, after, outcome, rect, exported) in
        cases.into_iter().filter(|_| !benchmark)
    {
        let case = Case {
            name,
            script,
            mode,
            after,
            outcome,
            rect,
            exported,
        };
        one(&folder, &case, false, false)?;
    }
    for injection in ["panic-in-interact", "error-in-interact"]
        .into_iter()
        .filter(|_| !benchmark)
    {
        interrupted(&folder, injection)?;
    }
    let mut pixels = Vec::new();
    let mut visible = Vec::new();
    let mut profile = [const { Vec::new() }; 5];
    let count = if benchmark { 30 } else { 20 };
    for index in 0..count {
        let name = format!("standby-{}", index + 1);
        let case = Case {
            name: &name,
            script: STANDBY,
            mode: Mode::Select,
            after: After::Annotate,
            outcome: Outcome::Saved,
            rect: Some("300,240,200,120"),
            exported: false,
        };
        let Some((p, v, parts)) = one(&folder, &case, true, index == 0 && !benchmark)? else {
            return Err("Missing standby visibility timing".into());
        };
        pixels.push(p);
        visible.push(v);
        for (samples, value) in profile.iter_mut().zip(parts) {
            samples.push(value);
        }
    }
    println!(
        "standby n={count} min/median/max ms pixels={} visible={}",
        summary(&mut pixels),
        summary(&mut visible)
    );
    for (name, times) in ["pipe", "dispatch", "setup", "blit", "metadata"]
        .into_iter()
        .zip(&mut profile)
    {
        println!("standby {name} min/median/max us {}", summary(times));
    }
    Ok(())
}

fn interrupted(root: &Path, injection: &str) -> ResultBox<()> {
    let folder = root.join(injection);
    let library = folder.join("library");
    let mut child = Command::new(std::env::current_exe()?)
        .args(["shot", "--no-clipboard", "--inject", injection, "--library"])
        .arg(&library)
        .arg("--folder")
        .arg(folder.join("export"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()?;
    let start = Instant::now();
    wait(&mut child, Duration::from_secs(1))?;
    let output = child.wait_with_output()?;
    let log = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().last().ok_or("Missing failure")?;
    let failure = FromChild::decode(line)?;
    let id = line
        .split('\t')
        .nth(3)
        .and_then(CaptureId::parse)
        .ok_or("Failure lost the stored id")?;
    let replay = journal::replay(&fs::read_to_string(library.join("journal.txt"))?);
    if output.status.code() != Some(mdcap_proto::exit::FAILED)
        || !matches!(failure, FromChild::Failed { reason } if reason.contains("interaction"))
        || !log.contains("activation_messages=0")
        || replay.get(id).is_none_or(|cap| cap.used)
        || replay.damaged != 0
        || replay.captures.len() != 1
    {
        return Err(
            format!("{injection} did not preserve an unused original: {stdout}\n{log}").into(),
        );
    }
    println!(
        "{injection}: preserved unused original {id}, exited in {} ms",
        start.elapsed().as_millis()
    );
    Ok(())
}

struct Case<'a> {
    name: &'a str,
    script: &'a str,
    mode: Mode,
    after: After,
    outcome: Outcome,
    rect: Option<&'a str>,
    exported: bool,
}

fn one(
    root: &Path,
    case: &Case<'_>,
    standby: bool,
    idle: bool,
) -> ResultBox<Option<(u32, u32, [u32; 5])>> {
    let dir = root.join(case.name);
    fs::create_dir_all(&dir)?;
    let script = dir.join("events.txt");
    fs::write(&script, case.script)?;
    let library = dir.join("library");
    let exports = dir.join("exports");
    let failed_export = case.name == "folder-failure";
    if failed_export {
        fs::write(&exports, b"not a directory")?;
    }
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["shot", "--no-clipboard", "--no-gpu", "--library"])
        .arg(&library)
        .arg("--folder")
        .arg(&exports)
        .arg("--script")
        .arg(script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::piped())
        .creation_flags(0x0800_0000);
    if standby {
        command.arg("--standby");
    } else {
        command
            .arg("--mode")
            .arg(case.mode.to_text())
            .arg("--after")
            .arg(case.after.to_text());
    }
    let mut child = command.spawn()?;
    if standby {
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().ok_or("Missing stdout")?).read_line(&mut line)?;
        if FromChild::decode(&line)? != FromChild::Ready {
            return Err("Missing Ready".into());
        }
        if idle {
            let pid = child.id();
            let (_, before) = process_usage(pid)?;
            let start = Instant::now();
            thread::sleep(Duration::from_secs(30));
            let (private, _) = process_usage(pid)?;
            thread::sleep(Duration::from_secs(60).saturating_sub(start.elapsed()));
            let (_, after) = process_usage(pid)?;
            println!(
                "standby idle private_bytes={private} cpu_ms_60s={:.4}",
                after.saturating_sub(before) as f64 / 10000.0
            );
        }
        let clock = Clock::new()?;
        let command = ToChild::Shot {
            mode: case.mode.clone(),
            after: case.after,
            hotkey_qpc: clock.now(),
        };
        child
            .stdin
            .take()
            .ok_or("Missing stdin")?
            .write_all(command.encode().as_bytes())?;
    }
    wait(&mut child, Duration::from_secs(15))?;
    let output = child.wait_with_output()?;
    let log = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let details = || format!("{}\n{}\n{}", case.name, stdout, log);
    let expected_code = if failed_export {
        mdcap_proto::exit::FAILED
    } else {
        mdcap_proto::exit::OK
    };
    if output.status.code() != Some(expected_code)
        || !log.contains("activation_messages=0")
        || !log.contains("verified_png")
    {
        return Err(details().into());
    }
    let focus = log
        .lines()
        .find(|line| line.contains("foreground_before="))
        .ok_or_else(details)?;
    let value = |field: &str| {
        focus
            .split_whitespace()
            .find_map(|word| word.strip_prefix(field))
    };
    if value("foreground_before=") != value("foreground_after=")
        || value("foreground_before=") == Some("0")
    {
        return Err(format!("Foreground changed or was unavailable: {}", details()).into());
    }
    let mut timing = None;
    let mut found = None;
    for line in stdout.lines() {
        match FromChild::decode(line)? {
            FromChild::Visible {
                pixels_ms,
                visible_ms,
            } => timing = Some((pixels_ms, visible_ms)),
            FromChild::Failed { reason }
                if failed_export && reason.contains("Folder copy failed") =>
            {
                found = line.split('\t').nth(3).and_then(CaptureId::parse);
            }
            FromChild::Done { id, outcome } if !failed_export && outcome == case.outcome => {
                found = CaptureId::parse(&id)
            }
            _ => return Err(details().into()),
        }
    }
    let id = found.ok_or_else(details)?;
    let replay = journal::replay(&fs::read_to_string(library.join("journal.txt"))?);
    let entry = replay.get(id).ok_or_else(details)?;
    let selected = entry
        .extras
        .used
        .iter()
        .find_map(|field| field.strip_prefix("selection="))
        .ok_or_else(details)?;
    if entry.used == (case.outcome == Outcome::Cancelled)
        || entry.copied_to.is_some() != case.exported
        || replay.damaged != 0
        || case.rect.is_some_and(|expected| selected != expected)
        || entry.used && selected.is_empty()
    {
        return Err(details().into());
    }
    if let Some((p, v)) = timing {
        println!(
            "{} pixels_ms={p} visible_ms={v} selection={selected}",
            case.name
        );
    } else {
        println!(
            "{} pixels_ms={} visible_ms=none selection={selected}",
            case.name,
            value("pixels_ms=").unwrap_or("unavailable")
        );
    }
    if let Some(line) = log.lines().find(|line| line.starts_with("first_frame ")) {
        println!("{line}");
    }
    let mut profile = [0; 5];
    let trace = log
        .lines()
        .find(|line| line.starts_with("profile "))
        .ok_or_else(details)?;
    for (field, value) in trace.split_whitespace().skip(1).zip(&mut profile) {
        *value = field.split_once('=').ok_or_else(details)?.1.parse()?;
    }
    Ok(timing.map(|(p, v)| (p, v, profile)))
}

fn wait(child: &mut Child, timeout: Duration) -> io_result::Result<()> {
    let start = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Scripted capture exceeded its deadline",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

use std::io as io_result;

fn summary(values: &mut [u32]) -> String {
    values.sort_unstable();
    let n = values.len();
    let median = (f64::from(values[(n - 1) / 2]) + f64::from(values[n / 2])) / 2.0;
    format!("{}/{median:.1}/{}", values[0], values[n - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_table_uses_the_middle_two_samples() {
        assert_eq!(summary(&mut [60, 30, 31, 20]), "20/30.5/60");
    }
}
