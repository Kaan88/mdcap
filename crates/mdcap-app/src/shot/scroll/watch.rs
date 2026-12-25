//! The thread that watches the region: it copies it, joins what it sees and stores the rows
//! that are settled. The interface's thread only reads how far it got.

use std::{
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use mdcap_capture::{RegionCopy, Wake};
use mdcap_library::scroll::Rows;
use mdcap_model::{
    geom::Rect,
    join::{Joiner, Limits, Mini, Step},
    scroll::Watch,
};

/// The time from one copy to the next while the page moves, and once it has rested a while.
const PACE: Duration = Duration::from_millis(33);
const RESTING_PACE: Duration = Duration::from_millis(66);
const RESTS_AFTER: Duration = Duration::from_secs(1);
/// How long the screen may refuse to be copied, as it does while Windows asks for consent.
const REFUSED_FOR: Duration = Duration::from_secs(20);

/// The joined page as the watcher leaves it.
pub(in crate::shot) struct Page {
    pub joiner: Joiner,
    pub rows: Rows,
    /// Why the last rows could not be stored, if they could not.
    pub not_stored: Option<String>,
    /// Windows refused the last copy, so even a successful earlier join is incomplete.
    pub missed_last: bool,
}

/// How far the watcher got.
pub(super) struct Seen {
    pub watch: Watch,
    pub mini: Mini,
    /// The page's height, and its row at the top of the region.
    pub rows: usize,
    pub place: i64,
    /// Rises with every picture that shows another place or more of the page.
    pub moved: u64,
}

pub(super) struct Watcher {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Seen>>,
    thread: Option<JoinHandle<Result<Page, String>>>,
}

impl Watcher {
    /// Starts watching. `strip` is the width of the small picture, and `wake` is posted when
    /// there is something new to show, and at the end.
    pub fn start(region: Rect, rows: Rows, strip: usize, wake: Wake) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Seen {
            watch: Watch::default(),
            mini: Mini::new(strip, region.w as usize),
            rows: 0,
            place: 0,
            moved: 0,
        }));
        let thread = {
            let (stop, seen) = (Arc::clone(&stop), Arc::clone(&seen));
            thread::spawn(move || {
                let result = watch(region, rows, &stop, &seen, wake);
                wake.post();
                result
            })
        };
        Self {
            stop,
            seen,
            thread: Some(thread),
        }
    }

    pub fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether it ended by itself, which it only does when it cannot go on.
    pub fn ended(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Takes one last picture and answers the page.
    pub fn finish(mut self) -> Result<Page, String> {
        self.stop.store(true, Ordering::Release);
        self.thread
            .take()
            .ok_or("The page is gone")?
            .join()
            .map_err(|_| "The joining stopped")?
    }
}

impl Drop for Watcher {
    /// A capture that is given up takes its rows with it, before anything else goes on.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn watch(
    region: Rect,
    mut rows: Rows,
    stop: &AtomicBool,
    seen: &Mutex<Seen>,
    wake: Wake,
) -> Result<Page, String> {
    let mut copy = RegionCopy::new(region).map_err(|e| e.to_string())?;
    let mut joiner = Joiner::new(region.w as usize, region.h as usize, Limits::PRODUCT)
        .ok_or("The region cannot be joined")?;
    let began = Instant::now();
    let mut last_move = began;
    let mut refused: Option<Instant> = None;
    loop {
        let started = Instant::now();
        // The picture after the request to stop is the last one, so what was on screen when
        // the user pressed Enter is in the page.
        let last = stop.load(Ordering::Acquire);
        let picture = match copy.take() {
            Ok(picture) => picture,
            Err(error) => {
                let since = *refused.get_or_insert(started);
                if last || since.elapsed() > REFUSED_FOR {
                    if joiner.rows() == 0 {
                        return Err(error.to_string());
                    }
                    break;
                }
                thread::sleep(RESTING_PACE);
                continue;
            }
        };
        refused = None;
        let before = joiner.place();
        let step = joiner.push(picture);
        let moved = matches!(step, Step::Joined(_)) || joiner.place() != before;
        if moved {
            last_move = started;
        }
        let stored = if joiner.settled().is_empty() {
            Ok(())
        } else {
            rows.append(joiner.settled())
        };
        {
            let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
            let phase = seen.watch.phase();
            seen.watch.step(step, began.elapsed().as_millis() as u64);
            seen.mini.update(&joiner);
            seen.rows = joiner.rows();
            seen.place = joiner.place();
            seen.moved += u64::from(moved);
            if stored.is_err() {
                seen.watch.not_stored();
            }
            if moved || !joiner.changed().is_empty() || seen.watch.phase() != phase {
                wake.post();
            }
        }
        if let Err(error) = stored {
            // The rows not stored are still in the joiner, so the page is whole up to here.
            // Nothing more is taken, and the user ends it.
            while !stop.load(Ordering::Acquire) {
                thread::sleep(RESTING_PACE);
            }
            return Ok(Page {
                joiner,
                rows,
                not_stored: Some(error.to_string()),
                missed_last: false,
            });
        }
        joiner.took_settled();
        if last {
            break;
        }
        let pace = if last_move.elapsed() > RESTS_AFTER {
            RESTING_PACE
        } else {
            PACE
        };
        thread::sleep(pace.saturating_sub(started.elapsed()));
    }
    Ok(Page {
        joiner,
        rows,
        not_stored: None,
        missed_last: refused.is_some(),
    })
}
