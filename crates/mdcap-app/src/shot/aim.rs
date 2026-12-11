//! Event-driven aiming state. The caller supplies layout, pointer events and window order.

use std::{sync::mpsc::TryRecvError, time::Duration};

use mdcap_capture::{
    Display, Event, Key, Modifiers, Wake, Window,
    elements::{ElementFreeze, ElementIndex, ElementScan, ScanEvent, ScanLimits},
};
use mdcap_model::{
    geom::{Pt, Rect},
    keytable::Mode,
    overlay::RepeatRegion,
    select::{DragMods, Hit, Selection, parse_size},
    snap::{edges_of, snap_edge},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Copy,
    CopyFile,
    Edit,
    Save,
    Cancel,
    DisplaysChanged,
    NoWindow,
    Quiet,
    Discard,
    Live,
    Colour,
}

impl Action {
    pub fn uses_selection(self) -> bool {
        matches!(
            self,
            Self::Copy | Self::CopyFile | Self::Save | Self::Quiet | Self::Edit
        )
    }
}

pub(super) struct Aim<'a> {
    pub selection: Selection,
    pub pointer: Pt,
    pub size: String,
    pub hint: Option<&'static str>,
    pub rounded: Option<mdcap_model::overlay::Rounded>,
    pub window: Option<(usize, u32)>,
    pub last: Option<RepeatRegion>,
    pub repeat: Option<RepeatRegion>,
    pub wants_last: bool,
    pub(crate) windows: &'a [Window],
    pub(crate) displays: &'a [Display],
    all: Rect,
    full: bool,
    down: Option<Pt>,
    handle: bool,
    moved: bool,
    inside: bool,
    edges: (Vec<i32>, Vec<i32>),
    before_drag: Option<DragStart>,
    /// The screenshot overlay's rules: see [`Aim::aim_at_frozen_picture`].
    frozen: bool,
    /// The thing under the pointer, worked out when the pointer last moved.
    hover: Option<HoverTarget>,
    /// What the last paint put on screen, and the input clock's reading when that changed.
    shown: Option<(Shown, u32)>,
    /// When the event being reduced happened, by the input clock. `None` for a replayed
    /// script, which sees nothing and waits for nothing.
    input_tick: Option<u32>,
    latch: Option<Latch>,
    scan: Option<ElementScan>,
    index: Option<ElementIndex>,
}

/// A press this soon after the outline changed is refused. The change needs up to two
/// display frames to reach the screen, the two readings of the input clock are each up to
/// 16 ms coarse, and nobody reacts to a new outline faster than this.
const SETTLE_MS: i32 = 64;

/// A window of the first freeze, or a verified control inside one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HoverTarget {
    pub rect: Rect,
    pub rounded: Option<mdcap_model::overlay::Rounded>,
    window: Option<(usize, u32)>,
    /// Position of the window in the first freeze's list.
    position: usize,
    element: bool,
}

/// What a paint left on screen for a click to refer to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Shown {
    /// The frozen picture, with this outline or none (a selection or a drag hides it).
    Outline(Option<HoverTarget>),
    /// The live desktop, which has no outline. A click there takes the window under it.
    Live,
}

#[derive(Clone, Copy)]
enum Latch {
    /// What was on screen at the press cannot be told, or is no longer offered.
    Declined,
    /// Nothing was outlined.
    Nothing,
    Target(HoverTarget),
}

struct DragStart {
    selection: Selection,
    rounded: Option<mdcap_model::overlay::Rounded>,
    window: Option<(usize, u32)>,
    full: bool,
    repeat: Option<RepeatRegion>,
}

impl<'a> Aim<'a> {
    pub fn new(
        bounds: Rect,
        pointer: Pt,
        windows: &'a [Window],
        displays: &'a [Display],
        mode: &Mode,
    ) -> Self {
        let mut aim = Self {
            selection: Selection::new(bounds),
            pointer,
            size: String::new(),
            hint: None,
            rounded: None,
            window: None,
            last: None,
            repeat: None,
            wants_last: false,
            windows,
            displays,
            all: bounds,
            full: false,
            down: None,
            handle: false,
            moved: false,
            inside: false,
            edges: edges_of(&windows.iter().map(|window| window.rect).collect::<Vec<_>>()),
            before_drag: None,
            frozen: false,
            hover: None,
            shown: None,
            input_tick: None,
            latch: None,
            scan: None,
            index: None,
        };
        match mode {
            Mode::Display => aim.pick_display(),
            Mode::AllDisplays => {
                aim.selection.set_rect(Some(bounds));
                aim.full = true;
            }
            _ => {}
        }
        aim
    }

    pub fn hover(&self) -> Option<&Window> {
        self.window_at(self.pointer).map(|(_, window)| window)
    }

    /// The frontmost window pick of the first freeze at the point. Nothing observed
    /// later changes this list or its order.
    fn window_at(&self, at: Pt) -> Option<(usize, &Window)> {
        self.windows
            .iter()
            .enumerate()
            .find(|(_, window)| window.rect.contains(at) && window.pass_through != Some(at))
    }

    fn window_target_at(&self, at: Pt) -> Option<HoverTarget> {
        let (position, window) = self.window_at(at)?;
        if self
            .index
            .as_ref()
            .is_some_and(|index| !index.window_available(position))
        {
            // The picture shows a window here that has since moved. The window behind it
            // is not what is seen, so nothing is offered.
            return None;
        }
        Some(HoverTarget {
            rect: window.rect.intersect(self.all)?,
            rounded: window.rounded,
            window: Some(window.identity),
            position,
            element: false,
        })
    }

    /// The smallest verified control under the point, or else its window.
    fn target_at(&self, at: Pt) -> Option<HoverTarget> {
        let window = self.window_target_at(at)?;
        let element = self
            .index
            .as_ref()
            .and_then(|index| index.element_in(window.position, at))
            .and_then(|element| element.rect.intersect(self.all));
        Some(match element {
            Some(rect) => HoverTarget {
                rect,
                rounded: None,
                window: None,
                position: window.position,
                element: true,
            },
            None => window,
        })
    }

    fn offered(&self, target: &HoverTarget) -> bool {
        match &self.index {
            Some(index) => {
                index.window_available(target.position)
                    && (!target.element || index.offers(target.position, target.rect))
            }
            None => !target.element,
        }
    }

    /// Switches to the rules of the frozen screenshot overlay.
    ///
    /// The hover target changes only when the pointer moves. A click takes exactly the
    /// outline the last paint put on screen, or nothing when that cannot be told, and a
    /// dragged edge snaps only to the visible edges the element index holds. Without this
    /// call (the recording picker) a click hit-tests the window list when the button is
    /// released and edges snap to every window rectangle.
    pub fn aim_at_frozen_picture(&mut self) {
        self.frozen = true;
        self.hover = self.target_at(self.pointer);
    }

    /// The outline to paint while nothing is selected or dragged.
    pub fn outline(&self) -> Option<HoverTarget> {
        if self.frozen {
            self.hover
        } else {
            self.window_target_at(self.pointer)
        }
    }

    /// Records what a finished paint left on screen. `tick` is the input clock now.
    pub fn presented(&mut self, shown: Shown, tick: u32) {
        if self.shown.is_none_or(|(before, _)| before != shown) {
            self.shown = Some((shown, tick));
        }
    }

    /// Says when the next event happened, by the input clock.
    pub fn stamp(&mut self, tick: Option<u32>) {
        self.input_tick = tick;
    }

    fn latch_at(&self, at: Pt) -> Latch {
        let Some((shown, since)) = self.shown else {
            return Latch::Declined;
        };
        if self
            .input_tick
            .is_some_and(|tick| (tick.wrapping_sub(since) as i32) < SETTLE_MS)
        {
            // The press was made before this outline could have been seen. What it was
            // aimed at is not known.
            return Latch::Declined;
        }
        match shown {
            Shown::Live => self
                .window_target_at(at)
                .map_or(Latch::Nothing, Latch::Target),
            Shown::Outline(None) => Latch::Nothing,
            Shown::Outline(Some(target)) if target.rect.contains(at) && self.offered(&target) => {
                Latch::Target(target)
            }
            Shown::Outline(Some(_)) => Latch::Declined,
        }
    }

    /// Starts element detection for the first freeze. Call only with the overlay open
    /// and after its first paint.
    pub fn start_elements(&mut self, freeze: ElementFreeze, limits: ScanLimits, wake: Wake) {
        self.close_elements();
        self.scan = ElementScan::start(freeze, limits, Some(wake)).ok();
    }

    /// Stops element detection for good: the overlay is closing, or the picture on screen
    /// is no longer the first freeze.
    pub fn close_elements(&mut self) {
        self.scan = None;
        self.index = None;
        if self.hover.is_some_and(|target| target.element) {
            self.hover = self.window_target_at(self.pointer);
        }
    }

    /// Takes in whatever the scan has reported. This never changes the hover target or
    /// what is painted: the next pointer move reads the updated index.
    pub fn elements_wake(&mut self) {
        while let Some(scan) = &self.scan {
            match scan.try_recv() {
                Ok(event) => self.scan_event(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.scan = None,
            }
        }
    }

    /// Waits for the scan's first report, the visible edges. Only a replayed script
    /// calls this, so that its drags snap the same way on every run.
    pub fn wait_for_edges(&mut self, timeout: Duration) {
        if let Some(scan) = &self.scan
            && self.index.is_none()
            && let Ok(event) = scan.recv_timeout(timeout)
        {
            self.scan_event(event);
        }
    }

    fn scan_event(&mut self, event: ScanEvent) {
        match event {
            ScanEvent::Ready(index) => {
                if self.index.is_none() {
                    self.index = Some(index);
                }
            }
            ScanEvent::Elements(batch) => {
                if let Some(index) = &mut self.index {
                    index.apply(batch);
                }
            }
            ScanEvent::Withdrawn(gone) => {
                if let Some(index) = &mut self.index {
                    index.withdraw(gone);
                }
            }
        }
    }

    /// The picture shown on this display is no longer the frozen GDI copy.
    pub fn picture_replaced(&mut self, display: Rect) {
        if let Some(index) = &mut self.index {
            index.picture_replaced(display);
        }
    }

    #[cfg(test)]
    pub fn scan_finished(&self) -> bool {
        self.scan.is_none()
    }

    pub fn dragging(&self) -> bool {
        self.down.is_some()
    }

    pub fn pick_window(&mut self) {
        self.pick_target(self.window_target_at(self.pointer));
    }

    fn pick_target(&mut self, target: Option<HoverTarget>) {
        self.full = false;
        self.repeat = None;
        self.window = target.and_then(|target| target.window);
        self.rounded = target.and_then(|target| target.rounded);
        self.selection.set_rect(target.map(|target| target.rect));
    }

    pub fn pick_last(&mut self) {
        if let Some(region) = &self.last {
            self.rounded = None;
            self.window = None;
            self.full = false;
            self.selection.set_rect(Some(region.bounds));
            self.repeat = Some(region.clone());
            self.wants_last = false;
        } else {
            self.wants_last = true;
            self.hint = Some("No previous region");
        }
    }

    pub fn display_at(&self, point: Pt) -> Rect {
        self.displays
            .iter()
            .find(|display| display.rect.contains(point))
            .map_or(self.all, |display| display.rect)
    }

    /// Chooses the display at the corner, or the one holding most of a selection in a gap.
    pub fn control_display(&self, rect: Rect) -> Option<Display> {
        if let Some(region) = &self.repeat {
            return self
                .displays
                .iter()
                .copied()
                .filter_map(|display| {
                    let area: i64 = region
                        .pieces
                        .iter()
                        .filter_map(|part| part.intersect(display.rect))
                        .map(|part| i64::from(part.w) * i64::from(part.h))
                        .sum();
                    (area > 0).then_some((area, display))
                })
                .max_by_key(|(area, _)| *area)
                .map(|(_, display)| display);
        }
        self.displays
            .iter()
            .copied()
            .find(|d| d.rect.contains(Pt::new(rect.x, rect.y)))
            .or_else(|| {
                self.displays
                    .iter()
                    .copied()
                    .filter_map(|d| {
                        let area = d.rect.intersect(rect)?;
                        Some((i64::from(area.w) * i64::from(area.h), d))
                    })
                    .max_by_key(|(area, _)| *area)
                    .map(|(_, display)| display)
            })
    }

    fn pick_display(&mut self) {
        self.repeat = None;
        self.rounded = None;
        self.window = None;
        let rect = if self.full {
            self.all
        } else {
            self.display_at(self.pointer)
        };
        self.selection = Selection::new(self.all);
        self.selection.set_rect(Some(rect));
        self.full = true;
    }

    pub fn event(&mut self, event: Event) -> Option<Action> {
        if !matches!(event, Event::Wake | Event::Key(Key::Swallow)) {
            self.hint = None;
        }
        match event {
            Event::Close => {
                self.close_elements();
                return Some(Action::DisplaysChanged);
            }
            Event::Wake => {}
            Event::Down(at, _) => {
                self.latch = self.frozen.then(|| self.latch_at(at));
                self.before_drag = Some(DragStart {
                    selection: self.selection,
                    rounded: self.rounded,
                    window: self.window,
                    full: self.full,
                    repeat: self.repeat.clone(),
                });
                self.pointer = at;
                self.size.clear();
                self.moved = false;
                self.inside = self.repeat.as_ref().map_or_else(
                    || self.selection.rect().is_some_and(|r| r.contains(at)),
                    |r| r.pieces.iter().any(|part| part.contains(at)),
                );
                self.down = Some(at);
                match self.selection.hit(at, 7) {
                    Hit::Handle(handle) => {
                        self.handle = true;
                        self.selection.begin_handle_drag(handle);
                    }
                    Hit::Inside | Hit::Outside => {
                        self.handle = false;
                        self.selection.begin_drag(at);
                    }
                }
            }
            Event::Move(at, mods, held) => {
                self.pointer = at;
                if self.frozen {
                    self.hover = self.target_at(at);
                }
                if held {
                    self.drag(at, mods);
                } else if self.down.take().is_some() {
                    self.selection.end_drag();
                    self.before_drag = None;
                    self.latch = None;
                }
            }
            Event::Up(at, mods) => {
                self.pointer = at;
                if let Some(down) = self.down {
                    if !self.moved && click_distance(down, at) {
                        self.selection.end_drag();
                        if !self.handle && !self.inside {
                            match self.latch.take() {
                                Some(Latch::Target(target)) => self.pick_target(Some(target)),
                                Some(Latch::Nothing) => self.pick_target(None),
                                // Nothing is taken and nothing changes.
                                Some(Latch::Declined) => {
                                    if let Some(before) = self.before_drag.take() {
                                        self.restore(before);
                                    }
                                }
                                None => self.pick_target(self.window_target_at(at)),
                            }
                        }
                    } else {
                        self.drag(at, mods);
                        self.selection.end_drag();
                    }
                }
                self.down = None;
                self.before_drag = None;
                self.latch = None;
            }
            Event::Key(Key::Escape | Key::Discard) if self.dragging() => {
                if let Some(before) = self.before_drag.take() {
                    self.restore(before);
                }
                self.down = None;
                self.latch = None;
            }
            Event::Right | Event::Key(Key::Escape) => {
                if !self.size.is_empty() {
                    self.size.clear();
                } else if self.selection.rect().is_some() {
                    self.selection.clear();
                    self.repeat = None;
                    self.rounded = None;
                    self.window = None;
                    self.full = false;
                } else {
                    self.close_elements();
                    return Some(Action::Cancel);
                }
            }
            Event::Key(Key::Close) => {
                self.close_elements();
                return Some(Action::Cancel);
            }
            Event::Key(Key::Discard) => return Some(Action::Discard),
            Event::Key(Key::Live) => return Some(Action::Live),
            Event::Key(Key::Colour) => return Some(Action::Colour),
            Event::Key(Key::LastRegion) => self.pick_last(),
            Event::Key(Key::Swallow) => {}
            Event::Key(Key::Unavailable(feature)) => self.hint = Some(feature),
            Event::Key(Key::Window) => self.pick_window(),
            Event::Key(Key::Full) => self.pick_display(),
            Event::Key(Key::Nudge(dx, dy, resize)) => {
                self.repeat = None;
                self.rounded = None;
                self.window = None;
                if resize {
                    self.selection.resize(dx, dy);
                } else {
                    self.selection.nudge(dx, dy);
                }
            }
            Event::Key(Key::Size('x')) if self.size.is_empty() => self.hint = Some("Redact"),
            Event::Key(Key::Size(c)) if self.size.len() < 24 => {
                if self.size.is_empty() && ('1'..='9').contains(&c) {
                    self.hint = Some("Size presets");
                }
                self.size.push(c);
            }
            Event::Key(Key::Size(_)) => {}
            Event::Key(Key::Backspace) => {
                self.size.pop();
            }
            Event::Key(Key::Enter) if !self.size.is_empty() => {
                if let Some((w, h)) = parse_size(&self.size) {
                    if self.selection.rect().is_none() {
                        self.selection.set_rect(Some(Rect::new(
                            self.pointer.x,
                            self.pointer.y,
                            1,
                            1,
                        )));
                    }
                    self.rounded = None;
                    self.window = None;
                    self.repeat = None;
                    self.selection.set_size(w, h);
                    self.size.clear();
                }
            }
            Event::Key(Key::Copy | Key::Enter) => {
                return self
                    .selection
                    .rect()
                    .filter(|r| !r.is_empty())
                    .map(|_| Action::Copy);
            }
            Event::Key(Key::Edit) => {
                if self.selection.rect().is_none() {
                    self.pick_window();
                }
                return self.selection.rect().map(|_| Action::Edit);
            }
            Event::Key(Key::CopyFile) => {
                return self
                    .selection
                    .rect()
                    .filter(|r| !r.is_empty())
                    .map(|_| Action::CopyFile);
            }
            Event::Key(Key::Save) => {
                return self
                    .selection
                    .rect()
                    .filter(|r| !r.is_empty())
                    .map(|_| Action::Save);
            }
        }
        None
    }

    fn restore(&mut self, before: DragStart) {
        self.selection = before.selection;
        self.rounded = before.rounded;
        self.window = before.window;
        self.full = before.full;
        self.repeat = before.repeat;
    }

    fn drag(&mut self, mut at: Pt, mods: Modifiers) {
        let Some(down) = self.down else {
            return;
        };
        if !self.moved && click_distance(down, at) {
            return;
        }
        self.rounded = None;
        self.window = None;
        self.repeat = None;
        self.moved = true;
        self.full = false;
        if !mods.ctrl && !mods.space {
            if !self.frozen {
                at.x = snap_edge(at.x, &self.edges.0, 8);
                at.y = snap_edge(at.y, &self.edges.1, 8);
            } else if let Some(index) = &self.index {
                // Until the scan has prepared the visible edges, nothing snaps.
                at = index.snap(at, 8);
            }
        }
        if self.handle {
            self.selection.drag_handle(at);
        } else {
            self.selection
                .drag_to(at, DragMods::new(mods.shift, mods.space));
        }
    }
}

fn click_distance(a: Pt, b: Pt) -> bool {
    let dx = a.x.abs_diff(b.x);
    let dy = a.y.abs_diff(b.y);
    dx <= 3 && dy <= 3 && dx * dx + dy * dy <= 9
}

#[cfg(test)]
mod tests {
    use super::*;

    use mdcap_capture::elements::test_support::{Feed, stream};

    const DESKTOP: Rect = Rect::new(-1400, -100, 2400, 1000);
    const MODS: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        space: false,
    };

    fn pick(id: usize, rect: Rect) -> Window {
        Window {
            identity: (id, 9),
            rect,
            pass_through: None,
            rounded: None,
        }
    }

    /// The frozen overlay's aiming over these windows, with a hand-fed scan whose index
    /// has arrived, painted once at tick 1000.
    fn frozen<'a>(windows: &'a [Window], at: Pt) -> (Aim<'a>, Feed) {
        let mut aim = Aim::new(DESKTOP, at, windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture();
        let (scan, feed) = stream(windows.to_vec(), vec![DESKTOP]);
        aim.scan = Some(scan);
        feed.ready();
        aim.elements_wake();
        assert!(aim.index.is_some());
        paint(&mut aim, 1000);
        (aim, feed)
    }

    /// What the painter does: the outline shows while nothing is selected or dragged.
    fn paint(aim: &mut Aim<'_>, tick: u32) -> Option<Rect> {
        let outline = (aim.selection.rect().is_none() && !aim.dragging())
            .then(|| aim.outline())
            .flatten();
        aim.presented(Shown::Outline(outline), tick);
        outline.map(|target| target.rect)
    }

    fn click(aim: &mut Aim<'_>, at: Pt, tick: u32) -> Option<Action> {
        aim.stamp(Some(tick));
        aim.event(Event::Down(at, MODS));
        paint(aim, tick);
        aim.stamp(Some(tick + 40));
        let action = aim.event(Event::Up(at, MODS));
        paint(aim, tick + 40);
        action
    }

    fn move_to(aim: &mut Aim<'_>, at: Pt, tick: i32) -> Option<Rect> {
        let tick = tick as u32;
        aim.stamp(Some(tick));
        aim.event(Event::Move(at, MODS, false));
        paint(aim, tick)
    }

    #[test]
    fn a_batch_never_changes_the_outline_and_a_click_takes_the_outline_that_was_shown() {
        let window = pick(42, Rect::new(-1200, -70, 300, 200));
        let windows = [window.clone()];
        let at = Pt::new(-1090, -31);
        let button = Rect::new(-1130, -50, 100, 60);
        let (mut aim, feed) = frozen(&windows, at);
        assert_eq!(aim.outline().unwrap().rect, window.rect);

        // The scan's wake is dispatched before the mouse-down that was already on its way.
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(aim.outline().unwrap().rect, window.rect);
        assert_eq!(paint(&mut aim, 1500), Some(window.rect));
        assert_eq!(click(&mut aim, at, 2000), None);
        assert_eq!(aim.selection.rect(), Some(window.rect));
        assert_eq!(aim.window, Some(window.identity));

        // Only a pointer move reads the new index.
        aim.event(Event::Key(Key::Escape));
        assert_eq!(paint(&mut aim, 2100), Some(window.rect));
        assert_eq!(
            move_to(&mut aim, Pt::new(at.x + 1, at.y), 2200),
            Some(button)
        );
        // A smaller control arriving while that outline is up does not replace it either.
        let smaller = Rect::new(-1100, -40, 16, 18);
        feed.publish(feed.batch(0, &[smaller]));
        aim.elements_wake();
        assert_eq!(paint(&mut aim, 2300), Some(button));
        // The index no longer offers the outlined rectangle, so the click is declined.
        assert_eq!(click(&mut aim, at, 2400), None);
        assert_eq!(aim.selection.rect(), None);

        feed.publish(feed.batch(0, &[button, smaller]));
        aim.elements_wake();
        assert_eq!(click(&mut aim, Pt::new(at.x + 2, at.y), 2600), None);
        assert_eq!(aim.selection.rect(), Some(button));
        assert_eq!(aim.window, None);
        assert_eq!(aim.rounded, None);
        assert_eq!(aim.event(Event::Key(Key::Copy)), Some(Action::Copy));
    }

    #[test]
    fn a_press_made_before_its_outline_could_be_seen_is_declined_and_changes_nothing() {
        let left = pick(1, Rect::new(-1200, -70, 300, 200));
        let right = pick(2, Rect::new(-800, -70, 300, 200));
        let windows = [left.clone(), right.clone()];
        let in_left = Pt::new(-1100, 0);
        let in_right = Pt::new(-700, 0);
        let (mut aim, _feed) = frozen(&windows, in_left);

        // Presses stamped before the paint of the outline, at it, and inside the settling
        // time. Each time the outline has just changed from the left window to the right.
        let mut base = 5000;
        for early in [-10, 0, 63] {
            assert_eq!(move_to(&mut aim, in_left, base), Some(left.rect));
            assert_eq!(move_to(&mut aim, in_right, base + 500), Some(right.rect));
            assert_eq!(click(&mut aim, in_right, (base + 500 + early) as u32), None);
            assert_eq!(aim.selection.rect(), None, "{early}");
            assert_eq!(aim.window, None);
            assert!(!aim.dragging());
            base += 2000;
        }
        // The same outline, seen for long enough.
        assert_eq!(move_to(&mut aim, in_left, base), Some(left.rect));
        assert_eq!(move_to(&mut aim, in_right, base + 500), Some(right.rect));
        click(&mut aim, in_right, (base + 564) as u32);
        assert_eq!(aim.selection.rect(), Some(right.rect));
        assert_eq!(aim.window, Some(right.identity));

        // A declined click leaves an existing selection as it was.
        let kept = Rect::new(-600, 300, 50, 40);
        aim.selection.set_rect(Some(kept));
        aim.window = None;
        aim.shown = Some((Shown::Outline(None), 20_000));
        assert_eq!(click(&mut aim, in_left, 20_010), None);
        assert_eq!(aim.selection.rect(), Some(kept));

        // With nothing outlined, a click outside the selection clears it and takes nothing.
        assert_eq!(click(&mut aim, in_left, 20_200), None);
        assert_eq!(aim.selection.rect(), None);
        assert_eq!(aim.window, None);

        // A press at a place the shown outline does not cover: the move there was never
        // painted, so no window is substituted for it.
        assert_eq!(move_to(&mut aim, in_left, 21_000), Some(left.rect));
        aim.stamp(Some(22_000));
        aim.event(Event::Move(in_right, MODS, false));
        aim.event(Event::Down(in_right, MODS));
        aim.event(Event::Up(in_right, MODS));
        assert_eq!(aim.selection.rect(), None);

        // Before anything was painted at all, nothing can be clicked.
        let mut unpainted = Aim::new(DESKTOP, in_left, &windows, &[], &Mode::Select);
        unpainted.aim_at_frozen_picture();
        unpainted.event(Event::Down(in_left, MODS));
        unpainted.event(Event::Up(in_left, MODS));
        assert_eq!(unpainted.selection.rect(), None);
    }

    #[test]
    fn a_replayed_script_clicks_what_was_painted_without_waiting() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let windows = [window.clone()];
        let at = Pt::new(-1100, 0);
        let (mut aim, _feed) = frozen(&windows, Pt::new(0, 500));
        aim.stamp(None);
        aim.event(Event::Move(at, MODS, false));
        assert_eq!(paint(&mut aim, 1000), Some(window.rect));
        aim.event(Event::Down(at, MODS));
        aim.event(Event::Up(at, MODS));
        assert_eq!(aim.selection.rect(), Some(window.rect));
    }

    #[test]
    fn a_withdrawn_window_offers_neither_itself_nor_the_window_behind_it() {
        let front = pick(1, Rect::new(-1200, -70, 300, 200));
        let rear = pick(2, Rect::new(-1300, -90, 600, 400));
        let windows = [front.clone(), rear.clone()];
        let at = Pt::new(-1100, 0);
        let button = Rect::new(-1150, -20, 100, 60);
        let (mut aim, feed) = frozen(&windows, at);
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 1100), Some(button));

        // A later look finds the front window moved. The outline on screen stays as it
        // is, and a click on it is declined.
        feed.publish(feed.withdrawal(0));
        aim.elements_wake();
        assert_eq!(paint(&mut aim, 1200), Some(button));
        assert_eq!(click(&mut aim, at, 2000), None);
        assert_eq!(aim.selection.rect(), None);
        // Once the pointer moves there is no target where the picture shows that window.
        assert_eq!(move_to(&mut aim, Pt::new(at.x + 1, at.y), 2100), None);
        assert_eq!(click(&mut aim, Pt::new(at.x + 1, at.y), 2300), None);
        assert_eq!(aim.selection.rect(), None);
        aim.event(Event::Key(Key::Window));
        assert_eq!(aim.selection.rect(), None);
        // Its controls cannot come back, and its edges no longer snap.
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 2400), None);
        // Where the rear window shows, it is still offered.
        let in_rear = Pt::new(-800, 200);
        assert_eq!(move_to(&mut aim, in_rear, 2500), Some(rear.rect));
        click(&mut aim, in_rear, 2600);
        assert_eq!(aim.window, Some(rear.identity));
    }

    #[test]
    fn a_replaced_picture_or_live_mode_ends_the_element_offers() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let windows = [window.clone()];
        let at = Pt::new(-1100, 0);
        let button = Rect::new(-1150, -20, 100, 60);
        let (mut aim, feed) = frozen(&windows, at);
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 1100), Some(button));

        // The display's picture is repainted from another source: the control goes, the
        // window stays.
        aim.picture_replaced(DESKTOP);
        assert_eq!(click(&mut aim, at, 2000), None);
        assert_eq!(aim.selection.rect(), None);
        assert_eq!(move_to(&mut aim, at, 2100), Some(window.rect));
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 2200), Some(window.rect));

        // Entering live mode cancels the scan. On the live desktop a click takes the
        // window under it, as before.
        let (mut aim, feed) = frozen(&windows, at);
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 1100), Some(button));
        aim.close_elements();
        assert!(feed.canceled());
        assert!(aim.scan_finished());
        assert_eq!(aim.outline().unwrap().rect, window.rect);
        aim.presented(Shown::Live, 1200);
        aim.stamp(Some(2000));
        aim.event(Event::Down(at, MODS));
        aim.event(Event::Up(at, MODS));
        assert_eq!(aim.selection.rect(), Some(window.rect));
        assert_eq!(aim.window, Some(window.identity));

        // Closing the overlay cancels it too.
        let (mut aim, feed) = frozen(&windows, at);
        assert_eq!(aim.event(Event::Close), Some(Action::DisplaysChanged));
        assert!(feed.canceled());
    }

    #[test]
    fn a_frozen_drag_snaps_only_to_visible_edges_from_the_index() {
        let rear = pick(1, Rect::new(-1000, 100, 400, 300));
        let front = pick(2, Rect::new(-1100, 50, 200, 200));
        let windows = [front.clone(), rear.clone()];
        let drag = |aim: &mut Aim<'_>, to: Pt| {
            aim.selection.set_rect(None);
            aim.stamp(None);
            aim.event(Event::Down(Pt::new(-300, 700), MODS));
            aim.event(Event::Move(to, MODS, true));
            aim.event(Event::Up(to, MODS));
            let rect = aim.selection.rect().unwrap();
            Pt::new(rect.x, rect.y)
        };

        // Before the index arrives nothing snaps, not even to a plain window rectangle.
        let mut aim = Aim::new(DESKTOP, Pt::new(0, 0), &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture();
        let (scan, feed) = stream(windows.to_vec(), vec![DESKTOP]);
        aim.scan = Some(scan);
        assert_eq!(drag(&mut aim, Pt::new(-597, 104)), Pt::new(-597, 104));
        feed.ready();
        aim.elements_wake();

        // The rear window's top edge where it can be seen.
        assert_eq!(drag(&mut aim, Pt::new(-700, 104)), Pt::new(-700, 100));
        // Its left edge is behind the front window down to y = 250 and visible below.
        assert_eq!(drag(&mut aim, Pt::new(-997, 180)), Pt::new(-997, 180));
        assert_eq!(drag(&mut aim, Pt::new(-997, 300)), Pt::new(-1000, 300));
        // Its top edge does not continue behind the front window.
        assert_eq!(drag(&mut aim, Pt::new(-950, 103)), Pt::new(-950, 103));
        // Ctrl turns snapping off.
        aim.selection.set_rect(None);
        let ctrl = Modifiers { ctrl: true, ..MODS };
        aim.event(Event::Down(Pt::new(-300, 700), ctrl));
        aim.event(Event::Up(Pt::new(-700, 104), ctrl));
        assert_eq!(aim.selection.rect().unwrap().y, 104);
    }

    #[test]
    fn shift_escape_cancels_a_drag_or_resize_before_discarding() {
        let bounds = Rect::new(0, 0, 200, 150);
        let original = Rect::new(30, 30, 60, 50);
        let mut aim = Aim::new(bounds, Pt::new(30, 30), &[], &[], &Mode::Select);
        let mods = Modifiers {
            shift: true,
            ..Default::default()
        };
        for (start, key) in [
            (Pt::new(2, 2), Key::Escape),
            (Pt::new(30, 30), Key::Discard),
        ] {
            aim.selection.set_rect(Some(original));
            aim.event(Event::Down(start, mods));
            aim.event(Event::Move(Pt::new(14, 11), mods, true));
            assert_ne!(aim.selection.rect(), Some(original));
            assert_eq!(aim.event(Event::Key(key)), None);
            aim.event(Event::Up(start, mods));
            assert_eq!(aim.selection.rect(), Some(original));
        }
        assert_eq!(aim.event(Event::Key(Key::Discard)), Some(Action::Discard));
    }

    #[test]
    fn window_rounding_is_retained_for_a_pick_and_cleared_when_resized() {
        let bounds = Rect::new(0, 0, 200, 150);
        let frame = Rect::new(10, 10, 100, 100);
        let rounded = mdcap_model::overlay::Rounded { frame, radius: 8 };
        let windows = [Window {
            identity: (0, 0),
            rect: frame,
            pass_through: None,
            rounded: Some(rounded),
        }];
        let mut aim = Aim::new(bounds, Pt::new(20, 20), &windows, &[], &Mode::Select);
        aim.event(Event::Key(Key::Window));
        assert_eq!(aim.rounded, Some(rounded));
        aim.event(Event::Key(Key::Nudge(1, 0, true)));
        assert_eq!(aim.rounded, None);
    }

    #[test]
    fn last_region_key_and_discard_are_distinct_from_ordinary_escape() {
        let bounds = Rect::new(0, 0, 200, 150);
        let mut aim = Aim::new(bounds, Pt::new(0, 0), &[], &[], &Mode::Select);
        aim.event(Event::Key(Key::LastRegion));
        assert!(aim.wants_last);
        let bounds = Rect::new(8, 9, 10, 11);
        aim.last = Some(RepeatRegion {
            pieces: vec![bounds],
            bounds,
        });
        aim.pick_last();
        assert_eq!(aim.selection.rect(), Some(bounds));
        assert_eq!(aim.event(Event::Key(Key::Discard)), Some(Action::Discard));
        assert_eq!(aim.event(Event::Key(Key::Escape)), None);
        assert_eq!(aim.event(Event::Key(Key::Escape)), Some(Action::Cancel));
    }

    #[test]
    fn window_and_exact_size_keep_their_within_desktop_origin_after_dragging_across_displays() {
        let left = Display {
            id: 0,
            rect: Rect::new(-600, 0, 600, 400),
            dpi: 144,
        };
        let right = Display {
            id: 0,
            rect: Rect::new(0, 100, 800, 500),
            dpi: 96,
        };
        let all = left.rect.union(right.rect);
        let window = Window {
            identity: (0, 0),
            rect: Rect::new(200, 170, 140, 130),
            pass_through: None,
            rounded: None,
        };
        let windows = [window];
        let displays = [left, right];
        let mut aim = Aim::new(all, Pt::new(-300, 30), &windows, &displays, &Mode::Select);
        let mods = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        aim.event(Event::Down(Pt::new(-300, 130), mods));
        aim.event(Event::Up(Pt::new(500, 300), mods));
        assert_eq!(aim.selection.rect(), Some(Rect::new(-300, 130, 800, 170)));
        aim.event(Event::Move(Pt::new(230, 210), mods, false));
        assert_eq!(aim.hover().unwrap().rect, windows[0].rect);
        aim.event(Event::Key(Key::Window));
        assert_eq!(aim.selection.rect(), Some(windows[0].rect));
        for c in "700x100".chars() {
            aim.event(Event::Key(Key::Size(c)));
        }
        assert_eq!(aim.event(Event::Key(Key::Enter)), None);
        assert_eq!(aim.selection.rect(), Some(Rect::new(200, 170, 600, 100)));
        aim.event(Event::Key(Key::Full));
        aim.event(Event::Key(Key::Full));
        aim.event(Event::Down(Pt::new(-70, 210), mods));
        aim.event(Event::Up(Pt::new(-68, 212), mods));
        assert_eq!(aim.selection.rect(), Some(all));
        assert!(!aim.dragging());
    }

    #[test]
    fn the_toolbar_goes_to_the_largest_intersection_when_the_corner_is_in_a_gap() {
        let left = Display {
            id: 0,
            rect: Rect::new(-200, 50, 200, 200),
            dpi: 144,
        };
        let right = Display {
            id: 0,
            rect: Rect::new(0, 0, 400, 250),
            dpi: 96,
        };
        let displays = [left, right];
        let all = left.rect.union(right.rect);
        let aim = Aim::new(all, Pt::new(100, 10), &[], &displays, &Mode::Display);
        assert_eq!(aim.display_at(Pt::new(-1, 0)), all);
        assert_eq!(
            aim.control_display(Rect::new(-40, 0, 200, 200)),
            Some(right)
        );
        assert_eq!(
            aim.control_display(Rect::new(-40, 60, 200, 200)),
            Some(left)
        );
        assert_eq!(aim.control_display(Rect::new(-40, 0, 30, 40)), None);
    }

    #[test]
    fn clicks_allow_three_pixels_of_jitter_and_layered_hit_testing_breaks_z_order_ties() {
        let bounds = Rect::new(0, 0, 300, 200);
        let click = Pt::new(10, 11);
        let seen = Pt::new(13, 11);
        let windows = [
            Window {
                identity: (0, 0),
                rect: Rect::new(0, 0, 100, 80),
                pass_through: Some(seen),
                rounded: None,
            },
            Window {
                identity: (0, 0),
                rect: Rect::new(0, 0, 200, 150),
                pass_through: None,
                rounded: None,
            },
        ];
        let mut aim = Aim::new(bounds, click, &windows, &[], &Mode::Window);
        let mods = Modifiers::default();
        aim.event(Event::Down(click, mods));
        aim.event(Event::Move(Pt::new(12, 12), mods, true));
        aim.event(Event::Up(seen, mods));
        assert_eq!(aim.selection.rect(), Some(windows[1].rect));
        aim.event(Event::Right);
        aim.event(Event::Down(click, mods));
        aim.event(Event::Up(Pt::new(14, 12), mods));
        assert_eq!(aim.selection.rect(), Some(Rect::new(10, 11, 4, 1)));
    }

    #[test]
    fn modifiers_and_command_events_are_reduced_without_system_input() {
        let boundary = Rect::new(0, 0, 400, 300);
        let windows = [Window {
            identity: (0, 0),
            rect: Rect::new(70, 70, 80, 80),
            pass_through: None,
            rounded: None,
        }];
        let mut aim = Aim::new(boundary, Pt::new(40, 40), &windows, &[], &Mode::Select);
        let normal = Modifiers::default();
        aim.event(Event::Down(Pt::new(40, 40), normal));
        assert!(aim.dragging());
        aim.event(Event::Move(Pt::new(66, 64), normal, true));
        assert_eq!(aim.selection.rect(), Some(Rect::new(40, 40, 30, 30)));
        aim.event(Event::Up(
            Pt::new(66, 64),
            Modifiers {
                ctrl: true,
                ..normal
            },
        ));
        assert_eq!(aim.selection.rect(), Some(Rect::new(40, 40, 26, 24)));
        aim.event(Event::Key(Key::Nudge(1, 0, false)));
        aim.event(Event::Key(Key::Nudge(1, 0, true)));
        assert_eq!(aim.selection.rect(), Some(Rect::new(41, 40, 27, 24)));
        assert_eq!(aim.event(Event::Key(Key::CopyFile)), Some(Action::CopyFile));
        assert_eq!(aim.event(Event::Key(Key::Save)), Some(Action::Save));
        aim.event(Event::Key(Key::Unavailable("Live capture")));
        assert_eq!(aim.hint, Some("Live capture"));
        aim.event(Event::Key(Key::Swallow));
        assert_eq!(aim.hint, Some("Live capture"));
        aim.event(Event::Key(Key::Size('5')));
        assert_eq!(aim.hint, Some("Size presets"));
        aim.event(Event::Key(Key::Backspace));
        assert!(aim.size.is_empty());
        assert_eq!(aim.event(Event::Close), Some(Action::DisplaysChanged));
        assert_eq!(aim.event(Event::Key(Key::Close)), Some(Action::Cancel));
        assert!(!Action::NoWindow.uses_selection());
        assert!(Action::Quiet.uses_selection());
    }

    #[test]
    fn a_drag_can_be_resized_then_confirmed_and_escape_goes_back() {
        let mut aim = Aim::new(
            Rect::new(-200, 0, 400, 300),
            Pt::new(0, 0),
            &[],
            &[],
            &Mode::Select,
        );
        let mods = Modifiers::default();
        aim.event(Event::Down(Pt::new(-100, 20), mods));
        aim.event(Event::Up(Pt::new(20, 90), mods));
        assert_eq!(aim.selection.rect(), Some(Rect::new(-100, 20, 120, 70)));
        aim.event(Event::Down(Pt::new(20, 90), mods));
        aim.event(Event::Up(Pt::new(50, 110), mods));
        assert_eq!(aim.selection.rect(), Some(Rect::new(-100, 20, 150, 90)));
        assert_eq!(aim.event(Event::Key(Key::Enter)), Some(Action::Copy));
        assert_eq!(aim.event(Event::Key(Key::Escape)), None);
        assert_eq!(aim.event(Event::Key(Key::Escape)), Some(Action::Cancel));
    }

    #[test]
    fn a_window_hit_uses_z_order_and_the_second_full_key_uses_all_displays() {
        let left = Display {
            id: 0,
            rect: Rect::new(-800, 0, 800, 600),
            dpi: 144,
        };
        let right = Display {
            id: 0,
            rect: Rect::new(0, 0, 1200, 900),
            dpi: 96,
        };
        let displays = [left, right];
        let top = Rect::new(-40, 30, 80, 70);
        let windows = [
            Window {
                identity: (0, 0),
                rect: top,
                pass_through: None,
                rounded: None,
            },
            Window {
                identity: (0, 0),
                rect: right.rect,
                pass_through: None,
                rounded: None,
            },
        ];
        let all = left.rect.union(right.rect);
        let point = Pt::new(15, 45);
        let mut aim = Aim::new(all, point, &windows, &displays, &Mode::Window);
        aim.event(Event::Down(point, Modifiers::default()));
        aim.event(Event::Up(point, Modifiers::default()));
        assert_eq!(aim.selection.rect(), Some(top));
        aim.event(Event::Move(Pt::new(-90, 10), Modifiers::default(), false));
        aim.event(Event::Key(Key::Full));
        assert_eq!(aim.selection.rect(), Some(left.rect));
        aim.event(Event::Key(Key::Full));
        assert_eq!(aim.selection.rect(), Some(all));
    }
}
