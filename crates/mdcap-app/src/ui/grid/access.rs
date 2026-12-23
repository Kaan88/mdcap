//! What a screen reader finds on the library page: the list, the header's buttons and the
//! tiles as one list with a selection. Positions are the layout's.

use mdcap_model::grid::Item;
use mdcap_model::grid::filter::{self, Kind};
use mdcap_model::ids::CaptureId;
use mdshared_ui::a11y::{self, Tree, accesskit::NodeId};
use mdshared_ui::gfx::Rect;

use super::commands::{self, Command};
use super::{AHEAD, Page, Part};

/// The tiles' list, by its author id.
const TILES: &str = "library-captures";

/// The same number for a capture in every frame, however the list is filtered or sorted.
pub(super) fn key(id: CaptureId) -> usize {
    ((id.time_ms() << 16) ^ id.seq()) as usize
}

impl Page {
    /// Adds the page to `tree` and returns its nodes, for the window's children.
    pub fn accessible(&self, tree: &mut Tree) -> Vec<NodeId> {
        let mut out = Vec::new();
        for &(part, r) in &self.controls {
            let Some((label, author)) = self.name(part) else {
                continue;
            };
            let id = a11y::id(&author);
            let node = match part {
                Part::Kind(_) | Part::Program(_) => {
                    let mut node = a11y::button(&label, &author, r, false);
                    node.set_selected(self.is_on(part));
                    node
                }
                Part::Title | Part::Sort | Part::More | Part::MorePrograms => {
                    a11y::menu_button(&label, &author, r, false, false)
                }
                _ => a11y::button(&label, &author, r, false),
            };
            tree.add(id, node);
            out.push(id);
        }
        if !self.listed.is_empty() {
            out.push(self.accessible_tiles(tree));
        }
        out
    }

    fn accessible_tiles(&self, tree: &mut Tree) -> NodeId {
        use a11y::accesskit::{Action, Node, Role};
        let list = a11y::id(TILES);
        let mut ids = Vec::new();
        for at in self.told() {
            let id = &self.listed[at];
            let Some(item) = self.item(*id) else { continue };
            let node_id = a11y::item_id(list, key(*id));
            let mut node = Node::new(Role::ListBoxOption);
            node.set_label(self.words(item));
            let shown = self.tile_rect(at).and_then(|r| {
                let whole = Rect::new(r.x, r.y, r.w, r.h + self.measures.caption);
                a11y::clip(whole, self.body)
            });
            if let Some(r) = shown {
                node.set_bounds(a11y::bounds(r));
            }
            node.set_position_in_set(at);
            node.set_selected(self.choice.contains(*id));
            for action in [Action::Click, Action::ScrollIntoView, Action::Focus] {
                node.add_action(action);
            }
            tree.add(node_id, node);
            ids.push(node_id);
        }
        let mut node = Node::new(Role::ListBox);
        node.set_label("Captures");
        node.set_author_id(TILES);
        node.set_bounds(a11y::bounds(self.body));
        node.set_multiselectable();
        node.set_size_of_set(self.listed.len());
        node.add_action(Action::Focus);
        node.set_children(ids);
        tree.add(list, node);
        list
    }

    /// The tiles the tree names: those in view, a row beyond, and the one the keyboard is on. A
    /// library can hold thousands; each says its place among all of them.
    pub(super) fn told(&self) -> impl Iterator<Item = usize> {
        let (top, bottom) = (self.offset, self.offset + self.body.h);
        let near = self.grid.visible(top - AHEAD, bottom + AHEAD);
        let cursor = self.choice.cursor_place(&self.listed);
        let cursor = cursor.filter(|at| !near.contains(at));
        let before = cursor.filter(|&at| at < near.start);
        let after = cursor.filter(|&at| at >= near.end);
        before.into_iter().chain(near).chain(after)
    }

    /// The node the keyboard is on.
    pub fn accessible_focus(&self) -> Option<NodeId> {
        match self.focus {
            Some(part) => self.name(part).map(|(_, author)| a11y::id(&author)),
            None => {
                let id = self.choice.cursor()?;
                Some(a11y::item_id(a11y::id(TILES), key(id)))
            }
        }
    }

    /// What a request to a node is about: a control, or a tile.
    pub fn accessible_part(&self, node: NodeId) -> Option<Part> {
        let control = self.controls.iter().find(|(part, _)| {
            self.name(*part)
                .is_some_and(|(_, author)| a11y::id(&author) == node)
        });
        control.map(|(part, _)| *part).or_else(|| {
            let list = a11y::id(TILES);
            let at = self
                .listed
                .iter()
                .position(|&id| a11y::item_id(list, key(id)) == node)?;
            Some(Part::Tile(at))
        })
    }

    /// Selects a tile a reader asked for and brings it into view.
    pub fn accessible_select(&mut self, at: usize) {
        self.choice.only(&self.listed, at);
        self.focus = None;
        self.reveal(at);
    }

    /// Puts the keyboard's place on a tile a reader moved to, and brings it into view.
    pub fn accessible_look(&mut self, at: usize) {
        self.choice.look_at(&self.listed, at);
        self.focus = None;
        self.reveal(at);
    }

    fn is_on(&self, part: Part) -> bool {
        match part {
            Part::Kind(kind) => self.filter.program.is_none() && self.filter.kind == kind,
            Part::Program(at) => {
                let name = self.counts.programs.get(at).map(|(name, _)| name);
                name.is_some() && self.filter.program.as_ref() == name
            }
            _ => false,
        }
    }

    /// "Weekly orders – Larkspur, Fennel, today 14:02, screenshot, annotated".
    pub(super) fn words(&self, item: &Item) -> String {
        let clock = item.clock();
        let when = match self.today.number() - item.date.number() {
            0 => format!("today {clock}"),
            1 => format!("yesterday {clock}"),
            _ => format!("{} {}, {clock}", item.date.long(), item.date.year),
        };
        let mut words = vec![
            filter::program(item).to_owned(),
            when,
            if item.recording {
                "recording"
            } else {
                "screenshot"
            }
            .to_owned(),
        ];
        if !item.title.trim().is_empty() {
            words.insert(0, item.title.clone());
        }
        words.extend(item.length().map(|length| format!("{length} long")));
        for (on, word) in [
            (item.hdr, "HDR"),
            (item.annotated, "annotated"),
            (item.starred, "starred"),
            (item.missing, "files missing"),
        ] {
            if on {
                words.push(word.into());
            }
        }
        words.join(", ")
    }

    /// A control's name and author id.
    fn name(&self, part: Part) -> Option<(String, String)> {
        let plain = |label: &str, author: &str| Some((label.to_owned(), author.to_owned()));
        match part {
            Part::Kind(kind) => Some((
                format!("{}, {}", kind.label(), self.counts.kind(kind)),
                format!("library-kind-{}", kind_name(kind)),
            )),
            Part::Program(at) => {
                let (name, count) = self.counts.programs.get(at)?;
                Some((
                    format!("{name}, {count}"),
                    format!("library-program-{name}"),
                ))
            }
            Part::MorePrograms => plain("More programs", "library-more-programs"),
            Part::Storage => plain("Library storage", "library-storage"),
            Part::Title => Some((
                format!("Show: {}", self.filter.title()),
                "library-filter".into(),
            )),
            Part::Sort => Some((
                format!("Sort: {}", self.sort.label()),
                "library-sort".into(),
            )),
            Part::Clear => plain("Clear the selection", "library-clear"),
            Part::Star => {
                let starred = self.all_starred(&self.selection());
                plain(commands::star_words(starred), "library-star")
            }
            Part::Delete => plain(Command::Delete.face().label, "library-delete"),
            Part::Drag => plain(Command::DragOut.face().label, "library-drag"),
            Part::SaveAs => plain(Command::SaveAs.face().label, "library-save-as"),
            Part::Copy => plain("Copy", "library-copy"),
            Part::More => plain("More", "library-more"),
            Part::Repair => plain("Repair library", "library-repair"),
            Part::ClearSearch => plain("Clear search", "library-clear-search"),
            Part::NewScreenshot => plain("New screenshot", "library-new-screenshot"),
            Part::Record => plain("Record", "library-record"),
            _ => None,
        }
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::All => "all",
        Kind::Screenshots => "screenshots",
        Kind::Recordings => "recordings",
        Kind::Starred => "starred",
        Kind::Annotated => "annotated",
    }
}
