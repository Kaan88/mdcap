//! Finding captures: what the library's page lists, for a kind, a program and a search.
//!
//! [`Index`] holds one [`Item`] a capture, with its texts already folded, so that a keystroke
//! costs one pass over them. A [`View`] says what is asked for (which captures, a [`Query`],
//! an order) and [`Index::list`] answers with a [`Listing`]: the capture ids in order and,
//! when nothing is searched, the groups by local day under the names of [`Heading`].
//!
//! **Everything is by capture id.** [`Index::refresh`] takes the library as it is now; ids that
//! are still there keep their place in the user's hands. [`Place`] is what the page wants kept
//! (the selection, the cursor, the capture its scrolling is anchored to) and
//! [`Listing::carry`] moves it from the old listing to the new one, to the nearest neighbour
//! where a capture has gone.
//!
//! **A delete that can still be undone** is [`Index::hide`]: the captures leave every listing
//! and count, nothing is written, and [`Index::unhide`] brings them back. The library deletes
//! them when the page says so, and no undo exists after that.
//!
//! ```
//! use mdcap_model::search::{Day, Filter, Index, Item, Query, View};
//!
//! // `items` comes from `mdcap_library::search_items`, `today` from `mdcap_library::today`.
//! fn keystroke(index: &mut Index, items: Vec<Item>, typed: &str, today: Day) {
//!     index.refresh(items);
//!     let view = View {
//!         filter: Filter::Screenshots,
//!         query: Query::parse(typed, today),
//!         ..View::default()
//!     };
//!     let listing = index.list(&view, today);
//!     println!("{} of {}", listing.ids.len(), listing.searched);
//!     for id in &listing.ids {
//!         let marks = index.marks(*id, &view.query);
//!         println!("{:?} {:?}", index.get(*id).map(|item| &item.title), marks.title);
//!     }
//! }
//! # keystroke(&mut Index::new(), Vec::new(), "larkspur 23/12", Day::default());
//! ```
//!
//! Deliberately not here: reading the library, the clock and the time zone (the caller passes
//! local days), any text for the screen beyond the headings' names as data, and layout.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::ids::CaptureId;

mod day;
mod fold;
mod query;

pub use day::{Day, Heading, Moment, When};
pub use fold::fold;
pub use query::{Marks, Query};

/// One capture as the library's page needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: CaptureId,
    /// When it was taken, in milliseconds since the Unix epoch: the order.
    pub time_ms: u64,
    /// The same moment in local time: the day it is grouped under and found by.
    pub taken: Moment,
    /// A recording; otherwise a screenshot.
    pub recording: bool,
    /// The source program's name; empty when it is not known.
    pub app: String,
    /// The window's title.
    pub title: String,
    pub starred: bool,
    pub annotated: bool,
    /// The size of the picture as it was confirmed, for its shape; zero when not known.
    pub width: u32,
    pub height: u32,
    /// A finished recording's length.
    pub duration_ms: Option<u64>,
    /// The bytes its files take, once they were measured.
    pub bytes: Option<u64>,
    /// The capture's folder is not there: it can be starred and deleted, nothing else.
    pub missing: bool,
}

impl Item {
    /// Width over height; a capture of no known size counts as 16:10.
    pub fn aspect(&self) -> f32 {
        if self.width == 0 || self.height == 0 {
            1.6
        } else {
            self.width as f32 / self.height as f32
        }
    }

    /// "0:41", "1:02:09" for a finished recording.
    pub fn length(&self) -> Option<String> {
        let seconds = self.duration_ms? / 1000;
        let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
        Some(if hours > 0 {
            format!("{hours}:{minutes:02}:{seconds:02}")
        } else {
            format!("{minutes}:{seconds:02}")
        })
    }
}

/// Which kind of capture the page lists.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Screenshots,
    Recordings,
    Starred,
    Annotated,
}

impl Filter {
    /// Every filter, in the order of the page's list.
    pub const ALL: [Filter; 5] = [
        Filter::All,
        Filter::Screenshots,
        Filter::Recordings,
        Filter::Starred,
        Filter::Annotated,
    ];

    /// Whether the filter lets this capture through.
    pub fn holds(self, item: &Item) -> bool {
        match self {
            Filter::All => true,
            Filter::Screenshots => !item.recording,
            Filter::Recordings => item.recording,
            Filter::Starred => item.starred,
            Filter::Annotated => item.annotated,
        }
    }
}

/// The order of the page.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Newest,
    Oldest,
    /// By the bytes on disk; captures that were not measured yet come last, newest first.
    Largest,
}

/// What the page asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub filter: Filter,
    /// A [`Program::key`], or `None` for every program.
    pub program: Option<String>,
    pub query: Query,
    pub sort: Sort,
}

/// A source program with captures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// Its folded name, which stays the same across refreshes and spellings.
    pub key: String,
    /// The name as its newest capture has it.
    pub name: String,
    pub count: usize,
}

/// How many captures each filter lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts([usize; Filter::ALL.len()]);

impl Counts {
    /// The number of captures this filter lists.
    pub fn of(&self, filter: Filter) -> usize {
        self.0[filter as usize]
    }
}

/// What the library takes on disk, as far as it was measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Storage {
    pub bytes: u64,
    /// The captures whose files were not measured yet.
    pub unmeasured: usize,
}

/// A run of a listing under one heading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub heading: Heading,
    /// The positions in [`Listing::ids`].
    pub range: Range<usize>,
}

/// Splits days that are in order of time, either way round, into the runs of one heading.
pub fn groups(days: impl IntoIterator<Item = Day>, today: Day) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for (at, day) in days.into_iter().enumerate() {
        let heading = Heading::of(day, today);
        match groups.last_mut() {
            Some(group) if group.heading == heading => group.range.end = at + 1,
            _ => groups.push(Group {
                heading,
                range: at..at + 1,
            }),
        }
    }
    groups
}

/// The captures a view shows, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub ids: Vec<CaptureId>,
    /// The days, covering every capture in order. Empty while searching and under
    /// [`Sort::Largest`], where the captures are one flow and name their own day ([`When`]).
    pub groups: Vec<Group>,
    /// How many captures the filter and the program hold without the search: the 214 of
    /// "5 of 214".
    pub searched: usize,
}

/// What the page keeps while its listing changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub selected: Vec<CaptureId>,
    /// The capture the keyboard is on.
    pub cursor: Option<CaptureId>,
    /// The capture that holds the scroll position, usually the first one in view. The page
    /// keeps the distance of its tile from the top beside it.
    pub anchor: Option<CaptureId>,
}

impl Listing {
    /// Where a capture is in the listing.
    pub fn position(&self, id: CaptureId) -> Option<usize> {
        self.ids.iter().position(|other| *other == id)
    }

    /// Moves a place from the listing it was made on to this one.
    ///
    /// Selected captures that are not listed any more are let go. The cursor and the anchor
    /// go to the next capture of the old listing that is still listed, or else to the last
    /// one before it, so that after a delete the keyboard and the page stay where they were.
    pub fn carry(&self, old: &Listing, place: &Place) -> Place {
        let listed: HashSet<CaptureId> = self.ids.iter().copied().collect();
        let nearest = |id: CaptureId| {
            if listed.contains(&id) {
                return Some(id);
            }
            let (before, after) = old.ids.split_at(old.position(id)?);
            after
                .iter()
                .chain(before.iter().rev())
                .copied()
                .find(|other| listed.contains(other))
        };
        Place {
            selected: place
                .selected
                .iter()
                .copied()
                .filter(|id| listed.contains(id))
                .collect(),
            cursor: place.cursor.and_then(nearest),
            anchor: place.anchor.and_then(nearest),
        }
    }
}

#[derive(Clone, Debug)]
struct Row {
    item: Item,
    /// The folded texts, which is what a query is compared with.
    app: String,
    title: String,
    date: (i32, u32, u32),
}

/// The library's captures, ready to be listed and searched.
#[derive(Clone, Debug, Default)]
pub struct Index {
    /// Newest first.
    rows: Vec<Row>,
    at: HashMap<CaptureId, usize>,
    hidden: HashSet<CaptureId>,
}

impl Index {
    /// An index with no captures.
    pub fn new() -> Index {
        Index::default()
    }

    /// Takes the library as it is now, in any order, and says whether anything changed.
    ///
    /// A capture that is already here with the same texts is not folded again. One that comes
    /// without its size keeps the size it had, unless its files are known to be others since: a
    /// recording was finished, annotations were added or removed, the folder went or came back.
    /// Hidden captures stay hidden for as long as the library has them.
    pub fn refresh(&mut self, items: impl IntoIterator<Item = Item>) -> bool {
        let mut old: Vec<Option<Row>> = std::mem::take(&mut self.rows)
            .into_iter()
            .map(Some)
            .collect();
        let before = old.len();
        let mut same = 0;
        let mut rows: Vec<Row> = items
            .into_iter()
            .map(|mut item| {
                let known = self.at.get(&item.id).and_then(|at| old[*at].take());
                let date = item.taken.day.date();
                match known {
                    Some(row) => {
                        let files = |item: &Item| (item.duration_ms, item.annotated, item.missing);
                        if item.bytes.is_none() && files(&item) == files(&row.item) {
                            item.bytes = row.item.bytes;
                        }
                        same += usize::from(row.item == item);
                        let app = if row.item.app == item.app {
                            row.app
                        } else {
                            fold(&item.app)
                        };
                        let title = if row.item.title == item.title {
                            row.title
                        } else {
                            fold(&item.title)
                        };
                        Row {
                            app,
                            title,
                            date,
                            item,
                        }
                    }
                    None => Row {
                        app: fold(&item.app),
                        title: fold(&item.title),
                        date,
                        item,
                    },
                }
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse((row.item.time_ms, row.item.id)));
        self.at = rows
            .iter()
            .enumerate()
            .map(|(at, row)| (row.item.id, at))
            .collect();
        self.rows = rows;
        self.hidden.retain(|id| self.at.contains_key(id));
        same != before || self.rows.len() != before
    }

    /// The capture with this id, hidden or not.
    pub fn get(&self, id: CaptureId) -> Option<&Item> {
        self.at.get(&id).map(|at| &self.rows[*at].item)
    }

    /// Shows a star at once, before the library is read again.
    pub fn set_starred(&mut self, ids: &[CaptureId], starred: bool) {
        for id in ids {
            if let Some(at) = self.at.get(id) {
                self.rows[*at].item.starred = starred;
            }
        }
    }

    /// Notes the bytes a capture's files take.
    pub fn set_bytes(&mut self, id: CaptureId, bytes: u64) {
        if let Some(at) = self.at.get(&id) {
            self.rows[*at].item.bytes = Some(bytes);
        }
    }

    /// Takes captures out of every listing and count until [`Index::unhide`], while their
    /// delete can still be undone. Nothing is deleted by it.
    pub fn hide(&mut self, ids: &[CaptureId]) {
        self.hidden
            .extend(ids.iter().filter(|id| self.at.contains_key(id)));
    }

    /// Shows hidden captures again.
    pub fn unhide(&mut self, ids: &[CaptureId]) {
        for id in ids {
            self.hidden.remove(id);
        }
    }

    /// The hidden captures, newest first.
    pub fn hidden(&self) -> Vec<CaptureId> {
        let mut ids: Vec<CaptureId> = self.hidden.iter().copied().collect();
        ids.sort_by_key(|id| self.at.get(id));
        ids
    }

    fn shown(&self) -> impl DoubleEndedIterator<Item = &Row> {
        self.rows
            .iter()
            .filter(|row| self.hidden.is_empty() || !self.hidden.contains(&row.item.id))
    }

    /// How many captures each filter lists, over every program.
    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for row in self.shown() {
            for filter in Filter::ALL {
                counts.0[filter as usize] += usize::from(filter.holds(&row.item));
            }
        }
        counts
    }

    /// The programs with captures under this filter, most captures first, then by name.
    /// Captures of an unknown program are in none.
    pub fn programs(&self, filter: Filter) -> Vec<Program> {
        let mut programs: HashMap<&str, (&str, usize)> = HashMap::new();
        for row in self.shown() {
            if !row.app.is_empty() && filter.holds(&row.item) {
                programs
                    .entry(row.app.as_str())
                    .or_insert((row.item.app.as_str(), 0))
                    .1 += 1;
            }
        }
        let mut programs: Vec<Program> = programs
            .into_iter()
            .map(|(key, (name, count))| Program {
                key: key.into(),
                name: name.into(),
                count,
            })
            .collect();
        programs.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
        programs
    }

    /// What the shown captures take on disk.
    pub fn storage(&self) -> Storage {
        let mut storage = Storage::default();
        for row in self.shown() {
            match row.item.bytes {
                Some(bytes) => storage.bytes = storage.bytes.saturating_add(bytes),
                None => storage.unmeasured += 1,
            }
        }
        storage
    }

    /// The captures a view shows. `today` is the local day, for the headings.
    pub fn list(&self, view: &View, today: Day) -> Listing {
        let mut searched = 0;
        let mut rows: Vec<&Row> = self
            .shown()
            .filter(|row| {
                view.filter.holds(&row.item)
                    && view
                        .program
                        .as_deref()
                        .is_none_or(|program| program == row.app)
            })
            .inspect(|_| searched += 1)
            .filter(|row| view.query.matches(&row.app, &row.title, row.date))
            .collect();
        match view.sort {
            Sort::Newest => {}
            Sort::Oldest => rows.reverse(),
            Sort::Largest => rows.sort_by_key(|row| std::cmp::Reverse(row.item.bytes)),
        }
        let groups = if view.query.is_empty() && view.sort != Sort::Largest {
            groups(rows.iter().map(|row| row.item.taken.day), today)
        } else {
            Vec::new()
        };
        Listing {
            ids: rows.iter().map(|row| row.item.id).collect(),
            groups,
            searched,
        }
    }

    /// Where a capture's texts match the query, for the marks in its tile. Asked for the
    /// tiles in view, not for the whole listing.
    pub fn marks(&self, id: CaptureId, query: &Query) -> Marks {
        self.at.get(&id).map_or_else(Marks::default, |at| {
            let row = &self.rows[*at];
            query.marks(&row.item.app, &row.item.title, row.date)
        })
    }
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
