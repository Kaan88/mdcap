//! Asking for the newest release, and what the answer means.

use std::{
    io::Write,
    time::{Duration, Instant},
};

use mdshared_app::update::Version;

use crate::{
    MANIFEST_URL,
    manifest::{self, Offer},
};

/// How long the whole check may take.
pub const CHECK_LIMIT: Duration = Duration::from_secs(20);

/// Why nothing came of a request. Each says something different to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// No connection: the name was not found, or nobody answered.
    Offline,
    /// The time was up.
    Slow,
    /// The other side is not GitHub: its certificate does not say so, or it sends the request
    /// to another host. The sign-in page of a network does this.
    Interrupted,
    /// GitHub answered with this status.
    Status(u16),
    /// More came than was announced or allowed, or less than was announced.
    Length,
    /// The answer is not what a release of mdcap carries. Holds why, for the log.
    Damaged(String),
    /// The caller gave up.
    Cancelled,
    /// Something on this PC, in its own words.
    Local(String),
}

impl Failure {
    /// One sentence for the user.
    pub fn text(&self) -> String {
        match self {
            Self::Offline => "GitHub could not be reached. Check the connection.".into(),
            Self::Slow => "GitHub did not answer in time. Try again later.".into(),
            Self::Interrupted => {
                "Something other than GitHub answered. If this network has a sign-in page, sign \
                 in and try again."
                    .into()
            }
            Self::Status(404) => "The newest release has no update information.".into(),
            Self::Status(407) => {
                "This network's proxy asks for a sign-in, which mdcap does not have.".into()
            }
            Self::Status(code) => format!("GitHub answered with error {code}. Try again later."),
            Self::Length => "The download was incomplete. Try again.".into(),
            Self::Damaged(_) => "The newest release's update information is damaged.".into(),
            Self::Cancelled => "Stopped.".into(),
            Self::Local(why) => format!("{}.", why.trim_end_matches('.')),
        }
    }

    /// The same for a log, with what [`Failure::text`] leaves out.
    pub fn detail(&self) -> String {
        match self {
            Self::Damaged(why) => format!("{} ({why})", self.text()),
            _ => self.text(),
        }
    }

    /// Whether trying again soon may help by itself: at sign-in the network is often not up yet.
    pub fn passing(&self) -> bool {
        matches!(self, Self::Offline | Self::Slow | Self::Interrupted)
    }
}

/// How a file is fetched. [`crate::http`] is the real one; tests have their own.
pub trait Transport {
    /// `GET url` into `out`, at most `max` bytes, over by `until`. Between pieces `more` is
    /// told how many bytes have come, and `false` from it ends the request.
    fn get(
        &self,
        url: &str,
        max: u64,
        until: Instant,
        out: &mut dyn Write,
        more: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(), Failure>;
}

/// What the newest release is to this version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Newer. The manifest's bytes come with it, so that they can be kept and read again.
    Newer(Box<Offer>, Vec<u8>),
    /// The same version, or an older one: a release that was taken back. Never offered.
    Newest,
    /// The newest release is a prerelease, which `releases/latest` should not name. Not offered.
    Preview(Version),
}

/// Compare a manifest with this version.
pub fn judge(bytes: Vec<u8>, current: &Version) -> Result<Answer, Failure> {
    let offer = manifest::parse(&bytes).map_err(Failure::Damaged)?;
    Ok(if offer.version <= *current {
        Answer::Newest
    } else if offer.version.is_prerelease() {
        Answer::Preview(offer.version)
    } else {
        Answer::Newer(Box::new(offer), bytes)
    })
}

/// Run `work` on a thread of its own and wait for it for `limit` at most, whatever the system's
/// own timeouts do. A thread that is given up on ends by itself or with the process.
pub fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let (send, answer) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || send.send(work()))
        .map_err(|error| Failure::Local(format!("The check could not start: {error}")))?;
    answer.recv_timeout(limit).unwrap_or(Err(Failure::Slow))
}

/// Ask GitHub for the newest release.
pub fn check(transport: &dyn Transport, current: &Version) -> Result<Answer, Failure> {
    let mut bytes = Vec::new();
    transport.get(
        MANIFEST_URL,
        manifest::MAX_BYTES as u64,
        Instant::now() + CHECK_LIMIT,
        &mut bytes,
        &mut |_| true,
    )?;
    judge(bytes, current)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::manifest::tests::{SAMPLE, release};
    use std::cell::RefCell;

    /// Answers from a list, and keeps what was asked for.
    #[derive(Default)]
    pub(crate) struct Fake {
        pub answers: RefCell<Vec<Result<Vec<u8>, Failure>>>,
        pub asked: RefCell<Vec<String>>,
    }

    impl Fake {
        pub fn with(answer: Result<Vec<u8>, Failure>) -> Self {
            Self {
                answers: RefCell::new(vec![answer]),
                ..Self::default()
            }
        }
    }

    impl Transport for Fake {
        fn get(
            &self,
            url: &str,
            max: u64,
            _: Instant,
            out: &mut dyn Write,
            more: &mut dyn FnMut(u64) -> bool,
        ) -> Result<(), Failure> {
            self.asked.borrow_mut().push(url.into());
            let bytes = self.answers.borrow_mut().remove(0)?;
            let mut done = 0;
            for piece in bytes.chunks(1024) {
                done += piece.len() as u64;
                if done > max {
                    return Err(Failure::Length);
                }
                out.write_all(piece)
                    .map_err(|error| Failure::Local(error.to_string()))?;
                if !more(done) {
                    return Err(Failure::Cancelled);
                }
            }
            Ok(())
        }
    }

    fn ask(answer: Result<Vec<u8>, Failure>, current: &str) -> Result<Answer, Failure> {
        let fake = Fake::with(answer);
        let result = check(&fake, &Version::parse(current).unwrap());
        assert_eq!(*fake.asked.borrow(), [MANIFEST_URL]);
        result
    }

    #[test]
    fn only_a_newer_release_is_an_offer() {
        let newer = release("0.5.1").into_bytes();
        let Ok(Answer::Newer(offer, kept)) = ask(Ok(newer.clone()), "0.5.0") else {
            panic!("0.5.1 was not offered to 0.5.0");
        };
        assert_eq!(offer.version.to_string(), "0.5.1");
        assert_eq!(kept, newer);
        for current in ["0.5.1", "0.5.2", "1.0.0"] {
            assert_eq!(ask(Ok(newer.clone()), current), Ok(Answer::Newest));
        }
        // 0.10 is newer than 0.9.
        assert!(matches!(
            ask(Ok(release("0.10.0").into_bytes()), "0.9.9"),
            Ok(Answer::Newer(..))
        ));
    }

    #[test]
    fn a_prerelease_is_not_offered() {
        let preview = ask(Ok(release("0.6.0-beta.1").into_bytes()), "0.5.0");
        assert_eq!(
            preview,
            Ok(Answer::Preview(Version::parse("0.6.0-beta.1").unwrap()))
        );
        // The release is newer than its own preview.
        assert!(matches!(
            ask(Ok(release("0.6.0").into_bytes()), "0.6.0-beta.1"),
            Ok(Answer::Newer(..))
        ));
    }

    #[test]
    fn a_check_that_does_not_return_is_given_up_on() {
        assert_eq!(within(Duration::from_secs(30), || Ok(5)), Ok(5));
        let (hold, wait) = std::sync::mpsc::channel::<()>();
        let result = within(Duration::from_millis(20), move || {
            let _ = wait.recv();
            Ok(())
        });
        assert_eq!(result, Err(Failure::Slow));
        drop(hold);
    }

    #[test]
    fn every_failure_says_what_happened_in_one_line() {
        let portal = b"<html>Welcome to the hotel network</html>".to_vec();
        let damaged = SAMPLE.replace("hub: 1", "hub: 9").into_bytes();
        for bad in [portal, damaged] {
            assert!(matches!(ask(Ok(bad), "0.5.0"), Err(Failure::Damaged(_))));
        }
        assert_eq!(
            ask(Ok(vec![b'x'; manifest::MAX_BYTES + 1]), "0.5.0"),
            Err(Failure::Length)
        );
        for failure in [
            Failure::Offline,
            Failure::Slow,
            Failure::Interrupted,
            Failure::Status(404),
            Failure::Status(407),
            Failure::Status(503),
            Failure::Length,
            Failure::Damaged("line 3: unknown key".into()),
            Failure::Cancelled,
            Failure::Local("the disk is full".into()),
        ] {
            assert_eq!(ask(Err(failure.clone()), "0.5.0"), Err(failure.clone()));
            let text = failure.text();
            assert!(text.ends_with('.') && !text.contains('\n'), "{text}");
            assert!(!text.contains("line 3"), "{text}");
        }
        assert!(
            Failure::Damaged("line 3".into())
                .detail()
                .contains("line 3")
        );
        assert_eq!(
            Failure::Status(404).text(),
            "The newest release has no update information."
        );
        assert!(Failure::Offline.passing() && !Failure::Status(404).passing());
    }
}
