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
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type ResultBox<T> = Result<T, Box<dyn std::error::Error>>;

pub(crate) fn verified_awake() -> bool {
    std::env::var("MDCAP_GPU_VERIFIED_AWAKE").as_deref() == Ok("1")
}

pub(crate) fn hdr_selftest() -> i32 {
    if !verified_awake()
        && let Some((idle, Some(limit))) = mdcap_capture::display_idle_ms()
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

const HELD_DEFAULT: &str = "default-path";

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
    let selected_hdr = mdcap_capture::Warm::hdr_outputs()?
        .iter()
        .any(|output| output.intersect(region).is_some());
    let mut mismatches = Vec::new();
    let mut samples = [[0; 2]; 3];
    let mut cases = Vec::new();
    for (group, delay) in [150, 300, 450].into_iter().enumerate() {
        for trial in 1..=3 {
            cases.push((
                format!("confirm-{delay}-{trial}"),
                delay,
                false,
                None,
                Some(group),
            ));
        }
    }
    cases.extend([
        ("changed".into(), 450, true, None, None),
        // The default standby path holds the GPU: no --low-memory.
        ("held-default".into(), 300, false, Some(HELD_DEFAULT), None),
        ("disabled".into(), 450, false, Some("--no-gpu"), None),
        (
            "metadata".into(),
            150,
            false,
            Some("metadata-failure"),
            None,
        ),
        (
            "rebuild-panic".into(),
            450,
            false,
            Some("panic-in-rebuild"),
            None,
        ),
        (
            "preview-panic".into(),
            480,
            false,
            Some("panic-in-preview"),
            None,
        ),
        (
            "repaint-error".into(),
            450,
            false,
            Some("repaint-failure"),
            None,
        ),
    ]);
    let faults_only = std::env::var_os("MDCAP_HDR_FAULTS_ONLY").is_some();
    let only = std::env::var("MDCAP_HDR_CASE").ok();
    let selected: Vec<_> = cases
        .into_iter()
        .filter(|(name, _, _, inject, _)| {
            (!faults_only || matches!(inject, Some("panic-in-preview" | "repaint-failure")))
                && only.as_ref().is_none_or(|only| only == name)
        })
        .collect();
    if selected.is_empty() {
        return Err("HDR selftest selected no cases".into());
    }
    for (name, delay, animate, inject, timing_group) in selected {
        let dir = root.join(&name);
        fs::create_dir_all(&dir)?;
        let lib = dir.join("library");
        let folder = dir.join("export");
        let script = dir.join("events.txt");
        fs::write(
            &script,
            format!(
                "0 down {} {} ctrl\n35 up {} {} ctrl\n{delay} key enter\n",
                region.x,
                region.y,
                region.right(),
                region.bottom()
            ),
        )?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(["shot", "--standby"])
            .args((inject != Some(HELD_DEFAULT)).then_some("--low-memory"))
            .args(["--no-clipboard", "--hdr-copy-test", "--library"])
            .arg(&lib)
            .arg("--folder")
            .arg(&folder)
            .arg("--script")
            .arg(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(0x0800_0000);
        if let Some(flag) = inject.filter(|flag| *flag != HELD_DEFAULT) {
            if flag == "--no-gpu" {
                command.arg(flag);
            } else {
                command.args(["--inject", flag]);
            }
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
        if inject == Some(HELD_DEFAULT) {
            // The standby GPU starts after Ready. A sleeping child has had time to finish it.
            thread::sleep(Duration::from_millis(1500));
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
        if animate {
            thread::sleep(Duration::from_millis(delay + 5));
        }
        drop(witness);
        wait(&mut child, Duration::from_secs(10))?;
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
        for line in log.lines().filter(|l| {
            l.starts_with("repaint")
                || l.starts_with("preview skipped")
                || l.starts_with("max_active_pump_gap_us=")
        }) {
            println!("{name}: {line}");
        }
        if !output.status.success()
            || !log.contains("activation_messages=0")
            || !log.contains("done_before_fade=true")
        {
            return Err(log.into_owned().into());
        }
        let terminal = stdout.lines().collect::<Result<Vec<_>, _>>()?;
        if !terminal
            .iter()
            .any(|line| matches!(FromChild::decode(line), Ok(FromChild::Done { .. })))
        {
            return Err("No Done on capture stdout".into());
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
        let used_gpu =
            decision.starts_with("GPU frame used") || decision.starts_with("Held GPU frame used");
        if inject == Some(HELD_DEFAULT) {
            let held = decision
                .split_whitespace()
                .find_map(|word| word.strip_prefix("held="))
                .unwrap_or("missing");
            println!("{name}: held={held}");
            if !held_matches_topology(held, selected_hdr) {
                mismatches.push(format!(
                    "Default-path HDR copy did not use the held frame: {decision}\n{log}"
                ));
            }
        }
        if let Some(group) = timing_group {
            samples[group][0] += usize::from(used_gpu);
            samples[group][1] += 1;
        }
        let original = original_directory(&lib, &capture.id.to_text())?;
        let expected = if decision.starts_with("Held GPU frame used") {
            fs::read(original.join("exact.png"))? == fs::read(exported)?
                && original.join("original.png").is_file()
        } else if used_gpu {
            let png_matches = fs::read(original.join("exact.png"))? == fs::read(exported)?;
            let delivery = measured(decision, "delivery_us=")?;
            let enhancement = measured(decision, "enhancement_start_us=")?;
            let durable_first = measured(decision, "gpu_after_store_us=").is_ok()
                && original.join("original.png").is_file();
            if !durable_first || delivery > enhancement {
                return Err("HDR publication stages were out of order".into());
            }
            let changed = measured(decision, "corrected_tiles=")?
                + measured(decision, "uncorrected_tiles=")?
                + measured(decision, "late_tiles=")?;
            png_matches && (!animate || changed > 0) && inject != Some("panic-in-rebuild")
        } else if decision.contains("GDI copy used") {
            let data = mdshared_text::image::decode(
                &fs::read(original.join("original.png"))?,
                mdshared_text::image::Limits::DEFAULT,
            )
            .map_err(std::io::Error::other)?;
            let x = (region.x - display.x) as usize;
            let y = (region.y - display.y) as usize;
            let mut rgba = Vec::new();
            for j in y..y + region.h as usize {
                let start = (j * data.width as usize + x) * 4;
                rgba.extend_from_slice(&data.rgba[start..start + region.w as usize * 4]);
            }
            let image = mdshared_text::image::Image::new(region.w as u32, region.h as u32, rgba)
                .ok_or("Invalid key-time crop")?;
            mdcap_library::verify_image(Path::new(exported), &image)?;
            if inject == Some("panic-in-rebuild") {
                decision.contains("rebuild panicked")
            } else {
                true
            }
        } else {
            false
        };
        let exercised = match inject {
            Some("panic-in-preview") => log.contains("preview skipped: rebuild panicked"),
            Some("repaint-failure") => log.contains("repaint skipped:"),
            _ => true,
        };
        if !expected || (faults_only && !exercised) {
            mismatches.push(format!("Unexpected {name} decision: {decision}"));
        }
    }
    for (delay, [rebuilt, total]) in [150, 300, 450].into_iter().zip(samples) {
        if total != 0 {
            println!("confirm_ms={delay} rebuilt={rebuilt}/{total}");
        }
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(mismatches.join("\n").into())
    }
}

fn measured(line: &str, key: &str) -> ResultBox<u128> {
    let text = line
        .split_whitespace()
        .find_map(|word| word.strip_prefix(key))
        .ok_or("Missing stage timing")?;
    Ok(text
        .strip_prefix("Some(")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(text)
        .parse()?)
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

pub(crate) fn run(case: Option<&std::ffi::OsStr>) -> i32 {
    let result = match case {
        None => check(),
        Some(case) if case == "record_picker" => {
            run_record_picker(&std::env::temp_dir(), record_picker)
        }
        Some(case) if case == "recorder_launch" => recorder_launch(),
        // The child the launch probe starts: it only has to exist and leave.
        Some(case) if case == "recorder_launch_child" => Ok(()),
        Some(_) => {
            eprintln!("usage: mdcap-app --selftest [record_picker|recorder_launch]");
            return mdcap_proto::exit::BAD_ARGUMENTS;
        }
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("selftest: {error}");
            1
        }
    }
}

/// Whether this process, where it runs now, can start a recorder the way a self-test's
/// picker does. A harness runs this before its long stages: a job or token that forbids
/// the launch fails here in a moment instead of in the picker self-test much later. The
/// outcome of a user's launch from the same place is printed for the log and never fails
/// the probe: a harness's kill-on-close job is expected to refuse it.
fn recorder_launch() -> ResultBox<()> {
    use mdcap_capture::{RecorderOwner, start_recorder_process};
    let executable = std::env::current_exe()?;
    let args = [
        std::ffi::OsString::from("--selftest"),
        std::ffi::OsString::from("recorder_launch_child"),
    ];
    match start_recorder_process(&executable, &args, RecorderOwner::User) {
        Ok(process) => println!(
            "user launch: started{}",
            if process.used_breakaway_fallback() {
                " inside the job"
            } else {
                ""
            }
        ),
        Err(error) => println!("user launch: refused here ({error})"),
    }
    let process = start_recorder_process(&executable, &args, RecorderOwner::Test)
        .map_err(|error| format!("a self-test recorder cannot be started here: {error}"))?;
    println!(
        "test launch: started{}",
        if process.used_breakaway_fallback() {
            " inside the job"
        } else {
            ""
        }
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !process.has_exited() {
        if std::time::Instant::now() >= deadline {
            return Err("the launched child did not exit".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn run_record_picker(temp: &Path, check: impl FnOnce(&Path) -> ResultBox<()>) -> ResultBox<()> {
    let tick = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let folder = temp.join(format!("mdcap-record-picker-{}-{tick}", std::process::id()));
    fs::create_dir(&folder)?;
    println!("Test files: {}", folder.display());
    check(&folder)
}

#[test]
fn standalone_record_picker_uses_the_supplied_temp_directory() {
    let temp = std::env::temp_dir();
    run_record_picker(&temp, |folder| {
        assert_eq!(folder.parent(), Some(temp.as_path()));
        assert!(folder.is_dir());
        fs::remove_dir(folder)?;
        Ok(())
    })
    .unwrap();
}

fn selftest_folder() -> ResultBox<PathBuf> {
    let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("selftest")
        .join(id.to_string());
    fs::create_dir_all(&folder)?;
    println!("Test files: {}", folder.display());
    Ok(folder)
}

fn check() -> ResultBox<()> {
    let folder = selftest_folder()?;
    if std::env::var_os("MDCAP_PRECREATE_AB").is_some() {
        return standby_windows_ab(&folder);
    }
    if let Ok(spacing) = std::env::var("MDCAP_STANDBY_SPACING_MS") {
        return standby_cadence(&folder, Duration::from_millis(spacing.parse()?));
    }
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
            "last-region",
            "0 key l\n",
            Mode::LastRegion,
            After::Quiet,
            Outcome::Saved,
            Some("300,240,200,120"),
            true,
        ),
        (
            "last-region-off-display",
            RECTANGLE,
            Mode::LastRegion,
            After::Quiet,
            Outcome::Saved,
            Some("300,240,200,120"),
            true,
        ),
        (
            "discard",
            "0 down 300 240 ctrl\n10 up 500 360 ctrl\n35 key discard\n",
            Mode::Select,
            After::Annotate,
            Outcome::Discarded,
            None,
            false,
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
    let overlay_cases = std::env::var_os("MDCAP_OVERLAY_CASES").is_some();
    for (name, script, mode, after, outcome, rect, exported) in
        cases.into_iter().filter(|(name, ..)| {
            !benchmark
                && (!overlay_cases
                    || matches!(
                        *name,
                        "window" | "quiet" | "last-region" | "last-region-off-display" | "discard"
                    ))
        })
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
        one(&folder, &case, name.starts_with("last-region"), false)?;
    }
    if overlay_cases {
        return Ok(());
    }
    for injection in ["panic-in-interact", "error-in-interact", "panic-in-library"]
        .into_iter()
        .filter(|_| !benchmark)
    {
        interrupted(&folder, injection)?;
    }
    let mut pixels = Vec::new();
    let mut visible = Vec::new();
    let mut profile = [const { Vec::new() }; 5];
    let count = if benchmark && std::env::var_os("MDCAP_PROFILE_GPU").is_none() {
        30
    } else {
        20
    };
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
    record_picker(&folder)?;
    Ok(())
}

/// Two isolated scripted runs of the recording picker: an accepted pick and a cancel.
/// Foreground and activation counts must not change, no key
/// warning may appear, and a cancel must end with a clean `done`.
fn record_picker(root: &Path) -> ResultBox<()> {
    for (name, script, picked) in [
        (
            "record-pick",
            "0 down 300 240\n15 drag 560 400\n30 up 560 400\n45 key t\n60 key enter\n",
            true,
        ),
        ("record-cancel", "0 key escape\n20 key escape\n", false),
    ] {
        let dir = root.join(name);
        fs::create_dir_all(&dir)?;
        let events = dir.join("events.txt");
        fs::write(&events, script)?;
        let instance = format!("selftest-{}-{name}", std::process::id());
        let mut child = Command::new(std::env::current_exe()?)
            .args(["shot", "--no-clipboard", "--mode", "record", "--library"])
            .arg(dir.join("library"))
            .arg("--folder")
            .arg(dir.join("exports"))
            .arg("--script")
            .arg(events)
            .arg("--recorder-instance")
            .arg(&instance)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()?;
        run_then_cleanup(
            || wait(&mut child, Duration::from_secs(15)).map_err(Into::into),
            || crate::shot::recorder_client::stop_scripted_recorder(&instance).map_err(Into::into),
        )?;
        let output = child.wait_with_output()?;
        let log = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let details = || format!("{name}\n{stdout}\n{log}");
        let expected = mdcap_proto::exit::OK;
        // Scripted mode registers no keys, so the warning check does not verify hotkeys.
        if output.status.code() != Some(expected)
            || !log.contains("activation_messages=0")
            || log.contains("key warning")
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
            return Err(format!("Foreground changed: {}", details()).into());
        }
        let last = stdout.lines().last().ok_or_else(details)?;
        match (picked, FromChild::decode(last)?) {
            (
                true,
                FromChild::Done {
                    outcome: Outcome::RecordingStarted,
                    ..
                },
            ) => {}
            (
                false,
                FromChild::Done {
                    outcome: Outcome::Cancelled,
                    ..
                },
            ) => {}
            _ => return Err(details().into()),
        }
    }
    Ok(())
}

fn run_then_cleanup<T>(
    run: impl FnOnce() -> ResultBox<T>,
    cleanup: impl FnOnce() -> ResultBox<()>,
) -> ResultBox<T> {
    let result = run();
    let cleanup_result = cleanup();
    match result {
        Err(error) => {
            if let Err(cleanup_error) = cleanup_result {
                eprintln!("selftest: recorder cleanup also failed: {cleanup_error}");
            }
            Err(error)
        }
        Ok(value) => {
            cleanup_result?;
            Ok(value)
        }
    }
}

fn interrupted(root: &Path, injection: &str) -> ResultBox<()> {
    let folder = root.join(injection);
    let library = folder.join("library");
    let mut command = Command::new(std::env::current_exe()?);
    if injection == "panic-in-library" {
        fs::create_dir_all(&folder)?;
        let script = folder.join("events.txt");
        fs::write(
            &script,
            "0 down 300 240 ctrl\n10 up 440 300 ctrl\n25 key enter\n",
        )?;
        command.args(["shot", "--script"]).arg(script);
    } else {
        command.arg("shot");
    }
    let mut child = command
        .args(["--no-clipboard", "--inject", injection, "--library"])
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
        || !matches!(failure, FromChild::Failed { reason } if reason.contains("interaction") || reason.contains("library worker") || reason.contains("scoped thread panicked"))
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
    one_ready(root, case, standby, idle, None, false, || Ok(()))
}

fn one_ready(
    root: &Path,
    case: &Case<'_>,
    standby: bool,
    idle: bool,
    shared: Option<&Path>,
    precreate: bool,
    ready: impl FnOnce() -> ResultBox<()>,
) -> ResultBox<Option<(u32, u32, [u32; 5])>> {
    let dir = root.join(case.name);
    fs::create_dir_all(&dir)?;
    let script = dir.join("events.txt");
    fs::write(&script, case.script)?;
    let library = shared.unwrap_or(&dir).join("library");
    let exports = shared.unwrap_or(&dir).join("exports");
    let failed_export = case.name == "folder-failure";
    if case.name.starts_with("last-region") {
        let bounds = if case.name == "last-region-off-display" {
            mdcap_model::geom::Rect::new(i32::MAX - 200, 240, 200, 120)
        } else {
            mdcap_model::geom::Rect::new(300, 240, 200, 120)
        };
        let coverage = [bounds];
        let seed = mdcap_library::Shot {
            time_ms: 1,
            fields: mdcap_model::names::Fields {
                year: 2026,
                month: 12,
                day: 5,
                ..Default::default()
            },
            bounds,
            pointer: None,
            displays: "",
            coverage: &coverage,
            cursor: None,
        };
        let original = mdcap_library::store_fast(&library, &seed, &vec![0; 200 * 120])?;
        mdcap_library::finish(
            &library,
            &original,
            Some(bounds),
            "saved",
            None,
            "selftest seed",
            &[],
        )?;
    }
    if failed_export {
        fs::write(&exports, b"not a directory")?;
    }
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["shot", "--no-clipboard", "--library"])
        .arg(&library)
        .arg("--folder")
        .arg(&exports)
        .arg("--script")
        .arg(script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::piped())
        .creation_flags(0x0800_0000);
    if std::env::var_os("MDCAP_PROFILE_GPU").is_none() {
        command.arg("--no-gpu");
    }
    if standby {
        command.arg("--standby");
        if precreate {
            command.arg("--precreate-overlay");
        }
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
        if let Err(error) = ready() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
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
    if case.outcome == Outcome::Discarded {
        if replay.get(id).is_some()
            || replay.highest_id != Some(id)
            || original_directory(&library, &id.to_text()).is_ok()
        {
            return Err(details().into());
        }
        println!("discard: original removed and id tombstoned");
        return Ok(timing.map(|(p, v)| (p, v, [0; 5])));
    }
    if case.name == "last-region" && (timing.is_some() || !log.contains("thumbnail_ready=true")) {
        return Err(details().into());
    }
    if case.name == "last-region-off-display" && timing.is_none() {
        return Err(details().into());
    }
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
    if std::env::var_os("MDCAP_PROFILE_GPU").is_some()
        && let Some(line) = log.lines().find(|line| line.starts_with("picture="))
    {
        println!("{line}");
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

fn standby_cadence(root: &Path, spacing: Duration) -> ResultBox<()> {
    const COUNT: usize = 20;
    thread::scope(|scope| {
        let mut workers = Vec::with_capacity(COUNT);
        let mut overlap = 0;
        let mut scheduled = Instant::now();
        for index in 0..COUNT {
            let (ready, wait_ready) = mpsc::channel();
            let (fire, start) = mpsc::channel();
            let worker = scope.spawn(move || {
                let name = format!("cadence-{:02}", index + 1);
                let case = Case {
                    name: &name,
                    script: "0 down 300 240 ctrl\n65 up 500 360 ctrl\n",
                    mode: Mode::Select,
                    after: After::Quiet,
                    outcome: Outcome::Saved,
                    rect: Some("300,240,200,120"),
                    exported: true,
                };
                one_ready(root, &case, true, false, Some(root), false, || {
                    ready.send(())?;
                    start.recv()?;
                    Ok(())
                })
                .map_err(|error| error.to_string())
            });
            workers.push(worker);
            wait_ready.recv_timeout(Duration::from_secs(10))?;
            thread::sleep(scheduled.saturating_duration_since(Instant::now()));
            scheduled = Instant::now() + spacing;
            if workers[..index].iter().any(|worker| !worker.is_finished()) {
                overlap += 1;
            }
            fire.send(())?;
        }
        let mut pixels = Vec::new();
        let mut visible = Vec::new();
        for worker in workers {
            let (p, v, _) = worker
                .join()
                .map_err(|_| "Cadence worker panicked")??
                .ok_or("Missing standby visibility timing")?;
            pixels.push(p);
            visible.push(v);
        }
        println!(
            "cadence n={COUNT} spacing_ms={} overlap={overlap} min/median/max ms pixels={} visible={}",
            spacing.as_millis(),
            summary(&mut pixels),
            summary(&mut visible)
        );
        Ok(())
    })
}

fn standby_windows_ab(root: &Path) -> ResultBox<()> {
    let mut idle = Vec::new();
    for precreate in [false, true] {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "shot",
                "--standby",
                "--low-memory",
                "--no-clipboard",
                "--library",
            ])
            .arg(root.join("library"))
            .arg("--folder")
            .arg(root.join("exports"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .creation_flags(0x0800_0000);
        if precreate {
            command.arg("--precreate-overlay");
        }
        let mut child = command.spawn()?;
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().ok_or("Missing stdout")?).read_line(&mut line)?;
        if FromChild::decode(&line)? != FromChild::Ready {
            return Err("Missing Ready from memory probe".into());
        }
        idle.push(child);
    }
    thread::sleep(Duration::from_secs(30));
    for (precreate, mut child) in [false, true].into_iter().zip(idle) {
        let (private, _) = process_usage(child.id())?;
        child
            .stdin
            .take()
            .ok_or("Missing probe stdin")?
            .write_all(ToChild::Quit.encode().as_bytes())?;
        wait(&mut child, Duration::from_secs(5))?;
        println!("standby_windows private_30s precreate={precreate} bytes={private}");
    }

    let mut scheduled = Instant::now();
    let mut pixels = [Vec::new(), Vec::new()];
    let mut visible = [Vec::new(), Vec::new()];
    for pair in 0..20 {
        for precreate in [pair % 2 != 0, pair % 2 == 0] {
            let name = format!("windows-{precreate}-{:02}", pair + 1);
            let case = Case {
                name: &name,
                script: STANDBY,
                mode: Mode::Select,
                after: After::Annotate,
                outcome: Outcome::Saved,
                rect: Some("300,240,200,120"),
                exported: false,
            };
            let (p, v, _) = one_ready(root, &case, true, false, Some(root), precreate, || {
                thread::sleep(scheduled.saturating_duration_since(Instant::now()));
                scheduled = Instant::now() + Duration::from_secs(5);
                Ok(())
            })?
            .ok_or("Missing standby visibility timing")?;
            pixels[usize::from(precreate)].push(p);
            visible[usize::from(precreate)].push(v);
        }
    }
    for precreate in [false, true] {
        let index = usize::from(precreate);
        println!(
            "standby_windows precreate={precreate} n=20 min/median/max ms pixels={} visible={}",
            summary(&mut pixels[index]),
            summary(&mut visible[index])
        );
    }
    Ok(())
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

fn held_matches_topology(held: &str, hdr: bool) -> bool {
    held == if hdr { "used" } else { "sdr" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorder_cleanup_runs_after_picker_failure() {
        let called = std::cell::Cell::new(false);
        let result: ResultBox<()> = run_then_cleanup(
            || Err("picker timed out".into()),
            || {
                called.set(true);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(called.get());
    }

    #[test]
    fn timing_table_uses_the_middle_two_samples() {
        assert_eq!(summary(&mut [60, 30, 31, 20]), "20/30.5/60");
    }

    #[test]
    fn hdr_selftest_requires_a_used_held_frame() {
        assert!(held_matches_topology("used", true));
        assert!(!held_matches_topology("no-frame", true));
        assert!(!held_matches_topology("sdr", true));
        assert!(held_matches_topology("sdr", false));
    }
}
