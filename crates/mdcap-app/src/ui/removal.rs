//! Starring and deleting captures, and the toasts that say what was done.
//!
//! **A deletion is undone by not doing it yet.** The captures leave every list at once and a
//! toast offers Undo for seven seconds; only then is the library asked to delete them
//! (`mdcap_library::retention::delete_all`), which nothing brings back. The capture that is open
//! goes too: the window opens its neighbour and lets go of the mark that keeps the open capture
//! from being deleted.
//!
//! **How the seven seconds can end.** The time runs out, or another deletion begins: they are
//! deleted. Undo, `Ctrl+Z` (over an open capture after the edits made since), or an open request for one of them: nothing was written, and they are
//! listed again. The window is closed: the user asked for the deletion and has let go of Undo, so
//! it is done then, before the process ends ([`finish_deletions`]). The process is killed or
//! Windows shuts down hard: nothing was written, and they are there next time. A deletion that is
//! cut short on its way is finished by the library's next one, as after any crash.

use super::*;
use mdcap_library::retention::{self, Kept, Removal};
use mdcap_model::grid::leaving::Leaving;
use mdshared_ui::{
    a11y::{
        self,
        accesskit::{ActionRequest, NodeId},
    },
    anim::{Animator, Stack},
    overlay::{RichToast, Toast, ToastHit, toast_stack, toast_stack_new},
};
use std::{collections::HashSet, sync::mpsc};

const UNDO_OVER: &str = "deletion";
const TOAST: &str = "toast";
const TOAST_TIME: Duration = Duration::from_secs(3);
/// How long a closed window's process waits for deletions: a library another process uses is
/// waited for by the library itself, for less.
const FINISH: Duration = Duration::from_secs(8);

thread_local! {
    /// The deletions that are running, for the end of the process.
    static DELETIONS: RefCell<Vec<Receiver<()>>> = const { RefCell::new(Vec::new()) };
}

/// Waits for the deletions that are running, for a bounded time. Called once the window is gone.
pub(super) fn finish_deletions() {
    let until = Instant::now() + FINISH;
    for done in DELETIONS.with_borrow_mut(std::mem::take) {
        // Its sender only ever drops.
        let _ = done.recv_timeout(until.saturating_duration_since(Instant::now()));
    }
}

/// Deletes on a worker; `then` is told what became of them.
fn delete(root: PathBuf, ids: Vec<CaptureId>, then: impl FnOnce(Removal) + Send + 'static) {
    let (running, done) = mpsc::channel::<()>();
    DELETIONS.with_borrow_mut(|all| {
        all.retain(|done| matches!(done.try_recv(), Err(mpsc::TryRecvError::Empty)));
        all.push(done);
    });
    track_worker(std::thread::spawn(move || {
        let _running = running;
        let removal = std::panic::catch_unwind(|| retention::delete_all(&root, &ids))
            .unwrap_or_else(|_| Removal {
                kept: ids
                    .iter()
                    .map(|&id| (id, Kept::new("The deletion failed unexpectedly.", "")))
                    .collect(),
                ..Removal::default()
            });
        then(removal);
    }));
}

/// The edits of an open capture: its annotations, or the pieces its trim keeps.
#[derive(Clone, Debug, PartialEq)]
enum Edits {
    Drawn(mdcap_library::annotations::Document),
    Kept(Vec<Range>),
}

/// Whether `Ctrl+Z` takes back a deletion that waits before the edits of the open capture, which
/// were `before` when it began: there are none to take back, or none was made since.
fn goes_first(
    before: Option<&(CaptureId, Edits)>,
    now: Option<&(CaptureId, Edits)>,
    can_undo: bool,
) -> bool {
    !can_undo || before.is_some() && before == now
}

/// The deletions of this window.
pub(super) struct Removals {
    leaving: Leaving,
    /// The capture that was open when it was deleted; Undo opens it again.
    was_open: Option<CaptureId>,
    /// The edits of the capture that stayed open, as they were when it began.
    beside: Option<(CaptureId, Edits)>,
    began: Instant,
    /// Why the last deletion kept some.
    pub kept: Option<String>,
}

impl Removals {
    pub fn new() -> Self {
        Self {
            leaving: Leaving::default(),
            was_open: None,
            beside: None,
            began: Instant::now(),
            kept: None,
        }
    }

    fn now(&self) -> u64 {
        self.began.elapsed().as_millis() as u64
    }
}

/// The toasts at the window's bottom.
pub(super) struct Toasts {
    stack: Stack<Toast>,
    placed: Vec<(u64, RichToast)>,
    hover: Option<(u64, ToastHit)>,
    /// The one that offers Undo, and the last one that says what was done.
    undo: Option<u64>,
    said: Option<u64>,
}

impl Toasts {
    pub fn new() -> Self {
        Self {
            stack: toast_stack_new(),
            placed: Vec::new(),
            hover: None,
            undo: None,
            said: None,
        }
    }

    fn at(&self, x: f32, y: f32) -> Option<(u64, ToastHit)> {
        let there = |key| self.stack.current().any(|(other, _)| other == key);
        self.placed
            .iter()
            .filter(|(key, _)| there(*key))
            .find_map(|(key, toast)| Some((*key, toast.hit(x, y)?)))
    }

    pub fn draw(&mut self, p: &mut Painter, look: &Look, anim: &mut Animator, area: Rect) {
        self.placed = toast_stack(
            p,
            &look.pal,
            area,
            &mut self.stack,
            anim,
            "toasts",
            self.hover,
        );
    }

    /// The toasts for a screen reader, each with its button.
    pub fn nodes(&self, tree: &mut a11y::Tree) -> Vec<NodeId> {
        let mut nodes = Vec::new();
        for (key, toast) in &self.placed {
            let Some((_, said)) = self.stack.current().find(|(other, _)| other == key) else {
                continue;
            };
            let author = format!("toast-{key}");
            let id = a11y::id(&author);
            tree.add(id, a11y::live_text(said.text(), &author, toast.rect));
            nodes.push(id);
            if let Some(r) = toast.action {
                let id = a11y::id(UNDO);
                tree.add(id, a11y::button("Undo", UNDO, r, false));
                nodes.push(id);
            }
        }
        nodes
    }
}

const UNDO: &str = "undo-delete";

fn count(n: usize) -> String {
    match n {
        1 => "1 capture".into(),
        n => format!("{n} captures"),
    }
}

impl Shell {
    // ---- Toasts ------------------------------------------------------------------------------

    /// Says in a toast what was done, in place of what was said before it.
    pub(super) fn say(&mut self, cx: &mut Cx<'_, Msg>, text: impl Into<String>) {
        let until = Instant::now() + TOAST_TIME;
        let toasts = &mut self.library.toasts;
        if let Some(before) = toasts.said.take() {
            toasts.stack.remove(before);
        }
        toasts.said = Some(toasts.stack.push(Toast::new(text), Some(until)));
        self.time_toasts(cx);
    }

    fn time_toasts(&mut self, cx: &mut Cx<'_, Msg>) {
        if let Some(due) = self.library.toasts.stack.deadline() {
            cx.timer_at(TOAST, due);
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    /// Gives a pointer event to the toasts, which lie over every view.
    pub(super) fn toast_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let toasts = &mut self.library.toasts;
        if toasts.stack.is_empty() {
            return false;
        }
        match event {
            Event::PointerMove { x, y } => {
                let hover = toasts.at(*x, *y);
                if hover != toasts.hover {
                    toasts.hover = hover;
                    cx.request_redraw_all();
                }
                let over = hover.is_some() && !self.dragging();
                if over {
                    self.leave_view(cx);
                    cx.set_cursor(mdshared_ui::cursor::Cursor::Default);
                }
                over
            }
            Event::PointerLeave => {
                if toasts.hover.take().is_some() {
                    cx.request_redraw_all();
                }
                false
            }
            Event::Press { x, y, button, .. } => {
                let Some((_, hit)) = toasts.at(*x, *y) else {
                    return false;
                };
                if hit == ToastHit::Action && *button == Button::Left {
                    self.undo_delete(cx);
                }
                true
            }
            _ => false,
        }
    }

    pub(super) fn toast_access(&mut self, cx: &mut Cx<'_, Msg>, request: &ActionRequest) -> bool {
        let undo = request.target_node == a11y::id(UNDO);
        if undo && request.action == a11y::accesskit::Action::Click {
            self.undo_delete(cx);
        }
        undo
    }

    /// Where the toasts stand: the card, over the dock or the timeline of a capture.
    pub(super) fn toast_area(&self, s: &ShellRects) -> Rect {
        let card = s.card;
        if let Some((laid, text)) = self
            .desk
            .laid
            .as_ref()
            .and_then(|laid| Some((laid, laid.text.as_ref()?)))
        {
            let stage = laid.at.stage;
            let foot = text.bar.map_or(stage.bottom(), |bar| bar.y);
            let h = (foot - card.y).max(80.).min(card.h);
            return Rect::new(stage.x, card.y, stage.w, h);
        }
        let dock = self.desk.laid.as_ref().and_then(|laid| laid.dock.as_ref());
        let panel = self.film.as_ref().and_then(|film| film.at.panel);
        let foot = dock
            .map(|dock| dock.rect().y)
            .or(panel.map(|panel| panel.rect.y))
            .unwrap_or(card.bottom());
        let h = (foot - card.y).max(80.).min(card.h);
        Rect::new(card.x, card.y, card.w, h)
    }

    // ---- Stars -------------------------------------------------------------------------------

    /// Stars captures or takes the stars away. The lists show it at once; the library is read
    /// again when it is written, or could not be.
    pub(super) fn star_captures(&mut self, cx: &mut Cx<'_, Msg>, ids: Vec<CaptureId>, on: bool) {
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        self.history.star(&ids, on);
        self.list_captures();
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let result = mdcap_library::star_all(&root, &ids, on);
            let result = result.map(|_| ()).map_err(|error| error.to_string());
            proxy.send(Msg::Library(library_view::Note::Starred(result)));
        }));
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    // ---- Deletions ---------------------------------------------------------------------------

    /// Takes captures off every list and offers Undo; they are deleted when its time is over.
    pub(super) fn delete_captures(&mut self, cx: &mut Cx<'_, Msg>, ids: Vec<CaptureId>) {
        if ids.is_empty() || self.closing.requested || self.held_back(&ids) {
            cx.request_redraw_all();
            return;
        }
        let removal = &mut self.library.removal;
        removal.kept = None;
        let now = removal.now();
        let due = removal.leaving.put(ids.clone(), now);
        self.delete_for_good(cx, due);
        let open = self.id.filter(|id| ids.contains(id));
        self.library.removal.was_open = open;
        self.library.removal.beside = self.open_edits();
        let next = open.and_then(|id| self.neighbour(id, &ids));
        self.history.hide(&ids);
        if let Some(id) = open {
            match next {
                Some(next) => self.select(cx, next),
                // Edits that are not saved yet stay until Undo can no longer want them.
                None if !matches!(&self.state, State::Screenshot(v) if v.dirty()) => {
                    self.let_go(cx, id);
                }
                None => {}
            }
        }
        self.list_captures();
        let text = if ids.len() == 1 {
            "Deleted".into()
        } else {
            format!("{} deleted", count(ids.len()))
        };
        let toasts = &mut self.library.toasts;
        if let Some(old) = toasts.undo.take() {
            toasts.stack.hide(old);
        }
        // It goes when the deletion does, not by a time of its own.
        toasts.undo = Some(toasts.stack.push(Toast::new(text).action("Undo"), None));
        cx.timer_at(
            UNDO_OVER,
            Instant::now() + Duration::from_millis(mdcap_model::grid::leaving::UNDO_MS),
        );
        self.time_toasts(cx);
    }

    /// Whether the open capture is among `ids` and cannot be deleted before the user has decided
    /// something about it. An info bar says what.
    fn held_back(&mut self, ids: &[CaptureId]) -> bool {
        if !self.id.is_some_and(|id| ids.contains(&id)) {
            return false;
        }
        if self.exporting.is_some() {
            let why = "Not deleted: Wait for the export to finish, then delete the recording.";
            self.output_error = Some(why.into());
            return true;
        }
        let in_editor = self.view() == View::Editor;
        let State::Screenshot(viewer) = &mut self.state else {
            return false;
        };
        if !viewer.conflicted() {
            return false;
        }
        if in_editor {
            viewer.held_up = Some("Discard them before you delete this capture.");
        } else {
            let why = "Not deleted: The open screenshot has annotations that could not be saved. \
                       Open it and discard them first.";
            self.output_error = Some(why.into());
        }
        true
    }

    /// The capture to open instead of `id`: the next older one that stays, or the next newer.
    fn neighbour(&self, id: CaptureId, going: &[CaptureId]) -> Option<CaptureId> {
        let entries = &self.history.entries;
        let at = entries.iter().position(|entry| entry.capture.id == id)?;
        let stays = |entry: &&mdcap_library::HistoryEntry| !going.contains(&entry.capture.id);
        let older = entries[at..].iter().find(stays);
        let newer = || entries[..at].iter().rev().find(stays);
        older.or_else(newer).map(|entry| entry.capture.id)
    }

    fn open_edits(&self) -> Option<(CaptureId, Edits)> {
        let edits = match &self.state {
            State::Screenshot(viewer) => Edits::Drawn(viewer.edit.document.clone()),
            State::Ready(_) => Edits::Kept(self.transport.trim.kept().to_vec()),
            _ => return None,
        };
        Some((self.id?, edits))
    }

    /// Whether `Ctrl+Z` over an open capture means the deletion that still waits: it is the last
    /// thing that was done, or the capture has nothing of its own to undo. An edit made since
    /// goes first.
    fn deletion_is_last(&self) -> bool {
        let removal = &self.library.removal;
        if removal.leaving.is_empty() || self.drawing() || self.grab.is_some() {
            return false;
        }
        let edited = match &self.state {
            State::Screenshot(viewer) => viewer.edit.can_undo(),
            State::Ready(_) => self.transport.trim.can_undo(),
            _ => false,
        };
        goes_first(removal.beside.as_ref(), self.open_edits().as_ref(), edited)
    }

    /// `Ctrl+Z` in the view of one capture. False when it is for the capture's own edits.
    pub(super) fn undo_key(&mut self, cx: &mut Cx<'_, Msg>, k: &KeyPress) -> bool {
        let undo = k.name == Some(KeyName::Char('z'))
            && k.mods.ctrl
            && !k.mods.shift
            && !k.mods.alt
            && self.desk.picker.is_none();
        if !undo || !self.deletion_is_last() {
            return false;
        }
        // A key held to undo edits stops here.
        if !k.repeat {
            self.undo_delete(cx);
        }
        true
    }

    /// Puts the deletion back that still waits. Nothing was written, so there is nothing to undo
    /// on the disk.
    pub(super) fn undo_delete(&mut self, cx: &mut Cx<'_, Msg>) {
        let ids = self.library.removal.leaving.undo();
        self.end_undo(cx);
        if ids.is_empty() {
            return;
        }
        self.history.show_again(&ids);
        self.list_captures();
        self.library.page.select_all(&ids);
        if let Some(id) = self.library.removal.was_open.take() {
            self.select(cx, id);
        }
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    fn end_undo(&mut self, cx: &mut Cx<'_, Msg>) {
        cx.cancel_timer(UNDO_OVER);
        let toasts = &mut self.library.toasts;
        if let Some(key) = toasts.undo.take() {
            toasts.stack.hide(key);
            toasts.hover = None;
            cx.request_redraw_all();
        }
    }

    /// Another launch asked for a capture that is on its way out: it stays.
    pub(super) fn keep_asked_for(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) {
        if self.library.removal.leaving.has(id) {
            self.library.removal.was_open = None;
            self.undo_delete(cx);
        }
    }

    pub(super) fn removal_timer(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        match name {
            TOAST => {
                self.library.toasts.stack.tick(Instant::now());
                self.time_toasts(cx);
            }
            UNDO_OVER => {
                let removal = &mut self.library.removal;
                let now = removal.now();
                let due = removal.leaving.due(now);
                if due.is_empty() {
                    if let Some(until) = removal.leaving.until() {
                        let left = Duration::from_millis(until.saturating_sub(now).max(1));
                        cx.timer_at(UNDO_OVER, Instant::now() + left);
                    }
                    return;
                }
                self.end_undo(cx);
                self.delete_for_good(cx, due);
            }
            _ => {}
        }
    }

    /// The Undo time of these is over. They stay off the lists.
    fn delete_for_good(&mut self, cx: &mut Cx<'_, Msg>, ids: Vec<CaptureId>) {
        if ids.is_empty() {
            return;
        }
        if let Some(open) = self.id.filter(|id| ids.contains(id)) {
            // Its edits or its trim were still being saved when it was deleted, or could not be:
            // they go with it. One that is being copied or exported stays open, and the library
            // then keeps it and says why.
            self.let_go(cx, open);
        }
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        let proxy = cx.proxy();
        delete(root, ids, move |removal| {
            proxy.send(Msg::Library(library_view::Note::Deleted(removal)));
        });
    }

    /// Closes the open capture whatever state its edits are in, and releases the mark that says
    /// it is in use. False when it has to stay: something is being made from it.
    fn let_go(&mut self, cx: &mut Cx<'_, Msg>, id: CaptureId) -> bool {
        if self.exporting.is_some() || self.screenshot_output || self.library.taking {
            return false;
        }
        if let State::Screenshot(viewer) = &mut self.state {
            if viewer.saving {
                return false;
            }
            viewer.abandon_edits();
        }
        if self.save.status == SaveStatus::Saving {
            return false;
        }
        self.save = SaveProgress::default();
        self.grab = None;
        let going = [id];
        let next = self
            .next_item
            .filter(|&next| next != id && self.history.entry(next).is_some())
            .or_else(|| {
                let entries = &self.history.entries;
                let older = entries.iter().find(|e| e.capture.id < id);
                older.or(entries.last()).map(|e| e.capture.id)
            })
            .filter(|next| !going.contains(next));
        match next {
            Some(next) => {
                self.next_item = Some(next);
                self.switch_if_saved(cx);
            }
            None => self.show_nothing(cx),
        }
        self.id != Some(id)
    }

    /// The library has nothing left to open.
    fn show_nothing(&mut self, cx: &mut Cx<'_, Msg>) {
        self.leave_capture(cx);
        self.next_item = None;
        self.id = None;
        self.in_use = None;
        self.shown_from = None;
        self.generation += 1;
        self.cancel.store(true, Ordering::Relaxed);
        self.publish_selection(None);
        self.state = State::Empty;
        cx.set_title("mdcap");
        self.view_changed(cx);
    }

    /// What became of a deletion.
    pub(super) fn deleted(&mut self, cx: &mut Cx<'_, Msg>, removal: Removal) {
        if let Some(why) = removal.unfinished {
            eprintln!("Files of deleted captures are left for the next cleanup: {why}");
        }
        if !removal.kept.is_empty() {
            for (id, why) in &removal.kept {
                eprintln!("{id} was not deleted: {why}");
            }
            let ids: Vec<_> = removal.kept.iter().map(|(id, _)| *id).collect();
            self.history.show_again(&ids);
            self.library.removal.kept = Some(kept_text(&removal.kept, |id| {
                let entry = self.history.entry(id)?;
                Some(entry.capture.title.trim().to_owned()).filter(|title| !title.is_empty())
            }));
            self.list_captures();
        }
        self.refresh_history(cx);
    }

    /// The window closes. A deletion that waits is done now: closing is not Undo. The process
    /// waits for it in [`finish_deletions`].
    pub(super) fn delete_before_exit(&mut self) {
        let ids = self.library.removal.leaving.undo();
        // Also for one that is running already: the window's own mark must not keep a capture.
        self.in_use = None;
        if let (false, Ok(root)) = (ids.is_empty(), self.root.as_ref()) {
            delete(root.clone(), ids, |removal| {
                for (id, why) in removal.kept {
                    eprintln!("{id} was not deleted: {why}");
                }
            });
        }
    }
}

/// Why captures were not deleted, in one line.
fn kept_text(kept: &[(CaptureId, Kept)], title: impl Fn(CaptureId) -> Option<String>) -> String {
    let whys: HashSet<&str> = kept.iter().map(|(_, why)| why.said).collect();
    let why = kept.first().map_or("", |(_, why)| why.said);
    match kept {
        [(id, _)] => {
            let name = title(*id).map_or("The capture".into(), |t| format!("\u{201c}{t}\u{201d}"));
            format!("{name} was not deleted. {why}")
        }
        _ if whys.len() == 1 => format!("{} were not deleted. {why}", count(kept.len())),
        _ => format!(
            "{} were not deleted, for different reasons. The first: {why}",
            count(kept.len())
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::{geom::Rect as Area, names::Fields};

    /// A library of two screenshots, each confirmed, with the newer one open in a window.
    fn window(name: &str) -> (crate::annotation::TestDirectory, Shell, Vec<CaptureId>) {
        let directory = crate::annotation::TestDirectory::new(name);
        let root = directory.path().join("library");
        std::fs::create_dir_all(&root).unwrap();
        let bounds = Area::new(0, 0, 2, 1);
        for time_ms in [1_797_000_000_000, 1_797_000_060_000] {
            let shot = mdcap_library::Shot {
                time_ms,
                fields: Fields {
                    year: 2026,
                    month: 12,
                    day: 11,
                    ..Fields::default()
                },
                bounds,
                pointer: None,
                displays: "",
                coverage: &[bounds],
                cursor: None,
            };
            let pixels = [0x01_02_03, 0x04_05_06];
            let stored = mdcap_library::store(&root, &shot, &pixels).unwrap();
            let image = mdcap_library::picture(&pixels, bounds, bounds, &[bounds]).unwrap();
            let png = mdcap_library::png(&image).unwrap();
            let picture = mdcap_library::ConfirmedPicture::Key;
            mdcap_library::commit_confirmed_picture(
                &root,
                &stored,
                bounds,
                &png,
                "region",
                &[],
                picture,
            )
            .unwrap();
        }
        let entries = mdcap_library::history(&root).unwrap().entries;
        let ids: Vec<_> = entries.iter().map(|entry| entry.capture.id).collect();
        let mut shell = Shell::new(ids[0], Ok(root), Look::new(false));
        shell.history.replace(entries);
        shell.hold_open(ids[0]);
        assert_eq!(shell.open_capture(), Some(ids[0]));
        (directory, shell, ids)
    }

    fn listed(shell: &Shell) -> Vec<CaptureId> {
        let history = mdcap_library::history(shell.root.as_ref().unwrap()).unwrap();
        history.entries.iter().map(|e| e.capture.id).collect()
    }

    #[test]
    fn closing_during_the_undo_time_deletes_also_the_capture_that_is_open() {
        let (_directory, mut shell, ids) = window("delete-close");
        let now = shell.library.removal.now();
        let due = shell.library.removal.leaving.put(vec![ids[0]], now);
        assert!(due.is_empty());
        assert_eq!(
            listed(&shell),
            ids,
            "nothing is written while Undo is offered"
        );
        shell.delete_before_exit();
        assert_eq!(shell.open_capture(), None);
        // The process ends only after this.
        finish_deletions();
        assert_eq!(listed(&shell), ids[1..]);
    }

    #[test]
    fn undo_and_a_killed_window_leave_the_library_as_it_was() {
        let (_directory, mut shell, ids) = window("delete-undo");
        let journal = shell.root.as_ref().unwrap().join("journal.txt");
        let before = std::fs::read(&journal).unwrap();
        let removal = &mut shell.library.removal;
        assert!(removal.leaving.put(vec![ids[0]], 0).is_empty());
        shell.history.hide(&ids[..1]);
        assert_eq!(shell.neighbour(ids[1], &ids[1..]), None, "it is hidden");
        assert_eq!(shell.library.removal.leaving.undo(), ids[..1]);
        shell.history.show_again(&ids[..1]);
        assert_eq!(shell.neighbour(ids[0], &ids[..1]), Some(ids[1]));
        assert_eq!(shell.neighbour(ids[1], &ids[1..]), Some(ids[0]));
        // After Undo a close has nothing to do.
        shell.delete_before_exit();
        finish_deletions();
        // Killed: the window goes without closing.
        assert!(shell.library.removal.leaving.put(ids.clone(), 0).is_empty());
        let still = listed(&shell);
        drop(shell);
        assert_eq!(still, ids);
        assert_eq!(std::fs::read(&journal).unwrap(), before);
    }

    /// Deleting another capture beside the open one: `Ctrl+Z` takes back what was done last.
    #[test]
    fn undo_over_a_capture_takes_the_deletion_back_unless_an_edit_is_newer() {
        use crate::annotation::{Command, Tool};
        let (_directory, mut shell, ids) = window("delete-key");
        let entry = shell.history.entry(ids[0]).unwrap();
        let (image, source) = mdcap_library::load_screenshot(entry, &|| Ok(())).unwrap();
        shell.state = State::Screenshot(Box::new(viewer::Viewer::new(image, source)));
        fn draw(shell: &mut Shell) {
            let State::Screenshot(viewer) = &mut shell.state else {
                panic!("no picture");
            };
            viewer.edit.command(Command::Tool(Tool::Line));
            viewer.edit.press([1., 1.], 0.);
            viewer.edit.moved([7., 7.], false);
            viewer.edit.release();
            assert!(viewer.edit.can_undo());
        }
        fn undo(shell: &mut Shell) {
            let State::Screenshot(viewer) = &mut shell.state else {
                panic!("no picture");
            };
            viewer.edit.command(Command::Undo);
        }
        assert!(!shell.deletion_is_last(), "nothing is leaving");
        // An older edit waits for the deletion.
        draw(&mut shell);
        assert!(
            shell
                .library
                .removal
                .leaving
                .put(vec![ids[1]], 0)
                .is_empty()
        );
        shell.library.removal.beside = shell.open_edits();
        assert!(shell.deletion_is_last());
        // A newer one goes first, and then the deletion.
        draw(&mut shell);
        assert!(!shell.deletion_is_last());
        undo(&mut shell);
        assert!(shell.deletion_is_last());
        // The next capture, which opened in place of the deleted one, has no edits yet.
        shell.library.removal.beside = None;
        undo(&mut shell);
        assert!(shell.deletion_is_last());
        draw(&mut shell);
        assert!(!shell.deletion_is_last());
        shell.state = State::Empty;
        assert!(shell.deletion_is_last());
        assert_eq!(shell.library.removal.leaving.undo(), ids[1..]);
        assert!(!shell.deletion_is_last());

        // The trim of a recording goes by the pieces it keeps.
        let mut trim = Trim::new(1_000_000_000, None);
        let kept = |trim: &Trim| Some((ids[0], Edits::Kept(trim.kept().to_vec())));
        assert!(trim.set_in(100_000_000));
        let before = kept(&trim);
        let first = |trim: &Trim| goes_first(before.as_ref(), kept(trim).as_ref(), trim.can_undo());
        assert!(first(&trim));
        assert!(trim.set_out(900_000_000));
        assert!(!first(&trim));
        assert!(trim.undo());
        assert!(first(&trim));
    }

    #[test]
    fn the_reason_a_capture_was_kept_is_told_with_its_name() {
        let id = |n| CaptureId::new(n, 0);
        let title = |id: CaptureId| (id.time_ms() == 1).then(|| "Orders".to_owned());
        let open = || Kept::new("It is open.", "os error 32");
        let text = kept_text(&[(id(1), open())], title);
        assert_eq!(text, "\u{201c}Orders\u{201d} was not deleted. It is open.");
        let text = kept_text(&[(id(2), open())], title);
        assert_eq!(text, "The capture was not deleted. It is open.");
        let text = kept_text(&[(id(1), open()), (id(2), open())], title);
        assert_eq!(text, "2 captures were not deleted. It is open.");
        let text = kept_text(&[(id(1), open()), (id(2), Kept::new("Busy.", ""))], title);
        assert!(text.contains("different reasons"), "{text}");
    }
}
