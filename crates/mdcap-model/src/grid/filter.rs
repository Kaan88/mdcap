//! What the library's list at the left chooses, how many captures each of its rows stands for,
//! and the order of the grid.

use std::collections::HashMap;

use super::Item;

/// The first rows of the list. One is always chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    #[default]
    All,
    Screenshots,
    Recordings,
    Starred,
    Annotated,
}

impl Kind {
    pub const EVERY: [Kind; 5] = [
        Kind::All,
        Kind::Screenshots,
        Kind::Recordings,
        Kind::Starred,
        Kind::Annotated,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::All => "All captures",
            Kind::Screenshots => "Screenshots",
            Kind::Recordings => "Recordings",
            Kind::Starred => "Starred",
            Kind::Annotated => "Annotated",
        }
    }

    fn has(self, item: &Item) -> bool {
        match self {
            Kind::All => true,
            Kind::Screenshots => !item.recording,
            Kind::Recordings => item.recording,
            Kind::Starred => item.starred,
            Kind::Annotated => item.annotated,
        }
    }
}

/// What is listed: a kind, narrowed to one program when one is chosen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub kind: Kind,
    pub program: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Newest,
    Oldest,
    Largest,
}

impl Sort {
    pub const EVERY: [Sort; 3] = [Sort::Newest, Sort::Oldest, Sort::Largest];

    pub fn label(self) -> &'static str {
        match self {
            Sort::Newest => "Newest first",
            Sort::Oldest => "Oldest first",
            Sort::Largest => "Largest first",
        }
    }
}

/// How a capture that names no program is listed.
pub const NO_PROGRAM: &str = "No program";

/// The name a capture's program goes by in the grid.
pub fn program(item: &Item) -> &str {
    let name = item.program.trim();
    if name.is_empty() { NO_PROGRAM } else { name }
}

impl Filter {
    pub fn has(&self, item: &Item) -> bool {
        self.kind.has(item)
            && self
                .program
                .as_deref()
                .is_none_or(|wanted| wanted == program(item))
    }

    /// The header's title.
    pub fn title(&self) -> &str {
        self.program.as_deref().unwrap_or(self.kind.label())
    }

    /// The places of the listed items in `items`, which are newest first.
    pub fn order(&self, items: &[Item], sort: Sort) -> Vec<usize> {
        let mut order: Vec<usize> = (0..items.len()).filter(|&i| self.has(&items[i])).collect();
        match sort {
            Sort::Newest => {}
            Sort::Oldest => order.reverse(),
            Sort::Largest => order.sort_by_key(|&i| std::cmp::Reverse(items[i].bytes)),
        }
        order
    }
}

/// The counts beside the list's rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    kinds: [usize; 5],
    /// The programs with a capture of the chosen kind, those with most captures first, and how
    /// many of that kind each has. The order does not depend on the kind.
    pub programs: Vec<(String, usize)>,
}

impl Counts {
    pub fn of(items: &[Item], chosen: Kind) -> Counts {
        let mut kinds = [0; 5];
        let mut programs: HashMap<&str, (usize, usize)> = HashMap::new();
        for item in items {
            for (count, kind) in kinds.iter_mut().zip(Kind::EVERY) {
                *count += usize::from(kind.has(item));
            }
            let entry = programs.entry(program(item)).or_default();
            entry.0 += 1;
            entry.1 += usize::from(chosen.has(item));
        }
        let mut programs: Vec<_> = programs.into_iter().collect();
        programs.sort_by(|(a, x), (b, y)| y.0.cmp(&x.0).then_with(|| a.cmp(b)));
        Counts {
            kinds,
            programs: programs
                .into_iter()
                .filter(|(_, (_, here))| *here > 0)
                .map(|(name, (_, here))| (name.to_owned(), here))
                .collect(),
        }
    }

    pub fn kind(&self, kind: Kind) -> usize {
        self.kinds[kind as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::super::{days::Date, sample};
    use super::*;

    fn library() -> Vec<Item> {
        let day = Date::new(2026, 12, 23);
        let mut items: Vec<Item> = [
            "Fennel",
            "Codewright",
            "Reel",
            "Fennel",
            "Fennel",
            "",
            "Codewright",
        ]
        .iter()
        .enumerate()
        .map(|(i, app)| sample(100 - i as u64, app, "x", day))
        .collect();
        items[1].starred = true;
        items[2].recording = true;
        items[3].annotated = true;
        items[4].recording = true;
        items[6].bytes = 1_000;
        items
    }

    #[test]
    fn a_program_narrows_the_kind() {
        let items = library();
        let mut filter = Filter::default();
        assert_eq!(filter.order(&items, Sort::Newest).len(), 7);
        assert_eq!(filter.title(), "All captures");
        filter.program = Some("Fennel".into());
        assert_eq!(filter.order(&items, Sort::Newest), [0, 3, 4]);
        assert_eq!(filter.title(), "Fennel");
        filter.kind = Kind::Screenshots;
        assert_eq!(filter.order(&items, Sort::Oldest), [3, 0]);
        filter = Filter {
            kind: Kind::All,
            program: Some(NO_PROGRAM.into()),
        };
        assert_eq!(filter.order(&items, Sort::Newest), [5]);
    }

    #[test]
    fn the_counts_say_what_choosing_a_row_would_list() {
        let items = library();
        for kind in Kind::EVERY {
            let counts = Counts::of(&items, kind);
            let listed = |program: Option<String>| {
                Filter { kind, program }.order(&items, Sort::Newest).len()
            };
            assert_eq!(counts.kind(kind), listed(None));
            for (name, count) in &counts.programs {
                assert_eq!(*count, listed(Some(name.clone())), "{kind:?} {name}");
            }
        }
        let names: Vec<_> = Counts::of(&items, Kind::All)
            .programs
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["Fennel", "Codewright", NO_PROGRAM, "Reel"]);
        // A program with nothing of the kind is left out, the others keep their order.
        assert_eq!(
            Counts::of(&items, Kind::Recordings).programs,
            [("Fennel".into(), 1), ("Reel".into(), 1)]
        );
    }

    #[test]
    fn largest_first_goes_by_the_space_a_capture_takes() {
        let items = library();
        assert_eq!(Filter::default().order(&items, Sort::Largest)[0], 6);
    }
}
