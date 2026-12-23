//! Parses timed test events. Nothing in this module sends Windows input.

use mdcap_capture::{Event, Key, Modifiers};
use mdcap_model::geom::Pt;
use std::collections::VecDeque;

pub(super) type Script = VecDeque<(u32, Event)>;

pub(super) fn parse(text: &str) -> Result<Script, String> {
    let mut script = VecDeque::new();
    let mut last = 0;
    for (line, raw) in text.lines().enumerate() {
        let raw = raw.split('#').next().unwrap_or_default().trim();
        if raw.is_empty() {
            continue;
        }
        let error = || format!("Invalid script event on line {}", line + 1);
        let mut fields = raw.split_whitespace();
        let ms: u32 = fields
            .next()
            .ok_or_else(error)?
            .parse()
            .map_err(|_| error())?;
        if ms < last || ms >= 750 {
            return Err(error());
        }
        last = ms;
        let event = match fields.next().ok_or_else(error)? {
            "move" | "drag" | "down" | "up" => {
                let verb = raw.split_whitespace().nth(1).unwrap_or_default();
                let x = fields
                    .next()
                    .ok_or_else(error)?
                    .parse()
                    .map_err(|_| error())?;
                let y = fields
                    .next()
                    .ok_or_else(error)?
                    .parse()
                    .map_err(|_| error())?;
                let mut mods = Modifiers::default();
                for field in fields.by_ref() {
                    match field {
                        "shift" => mods.shift = true,
                        "ctrl" => mods.ctrl = true,
                        "space" => mods.space = true,
                        _ => return Err(error()),
                    }
                }
                let at = Pt::new(x, y);
                match verb {
                    "down" => Event::Down(at, mods),
                    "up" => Event::Up(at, mods),
                    "drag" => Event::Move(at, mods, true),
                    _ => Event::Move(at, mods, false),
                }
            }
            "close" => Event::Close,
            "right" => Event::Right,
            "window-down" => Event::Down(Pt::new(i32::MIN, 0), Modifiers::default()),
            "window-up" => Event::Up(Pt::new(i32::MIN, 0), Modifiers::default()),
            "key" => Event::Key(match fields.next().ok_or_else(error)? {
                "enter" => Key::Enter,
                "escape" => Key::Escape,
                "discard" => Key::Discard,
                "l" => Key::LastRegion,
                "c" => Key::Colour,
                "tab" => Key::Live,
                "copy" => Key::Copy,
                "save" => Key::Save,
                "pin" => Key::Unavailable(mdcap_capture::HINT_PIN),
                "f" => Key::Full,
                "w" => Key::Window,
                "s" => Key::Unavailable(mdcap_capture::HINT_SOUND),
                "r" => Key::Unavailable(mdcap_capture::HINT_RATE),
                "p" => Key::Unavailable(mdcap_capture::HINT_POINTER),
                "o" => Key::Unavailable(mdcap_capture::HINT_FREEFORM),
                "t" => Key::Unavailable(mdcap_capture::HINT_COUNTDOWN),
                "v" => Key::Unavailable(mdcap_capture::HINT_CODEC),
                "h" => Key::Unavailable(mdcap_capture::HINT_HDR),
                "backspace" => Key::Backspace,
                single
                    if single.len() == 1
                        && (single == "x" || single.as_bytes()[0].is_ascii_digit()) =>
                {
                    Key::Size(single.as_bytes()[0] as char)
                }
                _ => return Err(error()),
            }),
            _ => return Err(error()),
        };
        if fields.next().is_some() {
            return Err(error());
        }
        script.push_back((ms, event));
    }
    if script.is_empty() {
        return Err("The script has no events".into());
    }
    Ok(script)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_only_accept_ordered_events_under_the_overlay_deadline() {
        let events = parse("0 down -8 5\n12 drag 20 20 shift\n20 key enter").unwrap();
        assert_eq!(events.len(), 3);
        assert!(matches!(
            events[1],
            (12, Event::Move(_, Modifiers { shift: true, .. }, true))
        ));
        assert!(parse("50 right\n3 key f").is_err());
        assert!(parse("750 key escape").is_err());
    }
}
