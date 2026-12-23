//! One `GET` over WinHTTP, the HTTP client that is part of Windows. The certificate checks, the
//! proxy settings and TLS are the system's, so the program carries none of them.
//!
//! A request goes out with no cookies, no credentials, no `Referer` and no version of ours. It is
//! `https` only, to GitHub's own hosts only, and redirects are followed here, one by one, so that
//! each target passes the same rule before anything is sent to it.
//!
//! The calls are synchronous: this runs on a worker thread or in a process of its own, never on a
//! thread with a window. Each call gets what is left of the deadline as its timeout. WinHTTP
//! rounds those up by a few seconds, so a request may end that much late. [`crate::check::within`]
//! puts a hard end to a check whatever the system does.

use std::{
    ffi::c_void,
    io::Write,
    time::{Duration, Instant},
};

use windows::{
    Win32::Networking::WinHttp::*,
    core::{HSTRING, PCWSTR, w},
};

use crate::{
    USER_AGENT,
    check::{Failure, Transport},
};

/// GitHub sends a download on to its storage once; more than this is no download.
const MAX_REDIRECTS: usize = 5;
/// The longest any single step may take while the whole still has time, and so how long a
/// download that was stopped may go on before it notices.
pub const STEP: Duration = Duration::from_secs(20);
/// Windows Sockets errors that WinHTTP may pass on as they are.
const WSAENETDOWN: u32 = 10050;
const WSAENETUNREACH: u32 = 10051;
const WSAECONNABORTED: u32 = 10053;
const WSAECONNRESET: u32 = 10054;
const WSAETIMEDOUT: u32 = 10060;
const WSAECONNREFUSED: u32 = 10061;
const WSAEHOSTUNREACH: u32 = 10065;
const PIECE: usize = 64 * 1024;
const MAX_LOCATION: usize = 8 * 1024;

/// The updater's transport.
#[derive(Debug, Default)]
pub struct Http {
    /// Tests talk to a server of their own on this PC, without TLS and without a proxy.
    #[cfg(test)]
    local: bool,
}

/// A handle of WinHTTP's, closed when dropped.
struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, Failure> {
        if raw.is_null() {
            Err(failure(&windows::core::Error::from_thread()))
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and is closed once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn failure(error: &windows::core::Error) -> Failure {
    // `HRESULT_FROM_WIN32` keeps the code in the low half.
    let code = error.code().0 as u32 & 0xFFFF;
    match code {
        ERROR_WINHTTP_TIMEOUT | WSAETIMEDOUT => Failure::Slow,
        ERROR_WINHTTP_NAME_NOT_RESOLVED
        | ERROR_WINHTTP_CANNOT_CONNECT
        | ERROR_WINHTTP_CONNECTION_ERROR
        | ERROR_WINHTTP_AUTODETECTION_FAILED
        | ERROR_WINHTTP_AUTO_PROXY_SERVICE_ERROR
        | WSAENETDOWN
        | WSAENETUNREACH
        | WSAECONNABORTED
        | WSAECONNRESET
        | WSAECONNREFUSED
        | WSAEHOSTUNREACH => Failure::Offline,
        ERROR_WINHTTP_SECURE_FAILURE
        | ERROR_WINHTTP_SECURE_FAILURE_PROXY
        | ERROR_WINHTTP_INVALID_SERVER_RESPONSE => Failure::Interrupted,
        _ => Failure::Local(format!(
            "The request to GitHub failed (Windows error {code})"
        )),
    }
}

/// An address taken apart: whether it is `https`, the host, the port and the rest.
#[derive(Debug, PartialEq, Eq)]
struct Address {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

impl Address {
    /// `None` for anything but a plain web address: no user name, no spaces, no backslash.
    fn parse(url: &str) -> Option<Self> {
        let (secure, rest) = match url.split_once("://")? {
            ("https", rest) => (true, rest),
            ("http", rest) => (false, rest),
            _ => return None,
        };
        if !url.bytes().all(|b| b.is_ascii_graphic()) || url.contains('\\') {
            return None;
        }
        let rest = rest.split('#').next()?;
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, port.parse().ok()?),
            None => (authority, if secure { 443 } else { 80 }),
        };
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-');
        if host.is_empty() || !host.bytes().all(plain) {
            return None;
        }
        Some(Self {
            secure,
            host: host.to_ascii_lowercase(),
            port,
            path: if path.starts_with('/') {
                path.into()
            } else {
                format!("/{path}")
            },
        })
    }

    /// Whether this is GitHub: its site, or the hosts it keeps release files on.
    fn github(&self) -> bool {
        self.secure
            && self.port == 443
            && (self.host == "github.com" || self.host.ends_with(".githubusercontent.com"))
    }
}

/// Where a redirect leads, seen from the address it came from.
fn follow(from: &Address, location: &str) -> Option<Address> {
    if location.starts_with('/') && !location.starts_with("//") {
        let scheme = if from.secure { "https" } else { "http" };
        Address::parse(&format!("{scheme}://{}:{}{location}", from.host, from.port))
    } else {
        Address::parse(location)
    }
}

/// What one request came to.
enum Reply {
    Done,
    /// The `Location` of a redirect.
    Moved(String),
}

impl Http {
    /// The real thing: GitHub over `https`, with the system's proxy settings.
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    fn local(&self) -> bool {
        self.local
    }

    #[cfg(not(test))]
    fn local(&self) -> bool {
        false
    }

    fn allowed(&self, address: &Address) -> bool {
        address.github() || self.local() && address.host == "127.0.0.1"
    }

    fn one(
        &self,
        session: &Handle,
        address: &Address,
        max: u64,
        until: Instant,
        out: &mut dyn Write,
        more: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Reply, Failure> {
        // SAFETY, for this function: every handle is live until the end of it, the strings
        // outlive the calls, and each buffer is passed with its own length.
        let connection = Handle::new(unsafe {
            WinHttpConnect(
                session.0,
                &HSTRING::from(address.host.as_str()),
                address.port,
                0,
            )
        })?;
        let request = Handle::new(unsafe {
            WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                &HSTRING::from(address.path.as_str()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                if address.secure {
                    WINHTTP_FLAG_SECURE
                } else {
                    WINHTTP_OPEN_REQUEST_FLAGS(0)
                },
            )
        })?;
        let disabled =
            WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION;
        unsafe {
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(&disabled.to_ne_bytes()),
            )
        }
        .map_err(|error| failure(&error))?;
        timeouts(&request, until)?;
        unsafe { WinHttpSendRequest(request.0, None, None, 0, 0, 0) }
            .map_err(|error| failure(&error))?;
        timeouts(&request, until)?;
        unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }
            .map_err(|error| failure(&error))?;
        match number(&request, WINHTTP_QUERY_STATUS_CODE) {
            Some(200) => {}
            Some(301 | 302 | 303 | 307 | 308) => {
                return text(&request, WINHTTP_QUERY_LOCATION)
                    .map(Reply::Moved)
                    .ok_or(Failure::Interrupted);
            }
            Some(status) => {
                return Err(Failure::Status(u16::try_from(status).unwrap_or(u16::MAX)));
            }
            None => return Err(Failure::Interrupted),
        }
        let announced = text(&request, WINHTTP_QUERY_CONTENT_LENGTH)
            .map(|length| length.trim().parse::<u64>().map_err(|_| Failure::Length))
            .transpose()?;
        if announced.is_some_and(|length| length > max) {
            return Err(Failure::Length);
        }
        let mut buffer = vec![0u8; PIECE];
        let mut done = 0u64;
        loop {
            timeouts(&request, until)?;
            let mut read = 0u32;
            unsafe {
                WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr().cast(),
                    PIECE as u32,
                    &mut read,
                )
            }
            .map_err(|error| failure(&error))?;
            let piece = buffer.get(..read as usize).unwrap_or_default();
            if piece.is_empty() {
                break;
            }
            done += piece.len() as u64;
            if done > max {
                return Err(Failure::Length);
            }
            out.write_all(piece).map_err(|error| {
                Failure::Local(format!("The download could not be written: {error}"))
            })?;
            if !more(done) {
                return Err(Failure::Cancelled);
            }
        }
        if announced.is_some_and(|length| length != done) {
            return Err(Failure::Length);
        }
        Ok(Reply::Done)
    }
}

/// Give the next call what is left of the time.
fn timeouts(request: &Handle, until: Instant) -> Result<(), Failure> {
    let left = until.saturating_duration_since(Instant::now()).min(STEP);
    // Zero would mean no limit at all.
    let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
    if ms == 0 {
        return Err(Failure::Slow);
    }
    // The wait for the first line of the answer has a limit of its own, 90 seconds unless set.
    // SAFETY: the handle is live and the option takes these four bytes.
    unsafe {
        WinHttpSetTimeouts(request.0, ms, ms, ms, ms).and_then(|()| {
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT,
                Some(&ms.to_ne_bytes()),
            )
        })
    }
    .map_err(|error| failure(&error))
}

fn number(request: &Handle, what: u32) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the flag asks for a 32-bit number and the buffer is one.
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            what | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut value).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
    }
    .ok()
    .map(|()| value)
}

/// A header's text, when it is there, is ASCII and has a sane length.
fn text(request: &Handle, what: u32) -> Option<String> {
    let mut buffer = vec![0u16; MAX_LOCATION];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the size is the buffer's in bytes; WinHTTP writes at most that much.
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            what,
            PCWSTR::null(),
            Some(buffer.as_mut_ptr().cast()),
            &mut size,
            std::ptr::null_mut(),
        )
    }
    .ok()?;
    let text = String::from_utf16(buffer.get(..size as usize / 2)?).ok()?;
    text.is_ascii().then_some(text)
}

impl Transport for Http {
    fn get(
        &self,
        url: &str,
        max: u64,
        until: Instant,
        out: &mut dyn Write,
        more: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), Failure> {
        let mut address = Address::parse(url)
            .filter(|address| self.allowed(address))
            .ok_or(Failure::Interrupted)?;
        let access = if self.local() {
            WINHTTP_ACCESS_TYPE_NO_PROXY
        } else {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        };
        // SAFETY: the strings outlive the call.
        let session = Handle::new(unsafe {
            WinHttpOpen(
                &HSTRING::from(USER_AGENT),
                access,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        })?;
        let modern = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
        // SAFETY: the session is live and the option takes these four bytes.
        unsafe {
            WinHttpSetOption(
                Some(session.0),
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                Some(&modern.to_ne_bytes()),
            )
        }
        .map_err(|error| failure(&error))?;
        for _ in 0..=MAX_REDIRECTS {
            match self.one(&session, &address, max, until, out, more)? {
                Reply::Done => return Ok(()),
                Reply::Moved(location) => {
                    address = follow(&address, &location)
                        .filter(|address| self.allowed(address))
                        .ok_or(Failure::Interrupted)?;
                }
            }
        }
        Err(Failure::Interrupted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Read,
        net::{TcpListener, TcpStream},
        sync::mpsc,
    };

    #[test]
    fn only_githubs_own_hosts_are_asked() {
        let http = Http::new();
        let allowed = |url: &str| Address::parse(url).is_some_and(|url| http.allowed(&url));
        for good in [
            crate::MANIFEST_URL,
            "https://release-assets.githubusercontent.com/github-production/1?sig=a%2Bb",
            "https://objects.githubusercontent.com/x",
            "https://GitHub.com/",
        ] {
            assert!(allowed(good), "{good}");
        }
        for bad in [
            "http://github.com/x",
            "https://github.com:444/x",
            "https://github.com.example/x",
            "https://notgithub.com/x",
            "https://githubusercontent.com.example/x",
            "https://evilgithubusercontent.com/x",
            "https://me@github.com/x",
            "https://github.com\\@example.com/x",
            "https://127.0.0.1/x",
            "ftp://github.com/x",
            "file:///C:/x",
            "github.com/x",
            "https://",
            "https:///x",
            "https://github.com/a b",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
    }

    #[test]
    fn a_redirect_is_read_from_where_it_came() {
        let from = Address::parse("https://github.com/a/b?c").unwrap();
        assert_eq!(from.path, "/a/b?c");
        let to = follow(&from, "/x/y?z#part").unwrap();
        assert_eq!(
            (to.host.as_str(), to.path.as_str()),
            ("github.com", "/x/y?z")
        );
        assert_eq!(follow(&from, "//example.com/x"), None);
        assert_eq!(follow(&from, "x"), None);
        assert_eq!(
            follow(&from, "https://portal.example/login").unwrap().host,
            "portal.example"
        );
        assert_eq!(Address::parse("https://github.com?x").unwrap().path, "/?x");
    }

    /// Serves one answer to each connection, in order, and hands back what was asked.
    fn serve(answers: Vec<String>) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (send, asked) = mpsc::channel();
        std::thread::spawn(move || {
            for answer in answers {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = send.send(request(&mut stream));
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        (url, asked)
    }

    fn request(stream: &mut TcpStream) -> String {
        let mut text = Vec::new();
        let mut byte = [0];
        while !text.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
            text.push(byte[0]);
        }
        String::from_utf8_lossy(&text).into_owned()
    }

    fn fetch(url: &str, max: u64, limit: Duration) -> Result<Vec<u8>, Failure> {
        let mut out = Vec::new();
        Http { local: true }
            .get(url, max, Instant::now() + limit, &mut out, &mut |_| true)
            .map(|()| out)
    }

    const LONG: Duration = Duration::from_secs(30);

    fn ok(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn moved(to: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    #[test]
    fn a_file_comes_whole_and_nothing_about_the_user_is_sent() {
        let (url, asked) = serve(vec![moved("/there?x=1"), ok("hub: 1\n")]);
        assert_eq!(
            fetch(&format!("{url}/here"), 100, LONG).unwrap(),
            b"hub: 1\n"
        );
        let first = asked.recv().unwrap();
        assert!(first.starts_with("GET /here HTTP/1.1\r\n"), "{first}");
        assert!(first.contains("User-Agent: mdcap\r\n"), "{first}");
        for never in [
            "Cookie",
            "Authorization",
            "Referer",
            "Accept-Language",
            "0.5",
        ] {
            assert!(!first.contains(never), "{first}");
        }
        assert!(asked.recv().unwrap().starts_with("GET /there?x=1 "));
    }

    #[test]
    fn what_is_too_long_too_short_or_not_a_file_is_refused() {
        let ask = |answer: String, max| {
            let (url, _asked) = serve(vec![answer]);
            fetch(&url, max, LONG)
        };
        assert_eq!(ask(ok("12345"), 4), Err(Failure::Length));
        // The same without an announced length: counted as it comes.
        let open = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n12345".to_owned();
        assert_eq!(ask(open.clone(), 4), Err(Failure::Length));
        assert_eq!(ask(open, 5).unwrap(), b"12345");
        // The connection ends before all of it came.
        let cut = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\n12345";
        assert!(ask(cut.into(), 100).is_err());
        for status in [404, 500] {
            let answer = format!("HTTP/1.1 {status} No\r\nContent-Length: 0\r\n\r\n");
            assert_eq!(ask(answer, 100), Err(Failure::Status(status)));
        }
    }

    #[test]
    fn a_network_that_answers_for_github_is_noticed() {
        // A sign-in page: another host than GitHub's.
        let (url, _asked) = serve(vec![moved("http://portal.example/login")]);
        assert_eq!(fetch(&url, 100, LONG), Err(Failure::Interrupted));
        let (url, _asked) = serve(vec![moved("/again"); MAX_REDIRECTS + 1]);
        assert_eq!(fetch(&url, 100, LONG), Err(Failure::Interrupted));
        // Without the tests' leave, this PC is not asked at all.
        let mut out = Vec::new();
        assert_eq!(
            Http::new().get(&url, 100, Instant::now() + LONG, &mut out, &mut |_| true),
            Err(Failure::Interrupted)
        );
    }

    #[test]
    fn a_silent_server_ends_the_request_in_time() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let start = Instant::now();
        assert_eq!(fetch(&url, 100, Duration::from_secs(1)), Err(Failure::Slow));
        assert!(start.elapsed() < Duration::from_secs(20));
        assert_eq!(fetch(&url, 100, Duration::ZERO), Err(Failure::Slow));
    }

    #[test]
    fn a_server_that_stops_halfway_ends_the_request_in_time() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (done, wait) = mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            request(&mut stream);
            let half = "HTTP/1.1 200 OK\r\nContent-Length: 90000\r\n\r\nhalf";
            stream.write_all(half.as_bytes()).unwrap();
            let _ = wait.recv();
        });
        let start = Instant::now();
        assert_eq!(
            fetch(&url, 100_000, Duration::from_secs(1)),
            Err(Failure::Slow)
        );
        assert!(start.elapsed() < Duration::from_secs(20));
        drop(done);
        server.join().unwrap();
    }

    #[test]
    fn no_server_is_offline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert_eq!(fetch(&url, 100, LONG), Err(Failure::Offline));
    }

    #[test]
    fn a_download_can_be_stopped() {
        let (url, _asked) = serve(vec![ok(&"x".repeat(200_000))]);
        let mut out = Vec::new();
        let result = Http { local: true }.get(
            &url,
            1_000_000,
            Instant::now() + LONG,
            &mut out,
            &mut |_| false,
        );
        assert_eq!(result, Err(Failure::Cancelled));
        assert!(out.len() < 200_000);
    }

    /// The real newest release, read from GitHub. It needs the network.
    #[test]
    #[ignore = "asks GitHub"]
    fn the_newest_release_is_read_from_github() {
        let old = crate::Version::parse("0.0.1").unwrap();
        let answer = crate::check(&Http::new(), &old).unwrap();
        let crate::Answer::Newer(offer) = answer else {
            panic!("{answer:?}");
        };
        assert!(offer.setup.is_some());
    }
}
