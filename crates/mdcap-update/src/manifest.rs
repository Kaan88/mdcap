//! `hub.txt`, as `tools/write-hub-txt.ps1` writes it (the format came from Hub, a retired launcher),
//! read strictly, and one step narrower: the Setup it names must be the asset of that very version in mdcap's own
//! repository, for one user, under mdcap's own uninstall key.
//!
//! Everything here comes from outside. Nothing indexes, unwraps or slices on it, and one unknown
//! key, bad value or repeated key refuses the whole file.

use std::collections::BTreeMap;

use mdshared_app::update::Version;

use crate::{DOWNLOADS, RELEASE_PAGES, UNINSTALL};

/// The most bytes a manifest may have.
pub const MAX_BYTES: usize = 16 * 1024;
const MAX_LINES: usize = 128;
const MAX_NOTES: usize = 1024;
const MAX_URL: usize = 512;
const MAX_NAME: usize = 128;
const MAX_SILENT: usize = 200;
const MAX_WAIT: usize = 8;
/// The largest file the format may announce.
const MAX_SIZE: u64 = 8 << 30;
/// The largest Setup mdcap downloads. Its own is a few dozen megabytes.
pub const MAX_SETUP: u64 = 512 << 20;

const PLATFORM: &str = "windows-x86_64";
const PLATFORMS: [&str; 6] = [
    PLATFORM,
    "windows-aarch64",
    "linux-x86_64",
    "linux-aarch64",
    "macos-aarch64",
    "macos-x86_64",
];

/// The installer a release carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    /// A plain file name.
    pub name: String,
    pub url: String,
    /// 64 lower-case hex digits.
    pub sha256: String,
    pub size: u64,
    /// The arguments of a silent installation, split at spaces. None holds a quote.
    pub silent: Vec<String>,
}

/// One release, as its manifest describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub version: Version,
    /// `YYYY-MM-DD`.
    pub date: Option<String>,
    /// One line about the release.
    pub notes: Option<String>,
    /// `None` when the release has no Setup this program can run.
    pub setup: Option<Setup>,
    /// The manifest itself. What the user saw is what is installed, whatever another check has
    /// left in the updater's folder since, and even when that folder could not be written.
    pub manifest: Vec<u8>,
}

impl Offer {
    /// The release's page.
    pub fn page(&self) -> String {
        format!("{RELEASE_PAGES}v{}", self.version)
    }
}

/// A key or value as it may appear in a log line: short and printable.
fn short(text: &str) -> String {
    text.chars()
        .take(40)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Win32 maps these names to a device whatever the extension.
fn device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|port| {
            stem.strip_prefix(port)
                .is_some_and(|n| n.len() == 1 && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !device(name)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn relative_path(path: &str) -> bool {
    path.len() <= MAX_NAME && path.split(['\\', '/']).all(plain_name)
}

fn date(text: &str) -> bool {
    let number = |range| {
        text.get(range)
            .filter(|part: &&str| part.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|part| part.parse::<u32>().ok())
    };
    text.len() == 10
        && text.is_ascii()
        && text.get(4..5) == Some("-")
        && text.get(7..8) == Some("-")
        && number(0..4).is_some()
        && matches!(number(5..7), Some(1..=12))
        && matches!(number(8..10), Some(1..=31))
}

fn own_url(url: &str) -> bool {
    url.len() <= MAX_URL
        && url.starts_with(DOWNLOADS)
        && url.bytes().all(|b| b.is_ascii_graphic())
        && !url.contains("..")
        && !url.contains(['%', '?', '#', '\\', '@'])
        && !url.ends_with('/')
}

fn size(text: &str) -> Option<u64> {
    (text.len() <= 12 && !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())?
        .filter(|size| *size <= MAX_SIZE)
}

/// One field of a downloadable file, `sub` being what follows its name's key.
fn file_field(sub: Option<&str>, value: &str) -> Result<(), &'static str> {
    let good = match sub {
        None => plain_name(value),
        Some("url") => own_url(value),
        Some("sha256") => {
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        }
        Some("size") => size(value).is_some(),
        Some(_) => return Err("unknown key"),
    };
    good.then_some(()).ok_or("bad value")
}

/// Whether `head` is `file`, or `file2` to `file9`.
fn file_slot(head: &str) -> bool {
    head.strip_prefix("file")
        .is_some_and(|n| n.is_empty() || matches!(n.as_bytes(), [b'2'..=b'9']))
}

fn platform_field(field: &str, value: &str) -> Result<(), &'static str> {
    let (head, sub) = match field.split_once('.') {
        Some((head, sub)) => (head, Some(sub)),
        None => (field, None),
    };
    let good = match (head, sub) {
        ("kind", None) => matches!(value, "setup" | "files" | "zip" | "appimage" | "app"),
        ("exe", None) => relative_path(value),
        ("uninstall", None) => {
            !value.is_empty()
                && value.len() <= 80
                && value.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'{' | b'}' | b'-' | b'_' | b'.')
                })
        }
        ("min", None) => Version::parse(value).is_ok(),
        ("wait", None) => {
            value.split(',').count() <= MAX_WAIT
                && value.split(',').all(|item| relative_path(item.trim()))
        }
        ("updates", None) => value == "self",
        ("setup", Some("silent")) => {
            !value.is_empty()
                && value.len() <= MAX_SILENT
                && value.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b' ' | b'/' | b'=' | b'_' | b'.' | b':' | b'-')
                })
        }
        ("setup", Some("scope")) => matches!(value, "user" | "machine"),
        ("setup" | "zip", sub) => return file_field(sub, value),
        (head, sub) if file_slot(head) => return file_field(sub, value),
        _ => return Err("unknown key"),
    };
    good.then_some(()).ok_or("bad value")
}

/// Read a manifest. The error is one line for a log.
pub fn parse(bytes: &[u8]) -> Result<Offer, String> {
    if bytes.len() > MAX_BYTES {
        return Err("hub.txt is too large".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "hub.txt is not UTF-8")?;
    if text.lines().count() > MAX_LINES {
        return Err("hub.txt has too many lines".into());
    }
    let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
    let mut header = false;
    for (number, raw) in (1..).zip(text.lines()) {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once(':')
            .map(|(key, value)| (key.trim(), value.trim()))
            .ok_or_else(|| format!("line {number}: expected `key: value`"))?;
        if !header {
            if (key, value) != ("hub", "1") {
                return Err("missing or unsupported `hub: 1` header".into());
            }
            header = true;
            continue;
        }
        let checked = match key {
            "app" => (value == "mdcap").then_some(()).ok_or("not mdcap's"),
            "version" => Version::parse(value).map(drop).map_err(|_| "bad value"),
            "date" => date(value).then_some(()).ok_or("bad value"),
            "notes" => (value.len() <= MAX_NOTES && !value.chars().any(char::is_control))
                .then_some(())
                .ok_or("bad value"),
            "notes.file" => plain_name(value).then_some(()).ok_or("bad value"),
            _ => match key.split_once('.') {
                Some((platform, field)) if PLATFORMS.contains(&platform) => {
                    platform_field(field, value)
                }
                _ => Err("unknown key"),
            },
        };
        checked.map_err(|why| format!("line {number}: `{}`: {why}", short(key)))?;
        if fields.insert(key, value).is_some() {
            return Err(format!("line {number}: `{}` is given twice", short(key)));
        }
    }
    if !fields.contains_key("app") {
        return Err("hub.txt names no app".into());
    }
    let version = fields.get("version").ok_or("hub.txt has no version")?;
    let version = Version::parse(version).map_err(|_| "bad version")?;
    let own = |key: &str| fields.get(key).map(|value| (*value).to_owned());
    Ok(Offer {
        setup: setup(&fields, &version)?,
        date: own("date"),
        notes: own("notes").filter(|notes| !notes.is_empty()),
        version,
        manifest: bytes.to_vec(),
    })
}

/// The Setup for this platform. A release without one is not an error; one that contradicts
/// itself is.
fn setup(fields: &BTreeMap<&str, &str>, version: &Version) -> Result<Option<Setup>, String> {
    let get = |field: &str| fields.get(format!("{PLATFORM}.{field}").as_str()).copied();
    match get("kind") {
        Some("setup") => {}
        Some(_) => return Ok(None),
        None if fields.keys().any(|key| key.starts_with(PLATFORM)) => {
            return Err(format!("{PLATFORM} has no kind"));
        }
        None => return Ok(None),
    }
    let need = |field: &str| get(field).ok_or_else(|| format!("{PLATFORM}.{field} is missing"));
    let setup = Setup {
        name: need("setup")?.into(),
        url: need("setup.url")?.into(),
        sha256: need("setup.sha256")?.into(),
        size: size(need("setup.size")?).ok_or("bad size")?,
        silent: need("setup.silent")?
            .split_ascii_whitespace()
            .map(str::to_owned)
            .collect(),
    };
    if setup.url != format!("{DOWNLOADS}v{version}/{}", setup.name) {
        return Err("the setup is not a file of this release".into());
    }
    if !setup.name.to_ascii_lowercase().ends_with(".exe") {
        return Err("the setup is not a program".into());
    }
    if setup.size == 0 || setup.size > MAX_SETUP {
        return Err("the setup's size is out of range".into());
    }
    if need("setup.scope")? != "user" {
        return Err("the setup is not for one user".into());
    }
    if get("uninstall").is_some_and(|key| key != UNINSTALL) {
        return Err("the setup is another program's".into());
    }
    Ok(Some(setup))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const SAMPLE: &str = include_str!("../tests/samples/hub-0.1.0.txt");

    /// The sample as a later version's manifest.
    pub(crate) fn release(version: &str) -> String {
        SAMPLE.replace("0.1.0", version)
    }

    fn refused(text: &str) -> String {
        parse(text.as_bytes()).unwrap_err()
    }

    #[test]
    fn hubs_sample_of_a_real_release_is_read() {
        let offer = parse(SAMPLE.as_bytes()).unwrap();
        assert_eq!(offer.version.to_string(), "0.1.0");
        assert_eq!(offer.date.as_deref(), Some("2026-12-10"));
        assert!(offer.notes.as_deref().unwrap().starts_with("First Windows"));
        assert_eq!(
            offer.page(),
            "https://github.com/Kaan88/mdcap/releases/tag/v0.1.0"
        );
        let setup = offer.setup.unwrap();
        assert_eq!(setup.name, "mdcap-Setup-0.1.0.exe");
        assert_eq!(setup.size, 4_867_517);
        assert_eq!(
            setup.silent,
            ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]
        );
        // What the 0.5.0 release carries, and the same with other line ends.
        let real = include_str!("../tests/samples/hub-0.5.0.txt");
        let offer = parse(real.as_bytes()).unwrap();
        assert_eq!(offer.version.to_string(), "0.5.0");
        assert_eq!(offer.setup.unwrap().size, 9_913_923);
        assert!(parse(release("0.5.1").replace('\n', "\r\n").as_bytes()).is_ok());
    }

    #[test]
    fn a_release_without_a_setup_for_windows_is_still_a_release() {
        let bare = "hub: 1\napp: mdcap\nversion: 0.6.0\n";
        assert_eq!(parse(bare.as_bytes()).unwrap().setup, None);
        let zip = format!("{bare}windows-x86_64.kind: zip\n");
        assert_eq!(parse(zip.as_bytes()).unwrap().setup, None);
        // Another platform's entry changes nothing.
        let other = format!("{SAMPLE}linux-x86_64.kind: files\nlinux-x86_64.file: mdcap\n");
        assert!(parse(other.as_bytes()).unwrap().setup.is_some());
    }

    #[test]
    fn one_wrong_line_refuses_the_whole_manifest() {
        // A checkout on Windows gives the sample other line ends.
        let sample = SAMPLE.replace("\r\n", "\n");
        for (from, to) in [
            ("hub: 1", "hub: 2"),
            ("hub: 1\n", ""),
            ("app: mdcap", "app: mdview"),
            ("app: mdcap\n", ""),
            ("version: 0.1.0\n", ""),
            ("version: 0.1.0", "version: 0.1"),
            ("version: 0.1.0", "version: 01.1.0"),
            ("version: 0.1.0", "version: 0.1.0\nversion: 0.1.0"),
            ("date: 2026-12-10", "date: 2026-13-10"),
            ("date: 2026-12-10", "date: yesterday"),
            ("notes.file: release-notes-0.1.0.md", "notes.file: ../x.md"),
            ("notes.file", "notes.files"),
            ("windows-x86_64.kind: setup", "windows-x86_64.kind: magic"),
            ("windows-x86_64.kind: setup\n", ""),
            ("windows-x86_64.exe", "windows-x64.exe"),
            ("windows-x86_64.exe: mdcap.exe", "windows-x86_64.exe: ..\\a"),
            ("setup.silent", "setup.quiet"),
            ("/VERYSILENT", "/VERYSILENT \"&calc"),
            ("setup.scope: user", "setup.scope: machine"),
            ("setup.scope: user", "setup.scope: everyone"),
            ("setup.size: 4867517", "setup.size: 0"),
            ("setup.size: 4867517", "setup.size: 536870913"),
            ("setup.size: 4867517", "setup.size: -1"),
            ("setup.sha256: ea7e", "setup.sha256: EA7E"),
            ("setup.sha256: ea7e", "setup.sha256: a7e"),
            ("uninstall: {F446", "uninstall: {F447"),
            (
                "setup: mdcap-Setup-0.1.0.exe",
                "setup: mdcap-Setup-0.1.0.msi",
            ),
            ("setup: mdcap-Setup-0.1.0.exe", "setup: CON.exe"),
        ] {
            assert!(sample.contains(from), "{from}");
            let text = sample.replacen(from, to, 1);
            assert!(!refused(&text).is_empty(), "{from} -> {to}");
        }
    }

    #[test]
    fn the_setup_can_only_be_this_releases_own_file() {
        let url = "https://github.com/Kaan88/mdcap/releases/download/v0.1.0/mdcap-Setup-0.1.0.exe";
        assert!(SAMPLE.contains(url));
        for other in [
            "http://github.com/Kaan88/mdcap/releases/download/v0.1.0/mdcap-Setup-0.1.0.exe",
            "https://github.com/Kaan88/other/releases/download/v0.1.0/mdcap-Setup-0.1.0.exe",
            "https://github.com.example/Kaan88/mdcap/releases/download/v0.1.0/mdcap-Setup-0.1.0.exe",
            "https://github.com/Kaan88/mdcap/releases/download/v0.0.9/mdcap-Setup-0.1.0.exe",
            "https://github.com/Kaan88/mdcap/releases/download/v0.1.0/other.exe",
            "https://github.com/Kaan88/mdcap/releases/download/v0.1.0/../v0.0.9/mdcap-Setup-0.1.0.exe",
            "https://github.com/Kaan88/mdcap/releases/download/v0.1.0/mdcap-Setup-0.1.0.exe?x=1",
            "https://me@github.com/Kaan88/mdcap/releases/download/v0.1.0/mdcap-Setup-0.1.0.exe",
        ] {
            refused(&SAMPLE.replace(url, other));
        }
    }

    #[test]
    fn size_and_shape_limits_hold() {
        refused(&format!("{SAMPLE}# {}\n", "x".repeat(MAX_BYTES)));
        refused(&format!("{SAMPLE}{}", "\n".repeat(MAX_LINES)));
        refused(&SAMPLE.replace("notes: First", &format!("notes: {}", "é".repeat(520))));
        assert_eq!(parse(b"\xff\xfe").unwrap_err(), "hub.txt is not UTF-8");
        // What a captive portal or an error page answers.
        refused("<!DOCTYPE html>\n<html><body>Sign in to the network</body></html>\n");
        refused("");
        // A hostile key reaches a log short and printable.
        let said = refused(&format!("{SAMPLE}a\u{1b}[31m{}: x\n", "k".repeat(500)));
        assert!(said.len() < 100 && !said.contains('\u{1b}'), "{said:?}");
    }

    /// No input makes the reader panic: every prefix of the sample, and every byte of it bent.
    #[test]
    fn nothing_panics() {
        let bytes = SAMPLE.as_bytes();
        for end in 0..bytes.len() {
            let _ = parse(&bytes[..end]);
            for new in [0, b':', b'.', b'\n', 0xff] {
                let mut bent = bytes.to_vec();
                bent[end] = new;
                let _ = parse(&bent);
            }
        }
    }
}
