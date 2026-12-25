//! A scrolling capture, from `S` on a selection to the choice of what to do with the page.
//!
//! The overlay lets go of the desktop: its windows are hidden and its keys and its wheel hook
//! are given back, so the user scrolls the program itself, as at any other time. A thread
//! ([`watch`]) copies the region again and again and joins what it sees
//! ([`mdcap_model::join`]). This side shows how far it got ([`view`]) and waits for Enter or
//! Esc. The windows it shows are never active and are left out of screen copies.
//!
//! When the page is done the library's thread stores it as the capture's picture
//! ([`finish`]), and only then is it shown whole and offered ([`result`]). Until that moment
//! the capture is the ordinary one that was on disk before the overlay came up.

mod finish;
mod result;
#[cfg(test)]
mod tests;
mod view;
mod watch;

use std::{
    sync::mpsc::{self, TryRecvError},
    time::Instant,
};

use mdcap_capture::{
    Event, HINT_ARROW, HINT_SOUND, Key, Overlay, ScrollKeys, Wake, WheelError, WheelTarget,
    next_event, pin_at, pointer_position, wait_for_composition,
};
use mdcap_draw::{Draw, scroll::Scroll as BarKey};
use mdcap_library::scroll::Rows;
use mdcap_model::{
    geom::{Pt, Rect},
    scroll::{Auto, Phase, Stopped, Turn, refusal},
};

use super::{Action, Aim, Request, Requests, ResultBox};
pub(super) use finish::{Finished, Ready, commit, deliver};
use view::{Bar, View};
use watch::{Page, Watcher};

/// What this side asks of the thread that owns the library.
pub(super) enum Ask {
    /// A file for the rows of a page this wide.
    Rows(usize, mpsc::Sender<Result<Rows, String>>),
    /// The page is joined: make it the capture's picture.
    Commit(Box<Finished>, mpsc::Sender<Result<Ready, String>>),
}

/// How a scrolling capture was left.
pub(super) enum Left {
    /// The overlay is back as it was, with something to say about it.
    Back(Option<String>),
    /// The page is the capture's picture, and this is to be done with it.
    Page(Action),
    /// The displays changed before anything was scrolled.
    DisplaysChanged,
}

/// Whether this event asks for a scrolling capture.
pub(super) fn asked(event: Event) -> bool {
    matches!(event, Event::Key(Key::Unavailable(HINT_SOUND)))
}

/// Waits for the next event, for as many milliseconds as it is given.
pub(super) type Input<'i> = &'i mut dyn FnMut(Option<u32>) -> ResultBox<Event>;

/// What a scrolling capture needs of the overlay's loop.
pub(super) struct Host<'a> {
    pub request: &'a Requests<'a>,
    /// What the library's thread says about the text it was given to copy.
    pub deliveries: &'a mpsc::Receiver<(String, Instant)>,
    /// `Enter` on the finished page opens it in the editor.
    pub open_editor: bool,
    /// The system's keys may be taken, which a scripted run does not do.
    pub keys: bool,
}

/// Runs one scrolling capture of the selection.
pub(super) fn run(
    overlay: &mut Overlay<'_>,
    aim: &mut Aim<'_>,
    draw: &mut Draw,
    host: &Host<'_>,
    input: Input<'_>,
) -> ResultBox<Left> {
    let request = host.request;
    let Some(region) = aim.selection.rect() else {
        return Ok(Left::Back(Some(
            "Select the area that scrolls first".into(),
        )));
    };
    let displays: Vec<Rect> = aim.displays.iter().map(|d| d.rect).collect();
    let refused = if aim.repeat.as_ref().is_some_and(|r| r.pieces.len() > 1) {
        Some("A selection in several pieces cannot be scrolled")
    } else {
        refusal(region, &displays)
    };
    let (None, Some(display)) = (refused, aim.control_display(region)) else {
        return Ok(Left::Back(refused.map(String::from)));
    };
    let library = |ask| {
        request
            .sender
            .send(Request::Scroll(ask))
            .map_err(|_| "The library worker stopped")
    };
    let failed = |what: &str, error: String| {
        request.log(format!("Scrolling capture: {error}"));
        Ok(Left::Back(Some(what.into())))
    };
    let (reply, answer) = mpsc::channel();
    library(Ask::Rows(region.w as usize, reply))?;
    let mut changed = false;
    let rows = match wait(&answer, &mut changed)? {
        Ok(rows) => rows,
        Err(error) => return failed("The page cannot be stored", error),
    };

    if changed {
        return Ok(Left::DisplaysChanged);
    }

    // What is under the overlay moves from here on, so the scan of its controls is over.
    aim.close_elements();
    let suspended = overlay.suspend();
    wait_for_composition();
    let held = host.keys.then(ScrollKeys::register);
    for warning in held.iter().flat_map(ScrollKeys::warnings) {
        request.log(warning.clone());
    }
    let mut view = View::new(draw, region, display);
    let ended = follow(region, rows, &mut view, input)?;
    let (page, automatic) = match ended {
        Ended::Cancelled => {
            drop((view, held));
            overlay.resume(suspended)?;
            return Ok(Left::Back(None));
        }
        Ended::Failed(error) => {
            drop((view, held));
            overlay.resume(suspended)?;
            return failed("The screen could not be copied", error);
        }
        Ended::Done {
            page,
            automatic,
            displays_changed,
        } => {
            changed = displays_changed;
            (page, automatic)
        }
    };
    let rows = page.joiner.rows();
    if changed && rows == region.h as usize {
        return Ok(Left::DisplaysChanged);
    }
    request.log(format!(
        "scrolling rows={rows} automatic={automatic} last={:?} not_stored={:?} missed_last={}",
        page.joiner.step(),
        page.not_stored,
        page.missed_last
    ));
    let (reply, answer) = mpsc::channel();
    library(Ask::Commit(
        Box::new(Finished {
            region,
            page: *page,
            automatic,
            room: result::room(display),
        }),
        reply,
    ))?;
    // The bar says so, and Enter and Esc stay away from the program, until it is on disk.
    let stored = wait(&answer, &mut changed)?;
    drop((view, held));
    if changed {
        // The overlay does not fit the displays any more. What was stored is in the library.
        return Ok(match stored {
            Ok(ready) => {
                if let Some(cut) = ready.cut {
                    request.log(format!("Scrolling capture: {}", cut.words()));
                }
                Left::Page(Action::Keep)
            }
            Err(error) => {
                request.log(format!("Scrolling capture: {error}"));
                Left::DisplaysChanged
            }
        });
    }
    overlay.resume(suspended)?;
    match stored {
        Ok(ready) => {
            result::choose(overlay, draw, host, (display, &displays), ready, input).map(Left::Page)
        }
        Err(error) => failed("The page could not be stored", error),
    }
}

/// Waits for the library's thread and serves this thread's messages meanwhile. A change of
/// the displays is kept for later.
fn wait<T>(answer: &mpsc::Receiver<T>, changed: &mut bool) -> ResultBox<T> {
    loop {
        match answer.try_recv() {
            Ok(value) => return Ok(value),
            Err(TryRecvError::Disconnected) => return Err("The library worker stopped".into()),
            Err(TryRecvError::Empty) => {
                *changed |= matches!(next_event(Some(50))?, Event::Close);
            }
        }
    }
}

/// How the watching ended.
enum Ended {
    Done {
        page: Box<Page>,
        /// mdcap turned the wheel at least once.
        automatic: bool,
        displays_changed: bool,
    },
    Cancelled,
    Failed(String),
}

/// Watches the region until the user ends it.
fn follow(region: Rect, rows: Rows, view: &mut View<'_>, input: Input<'_>) -> ResultBox<Ended> {
    let watcher = Watcher::start(region, rows, view.small_width(), Wake::current());
    let began = Instant::now();
    let now = || began.elapsed().as_millis() as u64;
    let mut auto: Option<(Auto, WheelTarget)> = None;
    let mut automatic = false;
    let mut note = None;
    let mut moved = 0;
    loop {
        if watcher.ended() {
            return Ok(match watcher.finish() {
                Ok(page) => Ended::Done {
                    page: Box::new(page),
                    automatic,
                    displays_changed: false,
                },
                Err(error) => Ended::Failed(error),
            });
        }
        let phase = {
            let seen = view.take(&watcher.seen());
            let phase = seen.phase;
            if seen.moved != moved {
                moved = seen.moved;
                match &mut auto {
                    Some((auto, _)) => auto.moved(now()),
                    None => note = None,
                }
            }
            let said = note.filter(|_| !phase.trouble() && !phase.over());
            view.show(
                &seen,
                Bar {
                    words: said.unwrap_or(phase.words()),
                    usual: said.is_none() && matches!(phase, Phase::Ready | Phase::Joining),
                    trouble: phase.trouble(),
                    auto: auto.is_some(),
                    busy: false,
                },
            );
            phase
        };
        let mut patience = 200;
        if let Some((turning, target)) = &mut auto {
            let stopped = match turning.next(now(), pointer_position().unwrap_or_default(), phase) {
                Turn::Wait(ms) => {
                    patience = ms.clamp(1, patience);
                    None
                }
                Turn::Down => match target.turn_down() {
                    Ok(()) => {
                        automatic = true;
                        None
                    }
                    Err(WheelError::Window) => Some(Stopped::Window),
                    Err(WheelError::Refused) => Some(Stopped::Refused),
                },
                Turn::Stop(why) => Some(why),
            };
            if let Some(why) = stopped {
                auto = None;
                // A window that never moved is one that does not read such messages.
                note = Some(match why {
                    Stopped::End if moved == 0 => Stopped::Refused.words(),
                    why => why.words(),
                });
                continue;
            }
        }
        let event = input(Some(patience))?;
        let key = match event {
            Event::Key(Key::Enter) => Some(BarKey::Done),
            Event::Key(Key::Escape | Key::Close) => Some(BarKey::Close),
            Event::Key(Key::Unavailable(HINT_ARROW)) => Some(BarKey::Auto),
            Event::Move(at, ..) => {
                view.moved(at);
                None
            }
            Event::Down(at, _) => {
                view.down(at);
                None
            }
            Event::Up(at, _) => view.up(at),
            // The displays changed, so the region is not where it was.
            Event::Close => {
                return Ok(done(watcher, automatic, true));
            }
            _ => {
                view.pointer_at(pointer_position());
                None
            }
        };
        match key {
            None => {}
            Some(BarKey::Close) => return Ok(Ended::Cancelled),
            Some(BarKey::Done) => {
                view.say(Bar {
                    words: "Storing the page\u{2026}",
                    usual: false,
                    trouble: false,
                    auto: false,
                    busy: true,
                });
                return Ok(done(watcher, automatic, false));
            }
            Some(BarKey::Auto) if auto.take().is_some() => note = None,
            Some(BarKey::Auto) => {
                let middle = Pt::new(region.x + region.w / 2, region.y + region.h / 2);
                match WheelTarget::at(middle) {
                    Some(target) if phase != Phase::Full => {
                        let mouse = pointer_position().unwrap_or_default();
                        auto = Some((Auto::start(mouse), target));
                        note = None;
                    }
                    // The turns would zoom the pin and leave the page under it where it is.
                    None if pin_at(middle) => {
                        note = Some("A pin is in the way \u{b7} Move it aside");
                    }
                    _ => note = Some("There is nothing to scroll here"),
                }
            }
        }
    }
}

fn done(watcher: Watcher, automatic: bool, displays_changed: bool) -> Ended {
    match watcher.finish() {
        Ok(page) => Ended::Done {
            page: Box::new(page),
            automatic,
            displays_changed,
        },
        Err(error) => Ended::Failed(error),
    }
}
