//! What a screen reader finds in a view of one capture: the strip as a list, the command bar,
//! the picture, the dock as a toolbar with its tools as radio buttons, the zoom control and an
//! open menu. The rectangles are those that are drawn and hit; the names are the
//! commands' and the tools' own.

use super::*;
use crate::annotation::{Command as Edit, DockKey};
use mdshared_ui::a11y::{
    self, Tree,
    accesskit::{Action, ActionRequest, Node, NodeId, Role, Toggled},
};
use viewer::Hit;

const STRIP: &str = "captures";

/// The node of a thing of the view.
fn node(hit: Hit) -> NodeId {
    a11y::id(&author(hit))
}

pub(super) fn author(hit: Hit) -> String {
    match hit {
        Hit::Strip(captures::Hit::Library) => "library".into(),
        Hit::Strip(captures::Hit::Capture(id)) => format!("capture-{}", id.to_text()),
        hit => format!("{hit:?}"),
    }
}

/// Adds a node and answers its id.
pub(super) fn add(tree: &mut Tree, author: &str, node: Node) -> NodeId {
    let id = a11y::id(author);
    tree.add(id, node);
    id
}

/// The command bar: its words as live text, then its buttons.
fn bar_nodes(bar: &bar::Bar<commands::Command>, tree: &mut Tree) -> Vec<NodeId> {
    let words = a11y::live_text(&bar.words(), "capture-words", bar.words_rect());
    let mut all = vec![add(tree, "capture-words", words)];
    for (part, r) in bar.parts() {
        let author = author(Hit::Do(part.key));
        let node = if part.key == commands::Command::More {
            a11y::menu_button(&part.name, &author, *r, part.open, !part.enabled)
        } else {
            let mut node = a11y::button(&part.name, &author, *r, !part.enabled);
            if part.key == commands::Command::Text {
                node.set_toggled(Toggled::from(part.on));
            }
            node
        };
        all.push(add(tree, &author, node));
    }
    all
}

/// The text mode: what the reading came to, said when it changes, then the bar and the review,
/// each with its ticks, buttons and words.
fn text_nodes(
    laid: &text::Laid,
    reading: &recognise::Reading,
    open: bool,
    tree: &mut Tree,
) -> Vec<NodeId> {
    let panel = &reading.panel;
    let found = &panel.found;
    let area = laid.bar.unwrap_or(laid.panel);
    let mut all = vec![add(
        tree,
        "text-status",
        a11y::live_text(&found.summary(), "text-status", area),
    )];
    // What is scrolled out of view has no place of its own.
    let placed = |mut node: Node, r: Rect, scrolls: bool| {
        if scrolls {
            match a11y::clip(r, laid.view) {
                Some(r) => node.set_bounds(a11y::bounds(r)),
                None => node.clear_bounds(),
            }
        }
        node
    };
    let (mut bar, mut review, mut tabs) = (Vec::new(), Vec::new(), Vec::new());
    for (i, (said, r)) in laid.said(panel).into_iter().enumerate() {
        let author = format!("text-said-{i}");
        let node = placed(a11y::text(&said, &author, r), r, true);
        review.push(add(tree, &author, node));
    }
    for (spot, r) in laid.items() {
        let author = author(Hit::Text(spot));
        let name = laid.name(panel, spot);
        let node = match spot {
            text::Spot::Piece(i) => a11y::check_box(&name, &author, r, Some(panel.ticks[i]), false),
            text::Spot::Language => a11y::menu_button(&name, &author, r, open, false),
            text::Spot::Tab(tab) => {
                let at = tabs.len();
                let id = add(
                    tree,
                    &author,
                    a11y::tab(&name, &author, r, panel.tab == tab, at),
                );
                tabs.push(id);
                continue;
            }
            text::Spot::Words => {
                let words = reading.mode.reader().and_then(|reader| reader.copy_all());
                a11y::text_area(&name, &author, r, &words.unwrap_or_default(), true)
            }
            _ => a11y::button(&name, &author, r, false),
        };
        let id = add(tree, &author, placed(node, r, laid.scrolls(spot)));
        if spot.on_bar() {
            bar.push(id);
        } else {
            review.push(id);
        }
    }
    if !tabs.is_empty() {
        let row = a11y::tab_list("What was found", "text-tabs", laid.panel, tabs);
        review.insert(0, add(tree, "text-tabs", row));
    }
    let mut node = a11y::group("Text", "text-bar", area, bar);
    node.set_role(Role::Toolbar);
    all.push(add(tree, "text-bar", node));
    let node = a11y::group("What was found", "text-review", laid.panel, review);
    all.push(add(tree, "text-review", node));
    all
}

impl Shell {
    /// Whether the text mode's language menu is open.
    pub(super) fn menu_from_language(&self) -> bool {
        let from = self.menu.as_ref().and_then(|menu| menu.from);
        from == Some(Hit::Text(text::Spot::Language))
    }

    /// The node of what the keyboard is on.
    pub(super) fn ring_node(&self) -> Option<NodeId> {
        self.ring.map(node)
    }

    /// Adds the view's parts to `tree` and returns the nodes for the window's children.
    pub(super) fn capture_nodes(&self, s: &ShellRects, tree: &mut Tree) -> Vec<NodeId> {
        let mut all = Vec::new();
        if let Some(left) = s.left {
            all.push(self.strip_list(left, tree));
        }
        if let Some((bar, _)) = self.capture_bar() {
            all.extend(bar_nodes(bar, tree));
        }
        all.extend(self.recording_nodes(tree));
        let Some(laid) = &self.desk.laid else {
            return all;
        };
        if let State::Screenshot(viewer) = &self.state {
            let r = a11y::clip(viewer.picture(&laid.at), laid.at.stage).unwrap_or(laid.at.stage);
            all.push(add(
                tree,
                "picture",
                a11y::image("Screenshot", "picture", r),
            ));
        }
        if let Some(dock) = &laid.dock {
            let tools: Vec<NodeId> = dock
                .items()
                .filter_map(|placed| {
                    let key = placed.item.key?;
                    let author = author(Hit::Dock(key));
                    let name = placed.item.tip.split(bar::DOT).next().unwrap_or_default();
                    let off = !placed.item.enabled;
                    let mut node = match key {
                        DockKey::MoreTools | DockKey::MoreOptions | DockKey::Custom => {
                            a11y::menu_button(name, &author, placed.rect, placed.open, off)
                        }
                        DockKey::Do(_) => a11y::button(name, &author, placed.rect, off),
                    };
                    if let DockKey::Do(Edit::Tool(_) | Edit::Colour(_) | Edit::Pick(..)) = key {
                        node.set_role(Role::RadioButton);
                        node.set_toggled(Toggled::from(placed.item.on));
                    }
                    Some(add(tree, &author, node))
                })
                .collect();
            let mut bar = a11y::group("Tools", "tools", dock.rect(), tools);
            bar.set_role(Role::Toolbar);
            all.push(add(tree, "tools", bar));
        }
        if let (Some(laid), State::Screenshot(viewer)) = (&laid.text, &self.state)
            && let Some(reading) = &viewer.text
        {
            all.extend(text_nodes(laid, reading, self.menu_from_language(), tree));
        }
        for (command, r) in laid.zoom.iter().flatten() {
            let author = author(Hit::Do(*command));
            let mut node = a11y::button(command.face().label, &author, *r, false);
            if let (commands::Command::Fit, State::Screenshot(viewer)) = (command, &self.state) {
                node.set_value(format!("{:.0}%", viewer.percent(&laid.at)));
            }
            all.push(add(tree, &author, node));
        }
        all
    }

    /// The captures in view, as a list with the open one selected.
    fn strip_list(&self, left: Rect, tree: &mut Tree) -> NodeId {
        let list = a11y::id(STRIP);
        let count = self.history.entries.len();
        let mut rows = Vec::new();
        for index in self.strip.range(left) {
            let Some(entry) = self.history.entries.get(index) else {
                continue;
            };
            let id = entry.capture.id;
            let mut row = Node::new(Role::ListBoxOption);
            row.set_label(captures::words(entry, bar::today()));
            if let Some(r) = self.strip.place(&self.history, left, id) {
                row.set_bounds(a11y::bounds(r));
            }
            row.set_position_in_set(index);
            row.set_size_of_set(count);
            row.set_selected(Some(id) == self.id);
            row.add_action(Action::Click);
            let row_id = node(Hit::Strip(captures::Hit::Capture(id)));
            tree.add(row_id, row);
            rows.push(row_id);
        }
        let mut node = a11y::group("Captures", STRIP, left, rows);
        node.set_role(Role::ListBox);
        tree.add(list, node);
        list
    }

    /// A screen reader acted on a node of the view or the open menu. Returns whether
    /// it was one. Only a click presses something.
    pub(super) fn capture_action(&mut self, cx: &mut Cx<'_, Msg>, request: &ActionRequest) -> bool {
        if request.action != Action::Click {
            return false;
        }
        let target = request.target_node;
        if let Some((pick, on)) = self.menu_row(target) {
            self.close_command_menu(cx);
            self.pick(cx, pick, on);
            return true;
        }
        if !self.view().of_capture() {
            return false;
        }
        let items = self.desk.laid.iter().flat_map(|laid| laid.items());
        let captures = self.history.entries.iter();
        let items = items.map(|(hit, ..)| hit).chain(self.recording_items());
        let hit = items.into_iter().find(|hit| node(*hit) == target);
        let hit = hit.or_else(|| {
            captures
                .map(|entry| Hit::Strip(captures::Hit::Capture(entry.capture.id)))
                .find(|hit| node(*hit) == target)
        });
        if let Some(hit) = hit.filter(|_| !self.closing.requested) {
            self.activate(cx, hit);
        }
        hit.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotation::{TestDirectory, Tool};

    #[test]
    fn everything_that_can_be_pressed_has_a_named_node_where_it_is_drawn() {
        let directory = TestDirectory::new("editor-names");
        let mut viewer = viewer::tests::stored_viewer(&directory);
        viewer.edit.command(Edit::Tool(Tool::Arrow));
        let id = CaptureId::new(3, 0);
        let mut shell = Shell::new(id, Ok(PathBuf::new()), Look::new(false));
        shell.state = State::Screenshot(Box::new(viewer));
        for (w, h) in [(560., 360.), (1120., 740.)] {
            let s = shell::shell(w, h, shell.view(), Words::default());
            shell.lay_editor(&s, 1., &mut |_, size, text| size * 0.5 * text.len() as f32);
            let root = a11y::id("window");
            let mut tree = Tree::new(root);
            tree.begin();
            let children = shell.capture_nodes(&s, &mut tree);
            tree.add(root, a11y::window("mdcap", 1., children));
            let update = tree.end(root);
            let items = shell.desk.laid.as_ref().unwrap().items();
            assert!(items.len() >= 12, "{items:?}");
            for (hit, name, r) in items {
                let found = update.nodes.iter().find(|(id, _)| *id == node(hit));
                let (_, found) = found.unwrap_or_else(|| panic!("{hit:?}"));
                assert!(!name.is_empty() && found.label().is_some_and(|l| !l.is_empty()));
                assert_eq!(found.bounds(), Some(a11y::bounds(r)), "{hit:?}");
            }
        }
    }

    /// The text mode has its own bar and review; each thing in them can be found by its name,
    /// and what was read is said.
    #[test]
    fn the_text_mode_is_named_where_it_is_drawn() {
        use crate::recognise::{TextMode, tests::sample};
        let directory = TestDirectory::new("text-names");
        let mut viewer = viewer::tests::stored_viewer(&directory);
        let mode = TextMode::shown(sample(), (40, 30), &viewer.edit.document);
        viewer.text = Some(recognise::Reading::new(mode));
        let id = CaptureId::new(3, 0);
        let mut shell = Shell::new(id, Ok(PathBuf::new()), Look::new(false));
        shell.state = State::Screenshot(Box::new(viewer));
        for (w, h) in [(560., 360.), (1120., 740.)] {
            let s = shell::shell(w, h, shell.view(), Words::default());
            shell.lay_editor(&s, 1., &mut |_, size, text| size * 0.5 * text.len() as f32);
            let root = a11y::id("window");
            let mut tree = Tree::new(root);
            tree.begin();
            let children = shell.capture_nodes(&s, &mut tree);
            tree.add(root, a11y::window("mdcap", 1., children));
            let update = tree.end(root);
            let find = |id: NodeId| {
                update
                    .nodes
                    .iter()
                    .find(|(at, _)| *at == id)
                    .map(|(_, n)| n)
            };
            let laid = shell.desk.laid.as_ref().unwrap();
            let mut names = Vec::new();
            for (hit, _, r) in laid.items() {
                let Hit::Text(spot) = hit else { continue };
                let found = find(node(hit)).unwrap_or_else(|| panic!("{hit:?}"));
                let name = found.label().unwrap_or_default().to_owned();
                assert!(!name.is_empty() && !names.contains(&name), "{name}");
                names.push(name);
                let review = laid.text.as_ref().unwrap();
                if !review.scrolls(spot) || review.view.contains(r.cx(), r.cy()) {
                    assert!(found.bounds().is_some(), "{hit:?}");
                }
            }
            let has = |name: &str| names.iter().any(|n| n == name);
            assert!(has("Copy text") && has("E-mail address, a@example.test"));
            assert_eq!(
                has("Open the link of the QR code 1 to example.test"),
                w > 1000.
            );
            let said = find(a11y::id("text-status")).unwrap().value().unwrap();
            assert_eq!(said, "3 words. 2 codes. 1 place looks sensitive");
        }
    }
}
