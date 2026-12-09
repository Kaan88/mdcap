//! Events from the one-shot recording recovery child to the resident.

use mdcap_model::ids::CaptureId;

use super::{ProtoError, VERSION, escape, field_at, open, unescape_field, word};

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Recovered(CaptureId),
    Unrecoverable { id: CaptureId, detail: String },
    Diagnostic(String),
}

impl Event {
    pub fn encode(&self) -> String {
        match self {
            Self::Recovered(id) => format!("{VERSION}\trecovered\t{id}\n"),
            Self::Unrecoverable { id, detail } => {
                format!("{VERSION}\tunrecoverable\t{id}\t{}\n", escape(detail))
            }
            Self::Diagnostic(detail) => format!("{VERSION}\tdiagnostic\t{}\n", escape(detail)),
        }
    }

    pub fn decode(line: &str) -> Result<Self, ProtoError> {
        let fields = open(line)?;
        let id = || {
            let text = field_at(&fields, 1, "id")?;
            CaptureId::parse(text)
                .filter(|id| id.to_text() == text)
                .ok_or(ProtoError::BadField {
                    field: "id",
                    message: "is not a complete capture id",
                })
        };
        match word(&fields)? {
            "recovered" => Ok(Self::Recovered(id()?)),
            "unrecoverable" => Ok(Self::Unrecoverable {
                id: id()?,
                detail: unescape_field(&fields, 2, "detail")?,
            }),
            "diagnostic" => Ok(Self::Diagnostic(unescape_field(&fields, 1, "detail")?)),
            message => Err(ProtoError::UnknownMessage(message.into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_events_round_trip_and_cannot_inject_action_frames() {
        let id = CaptureId::new(12, 2);
        for event in [
            Event::Recovered(id),
            Event::Unrecoverable {
                id,
                detail: "detail\nv1\trecovered\\".into(),
            },
            Event::Diagnostic("test\r\n".into()),
        ] {
            let line = event.encode();
            assert_eq!(line.lines().count(), 1);
            assert_eq!(Event::decode(&line), Ok(event));
        }
        assert!(Event::decode("v1\trecovered\t..\\clip.mp4\n").is_err());
        let line = Event::Recovered(id).encode();
        assert!(Event::decode(&line[..line.len() - 2]).is_err());
    }
}
