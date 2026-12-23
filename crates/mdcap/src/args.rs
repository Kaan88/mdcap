//! The command line of `mdcap.exe`, and the requests one instance sends to the running one.
//!
//! ```text
//! mdcap.exe [options]            run the resident; if one runs already, it shows its menu
//! mdcap.exe --quit               ask the running resident to quit when idle
//! mdcap.exe --quit --wait        setup: wait for this user's mdcap processes to exit
//! mdcap.exe --capture <mode>     ask it to capture (`select`, `window`, `display`, `delay:5` ...)
//! mdcap.exe --status <file>      ask it to write its state to <file>
//! mdcap.exe --takeover           take the Windows screenshot keys (registry, see takeover.rs)
//! mdcap.exe --restore            give them back
//! mdcap.exe --selftest           run the self test with the fake capture child
//!
//! options:
//!   --keys <file>      override the key table from settings.txt
//!   --app <file>       the capture child instead of mdcap-app.exe beside mdcap.exe
//!   --log <file>       the log instead of %LOCALAPPDATA%\mdcap\log\resident.log
//!   --instance <name>  a separate resident (its own mutex and window), for tests
//!   --library <dir>   library for a named resident; required when starting one
//! ```
//!
//! A request travels to the running instance as the text of a `WM_COPYDATA` message
//! ([`Request::encode`] and [`Request::decode`]).
//!
//! Deliberately not here: finding the running instance, sending the message, and the paths'
//! defaults (the system edge reads the environment).

use mdcap_model::keytable::Mode;

/// The options every form of the command line may carry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// `--keys`: the key table file.
    pub keys: Option<String>,
    /// `--app`: the capture child's executable.
    pub app: Option<String>,
    /// `--log`: the log file.
    pub log: Option<String>,
    /// `--instance`: a name that keeps a test resident apart from the real one.
    pub instance: Option<String>,
    /// `--library`: an explicit capture and recovery library for a named test instance.
    pub library: Option<String>,
    /// `--wait`: use the setup shutdown and process check.
    pub wait: bool,
    /// `--setup-exe`: only acknowledge restart for this installed resident.
    pub setup_exe: Option<String>,
    /// `--setup-gate`: Uninstall's process ID and exclusive launch-gate handle.
    pub setup_gate: Option<(u32, usize)>,
}

/// What the command line asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Run the resident (or, if one runs, show its menu).
    Run,
    /// Send a request to the running resident.
    Send(Request),
    /// Apply the key takeover.
    Takeover,
    /// Undo the key takeover.
    Restore,
    /// Store the startup choice selected by the installer.
    ConfigureStartup(bool),
    /// Run the self test.
    Selftest,
}

/// A request to the running resident.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Show the tray menu (a second plain start).
    Menu,
    /// Quit.
    Quit,
    /// Capture in this mode, with the row default after-capture choice.
    Capture(Mode),
    /// Write the state to this file.
    Status(String),
    /// A recording is safe in the library but its copy to the Videos folder waits for space.
    CompletionLowSpace,
    /// A recording is safe in the library but something in its completion failed.
    CompletionFailed,
    /// A recording is safe in the library; its folder is on a network share, which gets no
    /// copies.
    CompletionNetworkFolder,
    /// Let this process (a just-started editor) come to the front. The resident holds that
    /// right after the stop hotkey; the completion process that starts the editor does not.
    Foreground(u32),
    /// Ask whether an automatic editor may open without interrupting capture.
    EditorReady(u32),
    /// Check capture admission immediately before a UI window is shown or activated.
    EditorAdmission,
    /// Read the actual Windows registration result for one configured key.
    HotkeyStatus(String),
}

/// The resident's answers to the requests the app executable sends it.
///
/// Zero is what a window that does not know a request answers, so it never means "go ahead".
pub mod reply {
    /// Done, or permitted.
    pub const YES: usize = 1;
    /// A capture or recording is in the way; ask again, or wait for the signal.
    pub const BUSY: usize = 2;
    /// The sender is a different build from this resident.
    pub const VERSION_MISMATCH: usize = 3;
    /// Permitted, during the countdown to a delayed capture: a window that comes up now is in
    /// the picture. Only [`Request::EditorAdmission`](super::Request::EditorAdmission) has it.
    pub const COUNTING: usize = 4;
}

/// What a request's text turned out to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decoded {
    /// A request of this build.
    Request(Request),
    /// A request the app executable of another build sent.
    VersionMismatch,
    /// Not a request.
    Unknown,
}

impl Request {
    /// The request as the text of the message: `menu`, `quit-idle`, `capture\t<mode>`,
    /// `status\t<path>`, and the two completion notices.
    ///
    /// The requests the app executable sends (`foreground`, `editor-ready`, `editor-admission`)
    /// end with the build's version token. The ones a second `mdcap.exe` sends stay unversioned,
    /// so an installer's new copy can still ask an old resident to quit.
    pub fn encode(&self) -> String {
        let version = mdcap_proto::VERSION;
        match self {
            Request::Menu => String::from("menu"),
            Request::Quit => String::from("quit-idle"),
            Request::Capture(mode) => format!("capture\t{}", mode.to_text()),
            Request::Status(path) => format!("status\t{path}"),
            Request::CompletionLowSpace => String::from("completion-low-space"),
            Request::CompletionFailed => String::from("completion-failed"),
            Request::CompletionNetworkFolder => String::from("completion-network-folder"),
            Request::Foreground(pid) => format!("foreground\t{pid}\t{version}"),
            Request::EditorReady(pid) => format!("editor-ready\t{pid}\t{version}"),
            Request::EditorAdmission => format!("editor-admission\t{version}"),
            Request::HotkeyStatus(row) => format!("hotkey-status\t{row}\t{version}"),
        }
    }

    /// Read a request's text; `None` for anything else, a request of another build included.
    pub fn decode(text: &str) -> Option<Request> {
        match Request::decode_checked(text) {
            Decoded::Request(request) => Some(request),
            Decoded::VersionMismatch | Decoded::Unknown => None,
        }
    }

    /// Read a request's text, telling a request of another build from nonsense.
    pub fn decode_checked(text: &str) -> Decoded {
        let (word, rest) = match text.split_once('\t') {
            Some((w, r)) => (w, Some(r)),
            None => (text, None),
        };
        // An app request: its fields, then the version token. Earlier builds sent no token.
        let versioned = |fields: usize, read: &dyn Fn(&[&str]) -> Option<Request>| {
            let parts: Vec<&str> = rest.map(|r| r.split('\t').collect()).unwrap_or_default();
            if parts.len() != fields + 1 || parts[fields] != mdcap_proto::VERSION {
                return Decoded::VersionMismatch;
            }
            read(&parts[..fields]).map_or(Decoded::Unknown, Decoded::Request)
        };
        let pid = |text: &str| text.parse().ok().filter(|&pid: &u32| pid != 0);
        let request = match (word, rest) {
            ("menu", None) => Some(Request::Menu),
            // Binaries built before safe shutdown used "quit", which could kill a capture.
            ("quit-idle", None) => Some(Request::Quit),
            ("capture", Some(mode)) => Mode::parse_available(mode).ok().map(Request::Capture),
            ("status", Some(path)) if !path.is_empty() => Some(Request::Status(String::from(path))),
            ("completion-low-space", None) => Some(Request::CompletionLowSpace),
            ("completion-failed", None) => Some(Request::CompletionFailed),
            ("completion-network-folder", None) => Some(Request::CompletionNetworkFolder),
            ("hotkey-status", _) => {
                return versioned(1, &|f| Some(Request::HotkeyStatus(f[0].into())));
            }
            ("editor-admission", _) => return versioned(0, &|_| Some(Request::EditorAdmission)),
            ("editor-ready", _) => {
                return versioned(1, &|f| pid(f[0]).map(Request::EditorReady));
            }
            ("foreground", _) => return versioned(1, &|f| pid(f[0]).map(Request::Foreground)),
            _ => None,
        };
        request.map_or(Decoded::Unknown, Decoded::Request)
    }
}

/// A test instance name accepted by the resident, recorder and completion helper.
pub fn valid_instance(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Read the arguments after the program's name.
///
/// Each option takes the next argument as its value. Two commands at once, a missing value, an
/// unknown argument or a mode the key table cannot read are errors with a plain reason.
pub fn parse<I, S>(args: I) -> Result<(Command, Options), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args.into_iter().map(|a| String::from(a.as_ref())).collect();
    let mut options = Options::default();
    let mut command: Option<Command> = None;
    let mut i = 0;
    let set = |command: &mut Option<Command>, c: Command| -> Result<(), String> {
        if command.is_some() {
            return Err(String::from("only one command can be given"));
        }
        *command = Some(c);
        Ok(())
    };
    while i < args.len() {
        let arg = args[i].as_str();
        let mut value = |name: &str| -> Result<String, String> {
            i += 1;
            args.get(i)
                .filter(|v| !v.is_empty())
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match arg {
            "--keys" => options.keys = Some(value("--keys")?),
            "--app" => options.app = Some(value("--app")?),
            "--log" => options.log = Some(value("--log")?),
            "--library" => options.library = Some(value("--library")?),
            "--instance" => {
                let name = value("--instance")?;
                if !valid_instance(&name) {
                    return Err(String::from(
                        "--instance takes letters, digits, '-' and '_' only",
                    ));
                }
                options.instance = Some(name);
            }
            "--quit" => set(&mut command, Command::Send(Request::Quit))?,
            "--wait" => options.wait = true,
            "--setup-exe" => options.setup_exe = Some(value("--setup-exe")?),
            "--setup-gate" => {
                let spec = value("--setup-gate")?;
                options.setup_gate = spec.split_once(':').and_then(|(pid, handle)| {
                    let pid = pid.parse().ok()?;
                    let handle = handle.parse().ok()?;
                    (pid != 0 && handle != 0).then_some((pid, handle))
                });
                if options.setup_gate.is_none() {
                    return Err(
                        "--setup-gate needs a process ID and handle separated by ':'".into(),
                    );
                }
            }
            "--capture" => {
                let mode = value("--capture")?;
                let mode = Mode::parse_available(&mode)?;
                set(&mut command, Command::Send(Request::Capture(mode)))?;
            }
            "--status" => {
                let path = value("--status")?;
                set(&mut command, Command::Send(Request::Status(path)))?;
            }
            "--takeover" => set(&mut command, Command::Takeover)?,
            "--restore" => set(&mut command, Command::Restore)?,
            "--configure-startup" => {
                let enabled = match value("--configure-startup")?.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Err("--configure-startup takes on or off".into()),
                };
                set(&mut command, Command::ConfigureStartup(enabled))?;
            }
            "--selftest" => set(&mut command, Command::Selftest)?,
            other => return Err(format!("unknown argument \"{other}\"")),
        }
        i += 1;
    }
    if matches!(command, Some(Command::ConfigureStartup(_))) && options.instance.is_some() {
        return Err("--configure-startup requires the default instance".into());
    }
    if options.library.is_some() && options.instance.is_none() {
        return Err("--library requires an isolated --instance".into());
    }
    if command.is_none() && options.instance.is_some() && options.library.is_none() {
        return Err("Starting an isolated --instance requires --library".into());
    }
    if options.wait && (command != Some(Command::Send(Request::Quit)) || options.instance.is_some())
    {
        return Err("--wait requires --quit on the default instance".into());
    }
    if options.setup_exe.is_some() && !options.wait {
        return Err("--setup-exe requires --quit --wait".into());
    }
    if options.setup_gate.is_some() && command != Some(Command::Restore) {
        return Err("--setup-gate is only for --restore".into());
    }
    Ok((command.unwrap_or(Command::Run), options))
}

/// The names that keep one resident apart from another: the mutex and the window title.
pub fn names(instance: Option<&str>) -> (String, String) {
    match instance {
        None => (
            String::from("Local\\mdcap-resident"),
            String::from("mdcap resident"),
        ),
        Some(i) => (
            format!("Local\\mdcap-resident-{i}"),
            format!("mdcap resident {i}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_arguments_are_limited_to_their_commands() {
        let (_, options) = parse(["--restore", "--setup-gate", "123:456"]).unwrap();
        assert_eq!(options.setup_gate, Some((123, 456)));
        assert!(parse(["--takeover", "--setup-gate", "123:456"]).is_err());
        assert!(parse(["--restore", "--setup-gate", "123:0"]).is_err());
        let (_, options) =
            parse(["--quit", "--wait", "--setup-exe", r"C:\mdcap\mdcap.exe"]).unwrap();
        assert_eq!(options.setup_exe.as_deref(), Some(r"C:\mdcap\mdcap.exe"));
        assert!(parse(["--quit", "--setup-exe", "mdcap.exe"]).is_err());
    }

    #[test]
    fn no_arguments_run_the_resident() {
        assert_eq!(
            parse(Vec::<String>::new()).unwrap(),
            (Command::Run, Options::default())
        );
    }

    #[test]
    fn recovery_library_requires_an_isolated_instance() {
        assert!(parse(["--library", "test library"]).is_err());
        let (command, options) =
            parse(["--library", "test library", "--instance", "r14e"]).unwrap();
        assert_eq!(command, Command::Run);
        assert_eq!(options.instance.as_deref(), Some("r14e"));
        assert_eq!(options.library.as_deref(), Some("test library"));
    }

    #[test]
    fn named_resident_requires_an_explicit_library_only_at_startup() {
        assert!(parse(["--instance", "test"]).is_err());
        assert_eq!(
            parse(["--instance", "test", "--quit"]).unwrap().0,
            Command::Send(Request::Quit)
        );
    }

    #[test]
    fn setup_wait_only_applies_to_quit_on_the_default_instance() {
        assert!(parse(["--quit", "--wait"]).unwrap().1.wait);
        assert!(parse(["--wait"]).is_err());
        assert!(parse(["--quit", "--wait", "--instance", "test"]).is_err());
        assert!(Request::decode("quit").is_none());
    }

    #[test]
    fn options_and_a_command_are_read_in_any_order() {
        let (c, o) = parse([
            "--keys",
            "k.txt",
            "--capture",
            "window",
            "--instance",
            "t-1",
            "--app",
            "a.exe",
            "--log",
            "l",
        ])
        .unwrap();
        assert_eq!(c, Command::Send(Request::Capture(Mode::Window)));
        assert_eq!(o.keys.as_deref(), Some("k.txt"));
        assert_eq!(o.app.as_deref(), Some("a.exe"));
        assert_eq!(o.log.as_deref(), Some("l"));
        assert_eq!(o.instance.as_deref(), Some("t-1"));
        assert_eq!(parse(["--quit"]).unwrap().0, Command::Send(Request::Quit));
        assert_eq!(
            parse(["--status", "s.txt"]).unwrap().0,
            Command::Send(Request::Status(String::from("s.txt")))
        );
        assert_eq!(parse(["--takeover"]).unwrap().0, Command::Takeover);
        assert_eq!(parse(["--restore"]).unwrap().0, Command::Restore);
        assert_eq!(parse(["--selftest"]).unwrap().0, Command::Selftest);
    }

    #[test]
    fn mistakes_are_refused_with_a_reason() {
        assert!(
            parse(["--keys"])
                .unwrap_err()
                .contains("--keys needs a value")
        );
        assert!(parse(["--keys", ""]).is_err());
        assert!(
            parse(["--quit", "--selftest"])
                .unwrap_err()
                .contains("only one")
        );
        assert!(
            parse(["--capture", "sideways"])
                .unwrap_err()
                .contains("unknown mode")
        );
        assert!(
            parse(["--capture", "preset:"])
                .unwrap_err()
                .contains("needs a name")
        );
        assert!(
            parse(["--capture", "delay:0"])
                .unwrap_err()
                .contains("from 1 to 600 seconds")
        );
        assert_eq!(
            parse(["--capture", "delay:5"]).unwrap().0,
            Command::Send(Request::Capture(Mode::SelectAfterDelay(5)))
        );
        assert!(
            parse(["--frobnicate"])
                .unwrap_err()
                .contains("unknown argument")
        );
        assert!(parse(["--instance", "a b"]).is_err());
        assert!(parse(["--instance", "a\\b"]).is_err());
    }

    #[test]
    fn requests_round_trip_and_nonsense_is_refused() {
        for r in [
            Request::Menu,
            Request::Quit,
            Request::Capture(Mode::Select),
            Request::Capture(Mode::Record),
            Request::Capture(Mode::SelectAfterDelay(600)),
            Request::Capture(Mode::Preset("Blog post".into())),
            Request::Status(String::from("C:\\t\\s.txt")),
            Request::CompletionLowSpace,
            Request::CompletionFailed,
            Request::CompletionNetworkFolder,
            Request::Foreground(4242),
            Request::EditorReady(4242),
            Request::EditorAdmission,
        ] {
            assert_eq!(Request::decode(&r.encode()), Some(r));
        }
        // An app request of another build is told apart from nonsense; a pid of zero is nonsense.
        for other in [
            "editor-admission",
            "editor-admission\tv1",
            "editor-ready\t7",
            "foreground\t7\tv1",
        ] {
            assert_eq!(
                Request::decode_checked(other),
                Decoded::VersionMismatch,
                "{other}"
            );
        }
        let zero = format!("editor-ready\t0\t{}", mdcap_proto::VERSION);
        for refused in ["capture\tdelay:0", "capture\tdelay:601", "capture\tpreset:"] {
            assert_eq!(
                Request::decode_checked(refused),
                Decoded::Unknown,
                "{refused}"
            );
        }
        assert_eq!(
            Request::decode_checked("capture\tselect"),
            Decoded::Request(Request::Capture(Mode::Select))
        );
        assert_eq!(Request::decode_checked(&zero), Decoded::Unknown);
        assert_eq!(
            Request::decode_checked("menu"),
            Decoded::Request(Request::Menu)
        );
        for bad in [
            "",
            "menu\tx",
            "capture",
            "capture\tnope",
            "status\t",
            "status",
            "hello",
            "completion-low-space\tnow",
            "completion-failed\tx",
            "foreground",
            "foreground\t0",
            "foreground\t-1",
            "foreground\tme",
        ] {
            assert_eq!(Request::decode(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn instance_names_are_kept_apart() {
        assert_eq!(names(None).0, "Local\\mdcap-resident");
        let (m, w) = names(Some("t1"));
        assert_eq!(m, "Local\\mdcap-resident-t1");
        assert_eq!(w, "mdcap resident t1");
    }
}
