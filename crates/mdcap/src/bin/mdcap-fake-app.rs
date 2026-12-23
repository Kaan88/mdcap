//! A stand-in for `mdcap-app.exe shot --standby`, for the resident's tests and `--selftest`.
//!
//! It speaks the standby protocol of `mdcap-proto`: prints `ready`, waits for one line, and on
//! `shot` prints `visible` (with `pixels_ms` the time from the key to the line's arrival, and
//! `visible_ms` 30 ms later) and then `done`, and exits with code 0. On `quit` or the end of its
//! input it exits with 0; on a line it cannot read, with the protocol's code.
//!
//! The file named by `MDCAP_FAKE_CONTROL` changes that for tests. Read at start: `fail` exits
//! with code 9 at once without saying ready; `mute-once` empties the file (so only this child is
//! affected) and never says ready. Read (and emptied) when a `shot` arrives:
//!
//! - `no-visible`: never says `visible` (sleeps a minute);
//! - `linger`: after `done`, stays alive a minute (as if fading its notice pill);
//! - `grandchild`: starts a grandchild that inherits standard output and sleeps 20 s, then
//!   captures normally and exits, so the pipe stays open after this process has gone;
//! - `no-newline`: writes the `done` line without its newline, then exits;
//! - `done:<outcome>`: reports that outcome (`opened-in-editor`, `pinned`) in `done`.
//!
//! The long-lived roles are accepted too: `ui --open <id>` and `pin --add <id>` append their
//! arguments as one line to the file named by `MDCAP_FAKE_ROLES` and exit with 0. So do the
//! library roles `recover-recordings` and `clean`, to the file named by
//! `MDCAP_FAKE_LIBRARY_ROLES` and only when it is set; `clean` also prints a line. `sleep <s>`
//! sleeps (the grandchild).

use std::io::{BufRead, Write};
use std::time::Duration;

use mdcap_proto::{FromChild, Outcome, ToChild, exit};

fn qpc() -> (i64, i64) {
    #[cfg(windows)]
    {
        use windows::Win32::System::Performance::{
            QueryPerformanceCounter, QueryPerformanceFrequency,
        };
        let (mut now, mut freq) = (0i64, 0i64);
        // SAFETY: two i64 we own.
        unsafe {
            let _ = QueryPerformanceCounter(&mut now);
            let _ = QueryPerformanceFrequency(&mut freq);
        }
        (now, freq.max(1))
    }
    #[cfg(not(windows))]
    {
        (0, 1)
    }
}

fn say(out: &mut impl Write, message: FromChild) {
    let _ = out.write_all(message.encode().as_bytes());
    let _ = out.flush();
}

/// The shot-time control word, read once and emptied so only this capture is affected.
fn shot_control() -> String {
    let Some(control) = std::env::var_os("MDCAP_FAKE_CONTROL") else {
        return String::new();
    };
    let text = std::fs::read_to_string(&control).unwrap_or_default();
    let word = text.trim().to_string();
    if word == "fail" || word == "mute-once" || word.is_empty() {
        return String::new();
    }
    let _ = std::fs::write(&control, "");
    word
}

fn is_ui_role(words: &[&str]) -> bool {
    let ["ui", options @ ..] = words else {
        return false;
    };
    let mut seen = Vec::new();
    for pair in options.chunks(2) {
        let [name, value] = pair else { return false };
        if seen.contains(name) || value.is_empty() {
            return false;
        }
        match *name {
            "--open" | "--library" => {}
            "--instance" if mdcap::args::valid_instance(value) => {}
            _ => return false,
        }
        seen.push(*name);
    }
    true
}

/// Append a role's arguments as one line to the file a test named in `variable`.
fn record_role(variable: &str, args: &[String]) -> bool {
    let Some(roles) = std::env::var_os(variable) else {
        return false;
    };
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(roles)
        .expect("roles file");
    let _ = writeln!(f, "{}", args.join(" "));
    true
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        role if is_ui_role(role) || matches!(role, ["pin", "--add", _, ..]) => {
            record_role("MDCAP_FAKE_ROLES", &args);
            std::process::exit(exit::OK);
        }
        [
            role @ (mdcap_proto::args::RECOVER_RECORDINGS | mdcap_proto::args::CLEAN),
            ..,
        ] if record_role("MDCAP_FAKE_LIBRARY_ROLES", &args) => {
            if *role == mdcap_proto::args::CLEAN {
                println!("Library cleanup (fake)");
            }
            std::process::exit(exit::OK);
        }
        ["sleep", secs] => {
            std::thread::sleep(Duration::from_secs(secs.parse().unwrap_or(1)));
            std::process::exit(exit::OK);
        }
        _ => {}
    }
    let valid = match (
        std::env::var_os("MDCAP_FAKE_LIBRARY"),
        std::env::var_os("MDCAP_FAKE_INSTANCE"),
    ) {
        (None, None) => words == [mdcap_proto::args::SHOT, mdcap_proto::args::STANDBY],
        (Some(library), Some(instance)) => match words.as_slice() {
            [
                mdcap_proto::args::SHOT,
                mdcap_proto::args::STANDBY,
                "--library",
                lib,
                "--folder",
                folder,
                "--recorder-instance",
                name,
                "--no-clipboard",
            ] => {
                let library = std::path::Path::new(&library);
                std::path::Path::new(lib) == library
                    && std::path::Path::new(folder) == library.join("exports")
                    && std::ffi::OsStr::new(name) == instance
            }
            _ => false,
        },
        _ => false,
    };
    if !valid {
        eprintln!("fake standby arguments do not match the expected resident launch");
        std::process::exit(exit::BAD_ARGUMENTS);
    }
    if let Some(control) = std::env::var_os("MDCAP_FAKE_CONTROL") {
        let text = std::fs::read_to_string(&control).unwrap_or_default();
        match text.trim() {
            "fail" => std::process::exit(9),
            "mute-once" => {
                let _ = std::fs::write(&control, "");
                std::thread::sleep(Duration::from_secs(60));
                std::process::exit(8);
            }
            _ => {}
        }
    }
    let mut out = std::io::stdout().lock();
    say(&mut out, FromChild::Ready);
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).unwrap_or(0) == 0 {
        std::process::exit(exit::OK);
    }
    match ToChild::decode(&line) {
        Ok(ToChild::Quit | ToChild::Cancel) => std::process::exit(exit::OK),
        Ok(ToChild::Shot { hotkey_qpc, .. }) => {
            let (now, freq) = qpc();
            let control = shot_control();
            if control == "no-visible" {
                std::thread::sleep(Duration::from_secs(60));
                std::process::exit(exit::OK);
            }
            if control == "grandchild" {
                let me = std::env::current_exe().expect("exe");
                // Inherits standard output (and input), so the pipe outlives this process.
                let _ = std::process::Command::new(me).args(["sleep", "20"]).spawn();
            }
            let outcome = match control.strip_prefix("done:") {
                Some(word) => Outcome::parse(word).unwrap_or(Outcome::Copied),
                None => Outcome::Copied,
            };
            let ms = |t: i64| {
                ((t - hotkey_qpc as i64).max(0) as f64 * 1000.0 / freq as f64).round() as u32
            };
            let pixels_ms = ms(now);
            std::thread::sleep(Duration::from_millis(30));
            let visible_ms = ms(qpc().0);
            say(
                &mut out,
                FromChild::Visible {
                    pixels_ms,
                    visible_ms,
                },
            );
            std::thread::sleep(Duration::from_millis(30));
            let done = FromChild::Done {
                id: format!("fake-{}", std::process::id()),
                outcome,
            };
            if control == "no-newline" {
                let line = done.encode();
                let _ = out.write_all(line.trim_end_matches('\n').as_bytes());
                let _ = out.flush();
            } else {
                say(&mut out, done);
            }
            if control == "linger" {
                std::thread::sleep(Duration::from_secs(60));
            }
            std::process::exit(exit::OK);
        }
        Err(_) => std::process::exit(exit::PROTOCOL),
    }
}

#[cfg(test)]
mod tests {
    use super::is_ui_role;

    #[test]
    fn fake_editor_accepts_the_named_resident_launcher_arguments() {
        assert!(is_ui_role(&["ui"]));
        assert!(is_ui_role(&[
            "ui",
            "--open",
            "fake-1",
            "--instance",
            "selftest-7"
        ]));
        assert!(is_ui_role(&[
            "ui",
            "--library",
            "test library",
            "--instance",
            "selftest-7"
        ]));
        assert!(!is_ui_role(&["ui", "--instance"]));
        assert!(!is_ui_role(&["ui", "--instance", "a", "--instance", "b"]));
    }
}
