//! What the one-shot update check tells the resident.

use super::{ProtoError, VERSION, escape, open, unescape_field, word};

/// The arguments of the check, after the role's name.
pub const CHECK_ARG: &str = "--check";

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// A newer release that has not been announced yet: `X.Y.Z`, digits only.
    Newer(String),
    /// A line for the log.
    Diagnostic(String),
}

/// `X.Y.Z`, each of at most nine digits: nothing else reaches the tray's notice.
fn plain_version(text: &str) -> bool {
    let mut parts = 0;
    text.split('.').all(|part| {
        parts += 1;
        (1..=9).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())
    }) && parts == 3
}

impl Event {
    pub fn encode(&self) -> String {
        match self {
            Self::Newer(version) => format!("{VERSION}\tnewer\t{}\n", escape(version)),
            Self::Diagnostic(detail) => format!("{VERSION}\tdiagnostic\t{}\n", escape(detail)),
        }
    }

    pub fn decode(line: &str) -> Result<Self, ProtoError> {
        let fields = open(line)?;
        match word(&fields)? {
            "newer" => {
                let version = unescape_field(&fields, 1, "version")?;
                if plain_version(&version) {
                    Ok(Self::Newer(version))
                } else {
                    Err(ProtoError::BadField {
                        field: "version",
                        message: "is not a release's version",
                    })
                }
            }
            "diagnostic" => Ok(Self::Diagnostic(unescape_field(&fields, 1, "detail")?)),
            message => Err(ProtoError::UnknownMessage(message.into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_round_trip_and_only_a_plain_version_is_announced() {
        for event in [
            Event::Newer("0.5.1".into()),
            Event::Newer("10.20.300".into()),
            Event::Diagnostic("a\nb\tc".into()),
        ] {
            let line = event.encode();
            assert_eq!(line.lines().count(), 1);
            assert_eq!(Event::decode(&line), Ok(event));
        }
        for bad in [
            "",
            "0.5",
            "0.5.1.2",
            "0.5.1-beta",
            "0.5.x",
            "0..1",
            "1.2.1234567890",
            "0.5.1 now",
        ] {
            assert!(
                Event::decode(&Event::Newer(bad.into()).encode()).is_err(),
                "{bad:?}"
            );
        }
        assert!(Event::decode("other\tnewer\t0.5.1\n").is_err());
        assert!(Event::decode(frame!("\tolder\t0.5.1\n")).is_err());
    }
}
