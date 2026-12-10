//! Events from the one-shot recording recovery child to the resident.

use mdcap_model::ids::CaptureId;

use super::{ProtoError, VERSION, escape, field_at, open, unescape_field, word};

pub const OFFER_ACK_ARG: &str = "--ack-offer";
pub const ACKNOWLEDGED: &str = concat!(env!("MDCAP_WIRE_VERSION"), "\tacknowledged\n");

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Recovered(CaptureId, String),
    Unrecoverable { id: CaptureId, detail: String },
    Diagnostic(String),
    OfferReady,
    ControlsUnavailableStop,
}

impl Event {
    pub fn encode(&self) -> String {
        match self {
            Self::Recovered(id, label) => {
                format!("{VERSION}\trecovered\t{id}\t{}\n", escape(label))
            }
            Self::Unrecoverable { id, detail } => {
                format!("{VERSION}\tunrecoverable\t{id}\t{}\n", escape(detail))
            }
            Self::Diagnostic(detail) => format!("{VERSION}\tdiagnostic\t{}\n", escape(detail)),
            Self::OfferReady => format!("{VERSION}\toffer-ready\n"),
            Self::ControlsUnavailableStop => format!("{VERSION}\tcontrols-unavailable-stop\n"),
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
            "recovered" => {
                let id = id()?;
                let label = if fields.len() > 2 {
                    unescape_field(&fields, 2, "date")?
                } else {
                    id.to_text()
                };
                Ok(Self::Recovered(id, label))
            }
            "unrecoverable" => Ok(Self::Unrecoverable {
                id: id()?,
                detail: unescape_field(&fields, 2, "detail")?,
            }),
            "diagnostic" => Ok(Self::Diagnostic(unescape_field(&fields, 1, "detail")?)),
            "offer-ready" => Ok(Self::OfferReady),
            "controls-unavailable-stop" => Ok(Self::ControlsUnavailableStop),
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
            Event::Recovered(id, "2026-12-10 12:19:02".into()),
            Event::Unrecoverable {
                id,
                detail: "detail\nv1\trecovered\\".into(),
            },
            Event::Diagnostic("test\r\n".into()),
            Event::OfferReady,
        ] {
            let line = event.encode();
            assert_eq!(line.lines().count(), 1);
            assert_eq!(Event::decode(&line), Ok(event));
        }
        assert!(Event::decode(frame!("\trecovered\t..\\clip.mp4\n")).is_err());
        assert!(Event::decode(&format!("{VERSION}\trecovered\t{}", &id.to_text()[..36])).is_err());
        assert_eq!(
            Event::decode(&format!("{VERSION}\trecovered\t{id}\n")),
            Ok(Event::Recovered(id, id.to_text()))
        );
    }
}
