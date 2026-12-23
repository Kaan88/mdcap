//! Running the checked Setup, and what its exit code means.

use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use mdshared_app::update::Version;

/// How a Setup run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// Inno Setup's exit code; 0 is success.
    Code(i32),
    /// It was not run. Holds a sentence why.
    NotRun(String),
    /// It was still running after the time it is given. It is left alone.
    StillRunning,
}

/// What became of an installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub version: Version,
    pub ended: Ended,
}

impl Outcome {
    /// Three lines at most, for the updater's folder.
    pub fn to_text(&self) -> String {
        let ended = match &self.ended {
            Ended::Code(code) => format!("code {code}"),
            Ended::NotRun(why) => format!("not-run {}", why.replace(char::is_control, " ")),
            Ended::StillRunning => "still-running".into(),
        };
        format!("{}\n{ended}\n", self.version)
    }

    /// The reverse; `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let version = Version::parse(lines.next()?).ok()?;
        let ended = match lines.next()? {
            "still-running" => {
                return Some(Self {
                    version,
                    ended: Ended::StillRunning,
                });
            }
            other => other.split_once(' '),
        };
        let ended = match ended {
            Some(("code", code)) => Ended::Code(code.parse().ok()?),
            Some(("not-run", why)) => Ended::NotRun(why.into()),
            _ => return None,
        };
        Some(Self { version, ended })
    }

    /// Whether the new version is in place.
    pub fn installed(&self) -> bool {
        self.ended == Ended::Code(0)
    }

    /// Why it is not, in one or two sentences; `None` when it is.
    pub fn why(&self) -> Option<String> {
        Some(match &self.ended {
            Ended::Code(0) => return None,
            // `PrepareToInstall` in packaging/windows/mdcap.iss: mdcap did not end.
            Ended::Code(7) => "mdcap was busy. Finish the capture or recording, close \
                               every other mdcap window, then try again."
                .into(),
            Ended::Code(8) => "Windows has to be restarted first. Then try again.".into(),
            Ended::Code(1) => "Setup could not start.".into(),
            Ended::Code(2) => "Setup was cancelled.".into(),
            // 5 too: a silent Setup that cannot replace a file answers its own question with
            // "Abort". One of the two programs may be the new one already.
            Ended::Code(3..=5) => "Setup stopped before it was done, so mdcap may be only partly \
                                   updated. Try again to repair it. Setup's log is in the \
                                   temporary folder."
                .into(),
            Ended::Code(code) => format!("Setup ended with code {code}."),
            Ended::NotRun(why) => why.clone(),
            Ended::StillRunning => "Setup is still running. mdcap did not wait for it.".into(),
        })
    }
}

/// Run a Setup and wait for it, for at most `limit`. It is never ended from here: a Setup
/// stopped halfway leaves half an installation.
pub fn run(path: &Path, arguments: &[String], limit: Duration) -> Ended {
    let mut command = Command::new(path);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = path.parent() {
        command.current_dir(dir);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return Ended::NotRun(format!("Setup could not be started: {error}.")),
    };
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ended::Code(status.code().unwrap_or(-1)),
            Ok(None) if Instant::now() >= until => return Ended::StillRunning,
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(error) => return Ended::NotRun(format!("Setup could not be watched: {error}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(ended: Ended) -> Outcome {
        Outcome {
            version: Version::parse("0.5.1").unwrap(),
            ended,
        }
    }

    #[test]
    fn an_outcome_survives_its_file() {
        for ended in [
            Ended::Code(0),
            Ended::Code(-1073741510),
            Ended::NotRun("The file is gone.".into()),
            Ended::StillRunning,
        ] {
            let outcome = outcome(ended);
            assert_eq!(Outcome::parse(&outcome.to_text()), Some(outcome));
        }
        let lines = outcome(Ended::NotRun("a\r\nb".into())).to_text();
        assert_eq!(lines.lines().count(), 2);
        for bad in [
            "",
            "0.5.1",
            "x\ncode 0",
            "0.5.1\ncode x",
            "0.5.1\nwell done",
            "0.5.1\nfine",
        ] {
            assert_eq!(Outcome::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_code_0_is_an_installation_and_every_other_end_says_why() {
        assert!(outcome(Ended::Code(0)).installed());
        assert_eq!(outcome(Ended::Code(0)).why(), None);
        for code in [1, 2, 3, 4, 5, 6, 7, 8, 100, -1] {
            let outcome = outcome(Ended::Code(code));
            assert!(!outcome.installed());
            assert!(outcome.why().unwrap().ends_with('.'));
        }
        let busy = outcome(Ended::Code(7)).why().unwrap();
        assert!(busy.contains("Finish the capture") && busy.contains("every other mdcap window"));
        for code in [3, 4, 5] {
            let halfway = outcome(Ended::Code(code)).why().unwrap();
            assert!(halfway.contains("partly updated") && halfway.contains("Try again"));
        }
    }

    /// The installer's busy answer is the one the text for 7 is about.
    #[test]
    fn setup_refuses_a_busy_mdcap_while_preparing() {
        let iss = include_str!("../../../packaging/windows/mdcap.iss");
        assert!(iss.contains("function PrepareToInstall"));
        assert!(iss.contains("Result := StopMdcap(False);"));
        assert!(iss.contains("Result := BusyMessage;"));
    }

    #[cfg(unix)]
    #[test]
    fn a_run_is_waited_for_and_never_ended() {
        let run = |script: &str, ms| {
            run(
                Path::new("/bin/sh"),
                &["-c".into(), script.into()],
                Duration::from_millis(ms),
            )
        };
        assert_eq!(run("exit 0", 10_000), Ended::Code(0));
        assert_eq!(run("exit 7", 10_000), Ended::Code(7));
        assert_eq!(run("sleep 1", 1), Ended::StillRunning);
    }

    #[cfg(windows)]
    #[test]
    fn a_run_is_waited_for_and_never_ended() {
        let system = std::env::var_os("SystemRoot").unwrap();
        let cmd = Path::new(&system).join("System32").join("cmd.exe");
        let run = |line: &[&str], ms| {
            let line = line
                .iter()
                .map(|part| (*part).to_owned())
                .collect::<Vec<_>>();
            run(&cmd, &line, Duration::from_millis(ms))
        };
        assert_eq!(run(&["/c", "exit", "0"], 30_000), Ended::Code(0));
        assert_eq!(run(&["/c", "exit", "7"], 30_000), Ended::Code(7));
    }

    #[test]
    fn a_setup_that_is_gone_is_reported() {
        let ended = run(Path::new("no-such-setup.exe"), &[], Duration::from_secs(1));
        assert!(matches!(ended, Ended::NotRun(_)));
    }
}
