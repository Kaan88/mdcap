//! The state file `--status` asks the running resident to write, and reading it back.
//!
//! One `name=value` a line, so a test or a person can read it:
//!
//! ```text
//! pid=4242
//! paused=no
//! warning=no
//! row=Ctrl+Alt+F10 = select<TAB>registered
//! standby=ready
//! standby_pid=4300
//! failures=0
//! captures=3
//! private_bytes=2600960
//! working_set=9510912
//! cpu_ms=15.625
//! ```
//!
//! `helpers=` with process ids after commas is there while the cleaner or the update check runs.
//! A `row=` line repeats for each row of the table, in order. Values cannot hold a line break
//! (they are replaced by spaces when written).
//!
//! Deliberately not here: measuring memory and processor time, and writing the file.

/// The resident's state at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// The resident's process id.
    pub pid: u32,
    /// Whether "Pause hotkeys" is on.
    pub paused: bool,
    /// Whether the tray shows the warning.
    pub warning: bool,
    /// Each row in the table's text form, with its registration state.
    pub rows: Vec<(String, String)>,
    /// The standby child's phase in one word.
    pub standby: String,
    /// The current child's process id, 0 when there is none.
    pub standby_pid: u32,
    /// The other processes that a quit ends at once: the cleaner and the update check. Setup
    /// asks, so that it does not take them for work that is in its way.
    pub helpers: Vec<u32>,
    /// Failures in a row.
    pub failures: u32,
    /// Finished captures.
    pub captures: u64,
    /// The resident's private bytes.
    pub private_bytes: u64,
    /// The resident's working set in bytes.
    pub working_set: u64,
    /// The resident's processor time (kernel plus user) in milliseconds.
    pub cpu_ms: f64,
}

/// One value with line breaks and tabs made into spaces.
fn flat(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect()
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

impl Status {
    /// The file's text.
    pub fn to_text(&self) -> String {
        let mut t = format!(
            "pid={}\npaused={}\nwarning={}\n",
            self.pid,
            yes(self.paused),
            yes(self.warning)
        );
        if !self.helpers.is_empty() {
            let pids: Vec<_> = self.helpers.iter().map(u32::to_string).collect();
            t.push_str(&format!("helpers={}\n", pids.join(",")));
        }
        for (row, state) in &self.rows {
            t.push_str(&format!(
                "row={}\t{}\n",
                flat(&row.replace('\t', " ")),
                flat(state)
            ));
        }
        t.push_str(&format!(
            "standby={}\nstandby_pid={}\nfailures={}\ncaptures={}\nprivate_bytes={}\nworking_set={}\ncpu_ms={:.3}\n",
            flat(&self.standby),
            self.standby_pid,
            self.failures,
            self.captures,
            self.private_bytes,
            self.working_set,
            self.cpu_ms
        ));
        t
    }

    /// Read a file written by [`Status::to_text`]. Unknown names are skipped, so a newer
    /// resident's file still reads; a value that is not a number reads as zero.
    pub fn parse(text: &str) -> Status {
        let mut s = Status::default();
        for line in text.lines() {
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            match name {
                "pid" => s.pid = value.parse().unwrap_or(0),
                "paused" => s.paused = value == "yes",
                "warning" => s.warning = value == "yes",
                "row" => {
                    let (row, state) = value.split_once('\t').unwrap_or((value, ""));
                    s.rows.push((String::from(row), String::from(state)));
                }
                "standby" => s.standby = String::from(value),
                "standby_pid" => s.standby_pid = value.parse().unwrap_or(0),
                "helpers" => s.helpers = value.split(',').flat_map(str::parse).collect(),
                "failures" => s.failures = value.parse().unwrap_or(0),
                "captures" => s.captures = value.parse().unwrap_or(0),
                "private_bytes" => s.private_bytes = value.parse().unwrap_or(0),
                "working_set" => s.working_set = value.parse().unwrap_or(0),
                "cpu_ms" => s.cpu_ms = value.parse().unwrap_or(0.0),
                _ => {}
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_reads_back_to_itself() {
        let s = Status {
            pid: 1,
            paused: true,
            warning: false,
            rows: vec![
                (
                    String::from("Ctrl+Alt+F10 = select"),
                    String::from("registered"),
                ),
                (
                    String::from("Ctrl+Alt+F11 = window"),
                    String::from("refused: x = y"),
                ),
            ],
            standby: String::from("ready"),
            standby_pid: 77,
            helpers: vec![78, 79],
            failures: 2,
            captures: 9,
            private_bytes: 2_600_960,
            working_set: 9_000_000,
            cpu_ms: 15.625,
        };
        assert_eq!(Status::parse(&s.to_text()), s);
    }

    #[test]
    fn line_breaks_in_values_cannot_make_new_lines_and_junk_is_skipped() {
        let s = Status {
            standby: String::from("a\nwarning=yes"),
            ..Status::default()
        };
        let back = Status::parse(&s.to_text());
        assert!(!back.warning);
        let junk = Status::parse("nonsense\npid=x\nfuture=1\n");
        assert_eq!(junk, Status::default());
    }
}
