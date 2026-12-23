//! `mdcap.exe --selftest`: a resident driven end to end with the fake capture child, no person
//! needed.
//!
//! It starts a resident of its own (`--instance selftest-<pid>`, so it cannot meet a real one)
//! with a key table of `Ctrl+Alt+F10` and `Ctrl+Alt+F11` only, `mdcap-fake-app.exe` as the child
//! and a log in a temporary folder, then checks through `--status` and the log:
//!
//! 1. both rows registered and the standby child ready;
//! 2. three `WM_HOTKEY` messages posted to the resident's own window (no input is synthesised)
//!    each reach the child, which is replaced after it exits, and each capture's times are logged;
//! 3. a standby child killed from outside is replaced;
//! 4. a child that fails three times in a row stops the restarts and raises the warning, and the
//!    next hotkey tries again; a child that never says ready is killed after five seconds and the
//!    waiting capture goes to its replacement;
//! 5. idle for 60 s with a standby child: the resident's and the child's processor time (must be
//!    0 ms), private bytes and working set, measured from outside so the measuring wakes neither;
//! 6. `--quit` ends the resident and its child, and nothing is left.
//!
//! With `MDCAP_SELFTEST_MENU=1` it also asks the resident to show its tray menu once and to close
//! it after 250 ms, and checks the log says it was shown.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    PROCESS_VM_READ, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_HOTKEY};

use super::Owned;
use crate::args::names;
use crate::keys::{MOD_ALT, MOD_CONTROL};
use crate::status::Status;

struct Run {
    exe: PathBuf,
    instance: String,
    dir: PathBuf,
    control: PathBuf,
    log: PathBuf,
    failures: u32,
}

impl Run {
    fn check(&mut self, ok: bool, what: &str) -> bool {
        println!("{} {what}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            self.failures += 1;
        }
        ok
    }

    fn status(&self) -> Option<Status> {
        let file = self.dir.join("status.txt");
        let _ = std::fs::remove_file(&file);
        let ok = Command::new(&self.exe)
            .args(["--instance", &self.instance, "--status"])
            .arg(&file)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return None;
        }
        std::fs::read_to_string(&file)
            .ok()
            .map(|t| Status::parse(&t))
    }

    /// Ask for the status until `want` holds or `ms` pass; the last status seen.
    fn wait(&self, ms: u64, want: impl Fn(&Status) -> bool) -> (bool, Option<Status>) {
        let until = super::now_ms() + ms;
        let mut last = None;
        loop {
            if let Some(s) = self.status() {
                if want(&s) {
                    return (true, Some(s));
                }
                last = Some(s);
            }
            if super::now_ms() >= until {
                return (false, last);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn control(&self, text: &str) {
        let _ = std::fs::write(&self.control, text);
    }
}

fn post_hotkey(hwnd: HWND, id: usize) -> bool {
    // F10 with Ctrl and Alt, as WM_HOTKEY's lParam carries them; the id is what matters.
    let lp = (MOD_CONTROL | MOD_ALT) as isize | (0x79 << 16);
    // SAFETY: posts a message to the resident's window; no input is synthesised.
    unsafe { PostMessageW(Some(hwnd), WM_HOTKEY, WPARAM(id), LPARAM(lp)) }.is_ok()
}

fn open(pid: u32) -> Option<Owned> {
    // SAFETY: opens a process for reading its times and memory, waiting and ending it.
    unsafe {
        OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
            false,
            pid,
        )
    }
    .ok()
    .map(Owned)
}

fn kill(pid: u32) -> bool {
    match open(pid) {
        // SAFETY: ends a process this test started (through the resident).
        Some(h) => unsafe { TerminateProcess(h.raw(), 1) }.is_ok(),
        None => false,
    }
}

fn gone(process: &Owned, ms: u32) -> bool {
    // SAFETY: waits on a handle we own.
    unsafe { WaitForSingleObject(process.raw(), ms) == WAIT_OBJECT_0 }
}

/// The `visible_ms` and `pixels_ms` of each logged capture.
fn logged_times(log: &str) -> Vec<(u32, u32)> {
    log.lines()
        .filter_map(|l| {
            let p = l
                .split("pixels_ms=")
                .nth(1)?
                .split(' ')
                .next()?
                .parse()
                .ok()?;
            let v = l.split("visible_ms=").nth(1)?.trim().parse().ok()?;
            Some((p, v))
        })
        .collect()
}

/// Run the self test; the process's exit code (0 when everything passed).
pub fn run() -> i32 {
    let Ok(exe) = std::env::current_exe() else {
        return 2;
    };
    let fake = exe.with_file_name("mdcap-fake-app.exe");
    if !fake.exists() {
        println!(
            "FAIL {} is missing; build the crate's binaries first",
            fake.display()
        );
        return 2;
    }
    let dir = std::env::temp_dir().join(format!("mdcap-selftest-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let keys = dir.join("keys.txt");
    let _ = std::fs::write(
        &keys,
        "# selftest: only these two keys\nCtrl+Alt+F10 = select\nCtrl+Alt+F11 = window, quiet\n",
    );
    let mut run = Run {
        exe: exe.clone(),
        instance: format!("selftest-{}", std::process::id()),
        control: dir.join("fake-control.txt"),
        log: dir.join("resident.log"),
        dir: dir.clone(),
        failures: 0,
    };
    run.control("");
    println!("selftest: folder {}", dir.display());
    let menu = std::env::var("MDCAP_SELFTEST_MENU").is_ok_and(|v| v == "1");
    let mut resident = match Command::new(&exe)
        .args(["--instance", &run.instance, "--library"])
        .arg(dir.join("library"))
        .arg("--keys")
        .arg(&keys)
        .arg("--app")
        .arg(&fake)
        .arg("--log")
        .arg(&run.log)
        .env("MDCAP_FAKE_CONTROL", &run.control)
        .env("MDCAP_FAKE_LIBRARY", dir.join("library"))
        .env("MDCAP_FAKE_INSTANCE", &run.instance)
        .env("MDCAP_FAKE_ROLES", dir.join("roles.txt"))
        .env("MDCAP_MENU_CLOSE_MS", if menu { "250" } else { "" })
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            println!("FAIL could not start the resident: {e}");
            return 1;
        }
    };
    let code = steps(&mut run, menu);
    // Whatever happened, end the resident.
    let quit = Command::new(&exe)
        .args(["--instance", &run.instance, "--quit"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let resident_pid = resident.id();
    let resident_handle = open(resident_pid);
    let ended = resident_handle.as_ref().is_none_or(|h| gone(h, 5_000));
    if !ended {
        let _ = resident.kill();
    }
    let _ = resident.wait();
    run.check(quit && ended, "--quit ended the resident");
    let children_gone = code.iter().all(|h| gone(h, 2_000));
    run.check(children_gone, "no capture child is left running");
    let log = run.log_text();
    run.check(log.contains("quit"), "the resident logged its quit");
    println!(
        "selftest: {} failed; log {}",
        run.failures,
        run.log.display()
    );
    if run.failures == 0 { 0 } else { 1 }
}

/// The checks with the resident running; the handles of every child seen, to check at the end.
fn steps(run: &mut Run, menu: bool) -> Vec<Owned> {
    let mut children = Vec::new();
    let (ok, s) = run.wait(10_000, |s| s.standby == "ready" && s.rows.len() == 2);
    if !run.check(ok, "the resident started and its standby child is ready") {
        println!("  last status: {s:?}");
        return children;
    }
    let s = s.unwrap_or_default();
    let registered = s.rows.iter().all(|(_, state)| state == "registered");
    run.check(registered, "Ctrl+Alt+F10 and Ctrl+Alt+F11 registered");
    for (row, state) in &s.rows {
        println!("  {row}: {state}");
    }
    let Some(hwnd) = super::single::find(&names(Some(&run.instance)).1, 2_000) else {
        run.check(false, "the resident's window was found");
        return children;
    };

    // 2. Three hotkeys.
    let mut pid = s.standby_pid;
    children.extend(open(pid));
    for n in 1..=3u64 {
        post_hotkey(hwnd, 1);
        let old = pid;
        let (ok, s) = run.wait(5_000, |s| {
            s.captures == n && s.standby == "ready" && s.standby_pid != old
        });
        run.check(
            ok,
            &format!("hotkey {n}: the child took the capture and was replaced"),
        );
        if let Some(s) = s {
            pid = s.standby_pid;
            children.extend(open(pid));
        }
    }
    let times = logged_times(&run.log_text());
    run.check(
        times.len() >= 3,
        "each capture's pixels_ms and visible_ms were logged",
    );
    for (p, v) in &times {
        println!(
            "  logged: pixels_ms={p} visible_ms={v} (fake child: key to line received, and + 30 ms)"
        );
    }

    // 3. A standby child killed from outside.
    let old = pid;
    run.check(kill(old), "killed the standby child from outside");
    let (ok, s) = run.wait(5_000, |s| {
        s.standby == "ready" && s.standby_pid != old && s.failures == 1
    });
    run.check(
        ok,
        "the killed standby child was replaced (one failure counted)",
    );
    if let Some(s) = &s {
        pid = s.standby_pid;
        children.extend(open(pid));
    }
    post_hotkey(hwnd, 2);
    let (ok, s) = run.wait(5_000, |s| {
        s.captures == 4 && s.standby == "ready" && s.failures == 0
    });
    run.check(ok, "a finished capture resets the count of failures");
    if let Some(s) = &s {
        pid = s.standby_pid;
        children.extend(open(pid));
    }

    // 4. Three failures in a row, then retry on the next key.
    run.control("fail");
    kill(pid);
    let started = super::now_ms();
    let (ok, s) = run.wait(10_000, |s| {
        s.standby == "stopped" && s.failures == 3 && s.warning
    });
    let took = super::now_ms() - started;
    run.check(
        ok,
        &format!("three failures in a row stop the restarts and raise the warning ({took} ms)"),
    );
    if !ok {
        println!("  last status: {s:?}");
    }
    let log = run.log_text();
    run.check(
        log.contains("replaced in 1000 ms") && log.contains("no more restarts"),
        "the back-off was logged (1000 ms, then stop)",
    );
    run.control("mute-once");
    post_hotkey(hwnd, 1);
    let (ok, s) = run.wait(25_000, |s| {
        s.captures == 5 && s.standby == "ready" && s.failures == 0 && !s.warning
    });
    run.check(ok, "after a stop, the next hotkey retries; a child silent for 15 s is replaced and the waiting capture is taken");
    if !ok {
        println!("  last status: {s:?}");
    }
    run.check(
        run.log_text().contains("did not say ready within 15 s"),
        "the ready timeout was logged",
    );
    if let Some(s) = &s {
        pid = s.standby_pid;
        children.extend(open(pid));
    }

    let mut captures = 5u64;
    // 4b. Each new case of the second round, acted out by the fake child.
    let cases: [(&str, &str); 3] = [
        (
            "grandchild",
            "a child whose grandchild holds its output open is still replaced when it exits",
        ),
        (
            "no-newline",
            "a last done line without a newline is still read",
        ),
        ("done:opened-in-editor", "done with opened-in-editor"),
    ];
    for (word, what) in cases {
        run.control(word);
        let old = pid;
        post_hotkey(hwnd, 1);
        let want = captures + 1;
        let (ok, s) = run.wait(5_000, |s| {
            s.captures == want && s.standby == "ready" && s.standby_pid != old
        });
        run.check(ok, what);
        if ok {
            captures = want;
        } else {
            println!("  last status: {s:?}");
        }
        if let Some(s) = &s {
            pid = s.standby_pid;
            children.extend(open(pid));
        }
    }
    run.control("done:pinned");
    post_hotkey(hwnd, 1);
    let want = captures + 1;
    let (ok, s) = run.wait(5_000, |s| s.captures == want && s.standby == "ready");
    if ok {
        captures = want;
    }
    if let Some(s) = &s {
        pid = s.standby_pid;
        children.extend(open(pid));
    }
    std::thread::sleep(Duration::from_millis(500));
    let roles = std::fs::read_to_string(run.dir.join("roles.txt")).unwrap_or_default();
    run.check(
        roles.lines().any(|line| {
            matches!(line.split_whitespace().collect::<Vec<_>>().as_slice(),
                ["ui", "--open", id, "--instance", name] if id.starts_with("fake-") && *name == run.instance)
        }) && roles.lines().any(|l| l.starts_with("pin --add fake-")),
        &format!("the editor and pin roles were started with their arguments: {:?}", roles.lines().collect::<Vec<_>>()),
    );
    run.check(
        run.log_text().contains("role: started ui --open"),
        "the role start was logged",
    );

    // Linger: the capture is over at done; the next key goes to the new child at once.
    run.control("linger");
    post_hotkey(hwnd, 1);
    let want = captures + 1;
    let (ok, s) = run.wait(3_000, |s| s.captures == want && s.standby == "ready");
    run.check(
        ok,
        "after done the next standby child is ready while the old one lingers",
    );
    if let Some(s) = &s {
        pid = s.standby_pid;
        children.extend(open(pid));
    }
    post_hotkey(hwnd, 2);
    let want2 = want + 1;
    let (ok2, s) = run.wait(3_000, |s| s.captures == want2 && s.standby == "ready");
    run.check(ok2, "a hotkey during the linger is taken by the new child");
    captures = want2;
    if let Some(s) = &s {
        pid = s.standby_pid;
        children.extend(open(pid));
    }
    let until = super::now_ms() + 12_000;
    while super::now_ms() < until && !run.log_text().contains("its time is up; killed") {
        std::thread::sleep(Duration::from_millis(200));
    }
    run.check(
        run.log_text()
            .contains("its capture is over and its time is up; killed"),
        "a child still alive 10 s after done was killed",
    );

    // No visible within 5 s: killed, replaced, warned; the next capture clears the warning.
    run.control("no-visible");
    let old = pid;
    post_hotkey(hwnd, 1);
    let (ok, s) = run.wait(9_000, |s| {
        s.warning && s.standby == "ready" && s.standby_pid != old && s.failures == 1
    });
    run.check(
        ok,
        "a child with no visible in 5 s was killed and replaced, and the tray warns",
    );
    if !ok {
        println!("  last status: {s:?}");
    }
    run.check(
        run.log_text().contains("no visible) within 5 s"),
        "the missing visible was logged",
    );
    post_hotkey(hwnd, 1);
    let want = captures + 1;
    let (ok, s) = run.wait(5_000, |s| {
        s.captures == want && !s.warning && s.failures == 0 && s.standby == "ready"
    });
    run.check(
        ok,
        "the next capture clears the warning and the failure count",
    );
    if let Some(s) = &s {
        pid = s.standby_pid;
        children.extend(open(pid));
    }

    if menu {
        let shown = super::single::send(hwnd, &crate::args::Request::Menu);
        // A request while the menu's own loop holds the resident is queued and served.
        std::thread::sleep(Duration::from_millis(80));
        run.check(
            run.status().is_some(),
            "a --status sent while the menu is open is answered",
        );
        std::thread::sleep(Duration::from_millis(800));
        let log = run.log_text();
        let line = log
            .lines()
            .rev()
            .find(|l| l.contains("menu: shown for"))
            .unwrap_or("")
            .to_string();
        run.check(
            shown && !line.is_empty(),
            &format!("the tray menu opened and closed: {}", line.trim()),
        );
    }

    // 5. Idle.
    let (ok, s) = run.wait(5_000, |s| s.standby == "ready");
    if !ok {
        run.check(false, "ready for the idle measurement");
        return children;
    }
    let s = s.unwrap_or_default();
    let (Some(rh), Some(ch)) = (open(s.pid), open(s.standby_pid)) else {
        run.check(false, "opened both processes for the idle measurement");
        return children;
    };
    println!(
        "idle: measuring 60 s (resident pid {}, standby pid {})",
        s.pid, s.standby_pid
    );
    let before = (super::cpu_100ns(rh.raw()), super::cpu_100ns(ch.raw()));
    std::thread::sleep(Duration::from_secs(60));
    let after = (super::cpu_100ns(rh.raw()), super::cpu_100ns(ch.raw()));
    let (rm, cm) = (super::memory(rh.raw()), super::memory(ch.raw()));
    let ms = |a: Option<u64>, b: Option<u64>| match (a, b) {
        (Some(a), Some(b)) => Some((b.saturating_sub(a)) as f64 / 10_000.0),
        _ => None,
    };
    let r_cpu = ms(before.0, after.0);
    let c_cpu = ms(before.1, after.1);
    println!(
        "IDLE resident: cpu {:?} ms over 60 s, private {} bytes ({:.2} MiB), working set {} bytes ({:.2} MiB)",
        r_cpu,
        rm.0,
        rm.0 as f64 / 1_048_576.0,
        rm.1,
        rm.1 as f64 / 1_048_576.0
    );
    println!(
        "IDLE standby child (fake): cpu {:?} ms over 60 s, private {} bytes ({:.2} MiB), working set {} bytes ({:.2} MiB)",
        c_cpu,
        cm.0,
        cm.0 as f64 / 1_048_576.0,
        cm.1,
        cm.1 as f64 / 1_048_576.0
    );
    run.check(
        r_cpu == Some(0.0),
        "the idle resident used 0 ms of processor time in 60 s",
    );
    run.check(
        c_cpu == Some(0.0),
        "the idle standby child used 0 ms of processor time in 60 s",
    );
    let (_, s) = run.wait(2_000, |_| true);
    if let Some(s) = s {
        run.check(
            s.standby_pid == pid || pid == 0,
            "the same standby child stayed through the idle minute",
        );
    }
    children.push(ch);
    children
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logged_times_are_read_from_the_visible_lines_only() {
        let log = "2026-12-04 10:00:00.000  capture visible: mode=select pixels_ms=3 visible_ms=34\r\n\
                   2026-12-04 10:00:00.000  capture done: id=x outcome=copied\r\n";
        assert_eq!(logged_times(log), vec![(3, 34)]);
        assert!(logged_times("").is_empty());
    }
}
