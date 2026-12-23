//! The countdown before a delayed capture.
//!
//! It runs here, in the capture child, so the resident keeps no timer for it. Until it ends the
//! child has only the pill (click-through, never active, left out of captures) and holds only
//! Esc, because the user is still arranging the screen and typing into it. The pill and the key
//! are gone before the picture is taken, and the capture's clock starts when the countdown ends:
//! from there on it is an ordinary press of the key.

use std::{
    io::{self, BufRead},
    sync::mpsc::{self, Receiver, TryRecvError},
};

use mdcap_capture::{Clock, Event, Key, Notice, Tile, Wake, next_event, work_area};
use mdcap_draw::{Draw, pill::NOTE, scene::Screen};
use mdcap_model::{
    delay,
    geom::Pt,
    keytable::{After, Mode},
};
use mdcap_proto::ToChild;

use super::ResultBox;

/// The capture to take now that no countdown is running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Order {
    pub mode: Mode,
    /// The after-choice of the capture that replaced the delayed one; `None` keeps the delayed
    /// one's own.
    pub after: Option<After>,
    /// The counter reading that stands for the key press.
    pub stamp: u64,
}

/// How one countdown ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum End {
    /// Its time is up.
    Over,
    /// Esc, the resident's `cancel`, or a resident that is gone.
    Cancelled,
    /// The resident sent another capture in its place.
    Replaced(Mode, After, u64),
}

/// What a countdown may use.
#[derive(Clone, Copy)]
pub(super) struct Setup {
    pub light: bool,
    /// Show the pill.
    pub visible: bool,
    /// Take Esc from the system. A scripted run never does.
    pub keys: bool,
    /// Listen to the resident, which may cancel the countdown or send another capture.
    pub standby: bool,
}

/// Counts down from the key press at `stamp` and says which capture to take, or `None` when the
/// user cancelled.
pub(super) fn run(
    mut seconds: u32,
    mut stamp: u64,
    clock: Clock,
    setup: Setup,
) -> ResultBox<Option<Order>> {
    let mut after = None;
    let lines = setup.standby.then(resident_lines);
    let mut pill = setup.visible.then(|| Pill::new(setup.light));
    loop {
        let total = delay::milliseconds(seconds)?;
        let escape = setup.keys.then(mdcap_capture::EscapeKey::register);
        if let Some(warning) = escape.as_ref().and_then(|key| key.warning()) {
            eprintln!("{warning}");
        }
        let end = count(
            total,
            || u64::from(clock.ms(stamp, clock.now())),
            |wait| Ok(next_event(wait)?),
            lines.as_ref(),
            |seconds, moved| {
                if let Some(pill) = &mut pill {
                    pill.show(seconds, total, moved);
                }
            },
        )?;
        drop(escape);
        let order = |mode, after, stamp| Some(Order { mode, after, stamp });
        match end {
            End::Cancelled => return Ok(None),
            End::Replaced(Mode::SelectAfterDelay(next), choice, qpc) => {
                (seconds, stamp, after) = (next, qpc, Some(choice));
            }
            End::Replaced(mode, choice, qpc) => {
                if let Some(pill) = pill.take() {
                    pill.close();
                }
                return Ok(order(mode, Some(choice), qpc));
            }
            End::Over => {
                if let Some(pill) = pill.take() {
                    pill.close();
                }
                return Ok(order(Mode::Select, after, clock.now()));
            }
        }
    }
}

/// The countdown itself: time, messages and the resident's lines come in as arguments.
/// `show` gets the seconds to show and whether the displays changed since the last call.
fn count(
    total_ms: u64,
    elapsed: impl Fn() -> u64,
    mut next: impl FnMut(Option<u32>) -> ResultBox<Event>,
    lines: Option<&Receiver<ToChild>>,
    mut show: impl FnMut(u32, bool),
) -> ResultBox<End> {
    let mut shown = None;
    let mut moved = false;
    loop {
        if let Some(lines) = lines {
            match lines.try_recv() {
                Ok(ToChild::Shot {
                    mode,
                    after,
                    hotkey_qpc,
                }) => return Ok(End::Replaced(mode, after, hotkey_qpc)),
                // Without a resident nobody would hear how the capture went, and nobody can
                // stop the countdown with its key.
                Ok(ToChild::Cancel | ToChild::Quit) | Err(TryRecvError::Disconnected) => {
                    return Ok(End::Cancelled);
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let Some(tick) = delay::tick(total_ms, elapsed()) else {
            return Ok(End::Over);
        };
        if moved || shown != Some(tick.seconds) {
            show(tick.seconds, std::mem::take(&mut moved));
            shown = Some(tick.seconds);
        }
        match next(Some(tick.wait_ms))? {
            Event::Key(Key::Escape) => return Ok(End::Cancelled),
            // The displays changed: the pill's corner may be somewhere else now.
            Event::Close => moved = true,
            _ => {}
        }
    }
}

/// Reads the resident's lines on a thread of their own. The channel closes at the end of the
/// input or at a line that is not the resident's.
fn resident_lines() -> Receiver<ToChild> {
    let (send, lines) = mpsc::channel();
    let wake = Wake::current();
    std::thread::spawn(move || {
        read_lines(io::stdin().lock(), &send, || wake.post());
        drop(send);
        wake.post();
    });
    lines
}

fn read_lines(input: impl BufRead, send: &mpsc::Sender<ToChild>, wake: impl Fn()) {
    for line in input.lines() {
        let Some(message) = line.ok().and_then(|line| ToChild::decode(&line).ok()) else {
            return;
        };
        // Once the countdown is over nobody listens, and nothing more can be asked of it.
        if send.send(message).is_err() {
            return;
        }
        wake();
    }
}

/// The pill on screen. A pill that cannot be shown is not worth the capture: the countdown
/// goes on without it and says so on standard error.
struct Pill {
    draw: Draw,
    window: Option<Notice>,
    corner: Option<Screen>,
}

impl Pill {
    fn new(light: bool) -> Self {
        Self {
            draw: Draw::system(
                !light && mdshared_ui::platform::system_is_dark(),
                mdshared_ui::platform::system_high_contrast(),
            ),
            window: None,
            corner: None,
        }
    }

    /// Shows the pill with the seconds left of `total` ms. The ring steps with the seconds, so
    /// nothing is drawn between them.
    fn show(&mut self, seconds: u32, total: u64, moved: bool) {
        if moved {
            self.corner = None;
        }
        let Some(screen) = self.corner.or_else(corner) else {
            eprintln!("countdown: no display for the pill");
            return;
        };
        self.corner = Some(screen);
        let left = f64::from(seconds) * 1000. / total.max(1) as f64;
        let Some(sprite) = self.draw.delay_pill(&screen, seconds, left as f32) else {
            return;
        };
        let tile = Tile {
            rect: sprite.rect,
            bgra: &sprite.bgra,
            serial: sprite.serial,
        };
        let result = match &self.window {
            Some(window) => window.opacity(&tile, 255),
            None => Notice::new(&tile).map(|window| self.window = Some(window)),
        };
        if let Some(window) = &self.window {
            // Every second is in the name, and only the start of the countdown is spoken.
            window.called(&words(seconds), str::is_empty);
        }
        if let Err(error) = result {
            eprintln!("countdown pill: {error}");
        }
    }

    /// Takes the pill off the screen and waits until the screen no longer shows it.
    fn close(self) {
        if self.window.is_some() {
            drop(self.window);
            mdcap_capture::wait_for_composition();
        }
    }
}

/// The pill's name for a screen reader.
fn words(seconds: u32) -> String {
    let unit = match seconds {
        1 => " second",
        0..60 => " seconds",
        _ => "",
    };
    format!(
        "mdcap: screenshot in {}{unit}. {NOTE}",
        delay::text(seconds)
    )
}

/// The display under the pointer.
fn corner() -> Option<Screen> {
    let displays = mdcap_capture::displays().ok()?;
    let at = mdcap_capture::pointer_position().unwrap_or(Pt::new(0, 0));
    let display = displays
        .iter()
        .find(|display| display.rect.contains(at))
        .or_else(|| displays.first())?;
    Some(Screen {
        rect: display.rect,
        work: work_area(display.rect),
        dpi: display.dpi,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn the_pill_is_named_after_the_time_that_is_left() {
        assert_eq!(words(5), "mdcap: screenshot in 5 seconds. Esc cancels");
        assert_eq!(words(1), "mdcap: screenshot in 1 second. Esc cancels");
        assert_eq!(words(65), "mdcap: screenshot in 1:05. Esc cancels");
    }

    /// Runs a countdown whose clock advances by every wait it asks for, except where an event
    /// comes sooner. Returns how it ended, when, and what was shown.
    fn drive(
        total: u64,
        events: &[(u64, Event)],
        lines: Option<&Receiver<ToChild>>,
    ) -> (End, u64, Vec<(u32, bool)>) {
        let now = Cell::new(0);
        let at = Cell::new(0);
        let shown = RefCell::new(Vec::new());
        let end = count(
            total,
            || now.get(),
            |wait| {
                let wake = now.get() + u64::from(wait.expect("a countdown always has a deadline"));
                Ok(match events.get(at.get()) {
                    Some(&(when, event)) if when <= wake => {
                        now.set(when);
                        at.set(at.get() + 1);
                        event
                    }
                    _ => {
                        now.set(wake);
                        Event::Wake
                    }
                })
            },
            lines,
            |seconds, moved| shown.borrow_mut().push((seconds, moved)),
        )
        .unwrap();
        (end, now.get(), shown.into_inner())
    }

    #[test]
    fn it_shows_each_second_once_and_ends_on_time() {
        let (end, at, shown) = drive(3_000, &[(100, Event::Wake), (1_500, Event::Wake)], None);
        assert_eq!((end, at), (End::Over, 3_000));
        assert_eq!(shown, [(3, false), (2, false), (1, false)]);
    }

    #[test]
    fn escape_and_the_residents_cancel_stop_it() {
        let (end, at, _) = drive(5_000, &[(1_200, Event::Key(Key::Escape))], None);
        assert_eq!((end, at), (End::Cancelled, 1_200));

        let (send, lines) = mpsc::channel();
        send.send(ToChild::Cancel).unwrap();
        assert_eq!(drive(5_000, &[], Some(&lines)).0, End::Cancelled);
    }

    #[test]
    fn a_resident_that_is_gone_ends_it_without_a_picture() {
        let (send, lines) = mpsc::channel();
        drop(send);
        assert_eq!(drive(5_000, &[], Some(&lines)).0, End::Cancelled);
    }

    #[test]
    fn another_capture_takes_its_place_with_its_own_press() {
        let (send, lines) = mpsc::channel();
        send.send(ToChild::Shot {
            mode: Mode::Window,
            after: After::Quiet,
            hotkey_qpc: 77,
        })
        .unwrap();
        assert_eq!(
            drive(5_000, &[], Some(&lines)).0,
            End::Replaced(Mode::Window, After::Quiet, 77)
        );
    }

    #[test]
    fn a_display_change_places_the_pill_again_and_the_count_goes_on() {
        let (end, at, shown) = drive(2_000, &[(300, Event::Close)], None);
        assert_eq!((end, at), (End::Over, 2_000));
        assert_eq!(shown, [(2, false), (2, true), (1, false)]);
    }

    #[test]
    fn the_residents_lines_arrive_until_one_is_not_its_own() {
        let (send, lines) = mpsc::channel();
        let text = format!(
            "{}{}nonsense\n{}",
            ToChild::Cancel.encode(),
            ToChild::Shot {
                mode: Mode::Select,
                after: After::Annotate,
                hotkey_qpc: 5
            }
            .encode(),
            ToChild::Quit.encode()
        );
        let woken = Cell::new(0);
        read_lines(text.as_bytes(), &send, || woken.set(woken.get() + 1));
        drop(send);
        let received: Vec<_> = lines.iter().collect();
        assert_eq!(received.len(), 2);
        assert_eq!(received[0], ToChild::Cancel);
        assert!(matches!(received[1], ToChild::Shot { hotkey_qpc: 5, .. }));
        assert_eq!(woken.get(), 2);
    }
}
