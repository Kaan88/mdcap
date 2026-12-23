//! What the process that holds the pins says and is told.
//!
//! - **The list.** It publishes the pins in a named block of shared memory. The block goes with
//!   the process, so it is never stale, and the resident reads it only when it opens its menu:
//!   nothing is sent, waited for or kept. Every list starts with the build's version token.
//! - **Orders.** The tray's choices are two numbers in one posted window message.
//! - **Requests.** A later `mdcap-app pin` hands its command to the running one as the text of a
//!   `WM_COPYDATA` message and exits.
//!
//! Deliberately not here: the memory, the windows and the messages themselves.

use mdcap_model::ids::CaptureId;

use crate::VERSION;

/// The size of the shared block: a sequence number, a length and the text of the list.
pub const BLOCK: usize = 16 * 1024;
/// The bytes before the text.
pub const BLOCK_HEAD: usize = 8;
/// The most a title takes in the list, in characters.
const TITLE: usize = 48;
/// The longest request a running pin process reads, in bytes. A library path fits.
pub const MAX_REQUEST: usize = 4096;

/// One pin in the tray's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// The pin's number.
    pub serial: u32,
    /// Whether the mouse passes through it, so only the tray reaches it.
    pub through: bool,
    /// What the user knows it by.
    pub title: String,
}

/// The list as the block's text, cut at the last pin that fits.
pub fn list_text(pins: &[Listed]) -> String {
    let mut text = format!("{VERSION}\n");
    for pin in pins {
        let title: String = pin
            .title
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(TITLE)
            .collect();
        let line = format!("{}\t{}\t{title}\n", pin.serial, u8::from(pin.through));
        if text.len() + line.len() > BLOCK - BLOCK_HEAD {
            break;
        }
        text.push_str(&line);
    }
    text
}

/// Reads a list; `None` when it is of another build. A line that makes no sense is left out.
pub fn read_list(text: &str) -> Option<Vec<Listed>> {
    let mut lines = text.lines();
    if lines.next() != Some(VERSION) {
        return None;
    }
    Some(
        lines
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\t');
                Some(Listed {
                    serial: fields.next()?.parse().ok()?,
                    through: match fields.next()? {
                        "0" => false,
                        "1" => true,
                        _ => return None,
                    },
                    title: fields.next()?.to_owned(),
                })
            })
            .collect(),
    )
}

/// What the tray asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// Every pin takes the mouse again.
    UnlockAll,
    CloseAll,
    /// This pin takes the mouse again and comes to the front.
    Show(u32),
}

impl Order {
    /// The two numbers of the message.
    pub fn encode(self) -> (usize, isize) {
        match self {
            Order::UnlockAll => (1, 0),
            Order::CloseAll => (2, 0),
            Order::Show(serial) => (3, serial as isize),
        }
    }

    /// Reads the two numbers; anything unknown is no order.
    pub fn decode(kind: usize, value: isize) -> Option<Order> {
        match (kind, value) {
            (1, 0) => Some(Order::UnlockAll),
            (2, 0) => Some(Order::CloseAll),
            (3, serial) => Some(Order::Show(u32::try_from(serial).ok()?)),
            _ => None,
        }
    }
}

/// What a later `mdcap-app pin` asks the running one to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Pin this capture of the library at this path.
    Add {
        /// The capture.
        id: CaptureId,
        /// The library's root directory.
        library: String,
    },
    /// Bring back the pins of the last run, which a running process has done already.
    Restore,
}

/// What a request's text turned out to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Incoming {
    /// A request of this build, and the tick count after which its sender no longer waits.
    Request(Request, u64),
    /// Sent by another build.
    VersionMismatch,
    /// Not a request.
    Invalid,
}

impl Request {
    /// The request's text. `deadline` is the tick count at which the sender gives up: the
    /// receiver refuses it from then on, so a sender that reported failure is not followed by
    /// a late pin.
    pub fn encode(&self, deadline: u64) -> String {
        match self {
            Request::Add { id, library } => {
                format!("{VERSION}\t{deadline}\tadd\t{}\t{library}", id.to_text())
            }
            Request::Restore => format!("{VERSION}\t{deadline}\trestore"),
        }
    }

    /// Reads a request's text.
    pub fn decode(bytes: &[u8]) -> Incoming {
        let Some(text) = std::str::from_utf8(bytes)
            .ok()
            .filter(|text| text.len() <= MAX_REQUEST)
        else {
            return Incoming::Invalid;
        };
        let mut fields = text.splitn(5, '\t');
        if fields.next() != Some(VERSION) {
            return Incoming::VersionMismatch;
        }
        let Some(deadline) = fields.next().and_then(|text| text.parse().ok()) else {
            return Incoming::Invalid;
        };
        let request = match (fields.next(), fields.next(), fields.next()) {
            (Some("add"), Some(id), Some(library)) if !library.is_empty() => CaptureId::parse(id)
                .map(|id| Request::Add {
                    id,
                    library: library.to_owned(),
                }),
            (Some("restore"), None, None) => Some(Request::Restore),
            _ => None,
        };
        request.map_or(Incoming::Invalid, |request| {
            Incoming::Request(request, deadline)
        })
    }
}

/// The names one instance's pin process is found by: its mutex, its shared block and the title
/// of its hidden window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    pub mutex: String,
    pub block: String,
    pub title: String,
}

/// The class of the hidden window.
pub const CLASS: &str = "mdcap pin host";
/// The `dwData` of a request, so a stray message is not taken for one.
pub const MAGIC: usize = 0x6d64_7069;

/// The names for an instance; `None` is the ordinary one.
pub fn names(instance: Option<&str>) -> Names {
    let tail = instance.map_or_else(String::new, |name| format!("-{name}"));
    Names {
        mutex: format!("Local\\mdcap-pins{tail}"),
        block: format!("Local\\mdcap-pin-list{tail}"),
        title: format!("mdcap pins{tail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::ids::Ids;

    fn listed(serial: u32, title: &str) -> Listed {
        Listed {
            serial,
            through: serial % 2 == 1,
            title: title.into(),
        }
    }

    #[test]
    fn a_list_comes_back_with_titles_made_harmless() {
        let pins = [
            listed(1, "Orders\tby\nday"),
            listed(2, "Çay"),
            listed(3, ""),
        ];
        let read = read_list(&list_text(&pins)).unwrap();
        assert_eq!(read[0].title, "Orders by day");
        assert_eq!(read[1..], pins[1..]);
        assert_eq!(read_list(&list_text(&[])), Some(Vec::new()));
        assert_eq!(read_list("v0 x\n1\t0\ta\n"), None);
        assert_eq!(read_list(""), None);
        let odd = format!("{VERSION}\nx\t0\ta\n4\t2\tb\n5\t1\n6\t1\tc\n");
        assert_eq!(read_list(&odd).unwrap().len(), 1);
    }

    #[test]
    fn a_full_list_fits_the_block_whatever_the_titles() {
        let long = "\u{10ffff}".repeat(500);
        let pins: Vec<_> = (0..mdcap_model::pins::MAX_PINS as u32)
            .map(|i| listed(u32::MAX - i, &long))
            .collect();
        let text = list_text(&pins);
        assert!(text.len() <= BLOCK - BLOCK_HEAD);
        assert_eq!(read_list(&text).unwrap().len(), pins.len());
        let many: Vec<_> = (0..500).map(|i| listed(i, &long)).collect();
        assert!(list_text(&many).len() <= BLOCK - BLOCK_HEAD);
    }

    #[test]
    fn orders_and_requests_come_back_and_nothing_else_is_one() {
        for order in [Order::UnlockAll, Order::CloseAll, Order::Show(9)] {
            let (kind, value) = order.encode();
            assert_eq!(Order::decode(kind, value), Some(order));
        }
        for (kind, value) in [(0, 0), (1, 4), (4, 0), (3, -1)] {
            assert_eq!(Order::decode(kind, value), None);
        }
        let id = Ids::default().next(1_700_000_000_000);
        for request in [
            Request::Add {
                id,
                library: "C:\\Users\\A\tB\\mdcap".into(),
            },
            Request::Restore,
        ] {
            let text = request.encode(77);
            assert_eq!(
                Request::decode(text.as_bytes()),
                Incoming::Request(request, 77)
            );
        }
        assert_eq!(
            Request::decode(b"v0\t1\trestore"),
            Incoming::VersionMismatch
        );
        for tail in [
            "1\tadd\tzz\tC:\\",
            "x\trestore",
            "1\tadd",
            "1\tclose",
            "1\trestore\t",
        ] {
            let text = format!("{VERSION}\t{tail}");
            assert_eq!(
                Request::decode(text.as_bytes()),
                Incoming::Invalid,
                "{tail}"
            );
        }
        assert_eq!(Request::decode(&[0xff]), Incoming::Invalid);
        assert_eq!(Request::decode(&[b'a'; 5000]), Incoming::Invalid);
    }

    #[test]
    fn every_instance_has_names_of_its_own() {
        let (one, two) = (names(None), names(Some("t")));
        assert_ne!(one.mutex, one.block);
        assert_ne!(one.mutex, two.mutex);
        assert_ne!(one.block, two.block);
        assert_ne!(one.title, two.title);
        // Captures know mdcap's windows by this prefix and never offer them.
        assert!(CLASS.starts_with("mdcap "));
        assert_ne!(MAGIC, 0);
    }
}
