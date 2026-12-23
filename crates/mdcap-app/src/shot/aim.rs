//! Event-driven aiming state. The caller supplies layout, pointer events and window order.

mod arm;

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    sync::mpsc::TryRecvError,
};

use mdcap_capture::{
    Display, Event, HINT_FREEFORM, HINT_POINTER, Key, Modifiers, Wake, Window,
    elements::{ElementFreeze, ElementIndex, ElementScan, ScanEvent, ScanLimits, WindowGeometry},
};
use mdcap_draw::scene::Screen;
use mdcap_model::{
    geom::{Pt, Rect},
    keytable::Mode,
    outline::Outline,
    overlay::RepeatRegion,
    select::{DragMods, Hit, Selection, parse_size},
    settings::Preset,
    snap::{edges_of, snap_edge},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Copy,
    CopyFile,
    Drag,
    Keep,
    Edit,
    /// Keep the picture on the screen where it was taken.
    Pin,
    Save,
    Cancel,
    DisplaysChanged,
    NoWindow,
    Quiet,
    Discard,
    Live,
    Colour,
    /// Show or hide the captured pointer.
    Pointer,
    /// Scroll what is selected and join it to one page.
    Scroll,
}

impl Action {
    pub fn uses_selection(self) -> bool {
        matches!(
            self,
            Self::Copy
                | Self::CopyFile
                | Self::Drag
                | Self::Keep
                | Self::Save
                | Self::Quiet
                | Self::Edit
                | Self::Pin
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
    /// The line a freeform selection was drawn as, where it was drawn. [`Aim::cut`] is the
    /// line as the selection has it now.
    freeform: Option<Outline>,
    pub wants_last: bool,
    /// The window picks of the picture on screen: the first freeze's, or after a refreeze
    /// the list read with it.
    pub(crate) windows: Cow<'a, [Window]>,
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
    /// What the last paint put on screen.
    shown: Option<Shown>,
    /// The outline last shown, and the input clock's reading at the paint that first
    /// showed it in place of a different one. Hiding it and showing it again changes
    /// nothing here.
    seen: Option<(Option<HoverTarget>, u32)>,
    /// What the scan said about each window, for the capture's log.
    element_log: Vec<String>,
    /// When the event being reduced happened, by the input clock. `None` for a replayed
    /// script, which sees nothing and waits for nothing.
    input_tick: Option<u32>,
    latch: Option<Latch>,
    scan: Option<ElementScan>,
    /// What the frozen picture on screen shows of each window, by position in `windows`.
    /// Worked out at the freeze, and again at a refreeze; none in live mode, or when it
    /// would have taken too long.
    geometry: Option<WindowGeometry>,
    /// The verified controls of the first freeze. Only the first freeze has them, and only
    /// until live mode, a refreeze or the overlay's end.
    controls: Option<ElementIndex>,
    /// The first freeze's window list and geometry, for when the overlay falls back to
    /// that picture after live capture fails.
    key: Option<(Cow<'a, [Window]>, Option<WindowGeometry>)>,
    /// The live desktop is on screen, by the last [`Aim::picture_live`].
    live: bool,
    presets: Vec<Preset>,
    /// The tool the next press on the picture uses instead of selecting.
    armed: Option<arm::Armed>,
    /// Something to say beside the pointer until the next press or key.
    note: Option<String>,
    /// Each display's part outside the taskbar, in the displays' order: where panels go.
    works: Vec<Rect>,
    /// The mode bar's Window: only whole windows are outlined.
    pub whole_windows: bool,
    /// The mode bar's Scrolling: what is selected is scrolled at once.
    pub scrolling: bool,
    /// The size tag was pressed: every digit goes to a size, also one that has a preset.
    pub sizing: bool,
    /// What the mode bar was pressed for that needs another capture.
    pub follow: Option<Follow>,
    /// The edges the last drag snapped to.
    snapped: (Option<i32>, Option<i32>),
    /// Where the size tag was painted, in device pixels.
    size_tag: Cell<Option<Rect>>,
    /// The last window that was named, and its program's name.
    program: RefCell<Option<((usize, u32), String)>>,
}

/// What comes after this overlay, for which it closes without a capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Follow {
    Capture(Mode),
    /// The Settings page with the sizes.
    Settings,
}

/// An edge of something on the screen that a dragged corner took over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Snapped {
    X(i32),
    Y(i32),
}

/// A press this soon after the outline became a different one was not aimed at it, and
/// takes the whole window under the press instead. The change needs up to two display
/// frames to reach the screen, the two readings of the input clock are each up to 16 ms
/// coarse, and nobody reacts to a new outline faster than this.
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
    /// The frozen picture, with this outline, or none where nothing is under the pointer.
    Outline(Option<HoverTarget>),
    /// The frozen picture with a selection up or a drag going on, which hide the outline.
    Hidden,
    /// The live desktop, which has no outline. A click there takes the window under it.
    Live,
}

#[derive(Clone, Copy)]
enum Latch {
    Nothing,
    Target(HoverTarget),
}

struct DragStart {
    selection: Selection,
    rounded: Option<mdcap_model::overlay::Rounded>,
    window: Option<(usize, u32)>,
    full: bool,
    repeat: Option<RepeatRegion>,
    freeform: Option<Outline>,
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
            freeform: None,
            wants_last: false,
            windows: Cow::Borrowed(windows),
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
            seen: None,
            element_log: Vec::new(),
            input_tick: None,
            latch: None,
            scan: None,
            geometry: None,
            controls: None,
            key: None,
            live: false,
            presets: Vec::new(),
            armed: None,
            note: None,
            works: displays.iter().map(|display| display.rect).collect(),
            whole_windows: false,
            scrolling: *mode == Mode::Scroll,
            sizing: false,
            follow: None,
            snapped: (None, None),
            size_tag: Cell::new(None),
            program: RefCell::new(None),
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

    #[cfg(test)]
    pub fn work_in(&mut self, works: Vec<Rect>) {
        self.works = works;
    }

    /// Takes in where the taskbars are.
    pub fn find_works(&mut self) {
        let works = self
            .displays
            .iter()
            .map(|d| mdcap_capture::work_area(d.rect));
        self.works = works.collect();
    }

    /// A display as the painter needs it.
    pub fn screen(&self, display: &Display) -> Screen {
        let at = self.displays.iter().position(|d| d.rect == display.rect);
        Screen {
            rect: display.rect,
            work: at.map_or(display.rect, |i| self.works[i]),
            dpi: display.dpi,
        }
    }

    pub fn screens(&self) -> impl Iterator<Item = Screen> {
        self.displays.iter().map(|display| self.screen(display))
    }

    pub fn screen_at(&self, at: Pt) -> Option<Screen> {
        self.screens().find(|screen| screen.rect.contains(at))
    }

    /// Aims at what is to be scrolled: a region, or a window or a part of one.
    pub fn aim_to_scroll(&mut self) {
        self.outline_windows(false);
        self.scrolling = true;
    }

    /// Outlines whole windows alone, or their parts again. Another tool is put away.
    pub fn outline_windows(&mut self, whole: bool) {
        self.put_away();
        self.scrolling = false;
        self.whole_windows = whole;
        if self.frozen {
            self.hover = self.target_at(self.pointer);
        }
    }

    /// Whether the held button draws a new rectangle, rather than moving a handle.
    pub fn drawing_region(&self) -> bool {
        self.down.is_some() && !self.handle
    }

    /// The edges the held drag lies on now.
    pub fn snapped(&self) -> impl Iterator<Item = Snapped> {
        let (x, y) = self.snapped;
        let held = self.down.is_some();
        let edges = [x.map(Snapped::X), y.map(Snapped::Y)];
        edges.into_iter().flatten().filter(move |_| held)
    }

    /// The program whose window a target is, as the library names it. None for a part of one:
    /// nothing here knows what a control is called.
    pub fn program(&self, target: &HoverTarget) -> Option<String> {
        let id = target.window.filter(|_| !target.element)?;
        let mut known = self.program.borrow_mut();
        if known.as_ref().is_none_or(|(of, _)| *of != id) {
            *known = Some((id, mdcap_capture::foreground_source(id.0).app));
        }
        let name = known.as_ref().map(|(_, name)| name.clone());
        name.filter(|name| !name.is_empty())
    }

    /// The shape a selection keeps, as "16 : 9".
    pub fn ratio(&self) -> Option<String> {
        let (w, h) = self.selection.aspect()?;
        Some(format!("{w} : {h}"))
    }

    /// Remembers where the size tag is; a press on it types a size.
    pub fn show_size_at(&self, tag: Option<Rect>) {
        self.size_tag.set(tag);
    }

    /// Starts typing the size of the selection.
    pub fn type_size(&mut self) {
        self.size.clear();
        self.sizing = true;
    }

    pub fn on_size(&self, at: Pt) -> bool {
        self.selection.rect().is_some()
            && !self.dragging()
            && self.size_tag.get().is_some_and(|tag| tag.contains(at))
    }

    #[cfg(test)]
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

    /// The window pick at the point, by the window list alone: for the live desktop, the
    /// recording picker, and a frozen picture whose geometry took too long.
    fn listed_target_at(&self, at: Pt) -> Option<HoverTarget> {
        let (position, window) = self.window_at(at)?;
        Some(HoverTarget {
            rect: window.rect.intersect(self.all)?,
            rounded: window.rounded,
            window: Some(window.identity),
            position,
            element: false,
        })
    }

    /// The whole window the frozen picture shows at the point.
    ///
    /// With the freeze's geometry, which is there from the first paint and owes nothing
    /// to the scan, this is the frontmost pick at the point, and only if nothing in the
    /// stacking record covers it there. Where the picture shows something that is no pick,
    /// the window behind is covered. A maximised window is cut to its monitor.
    fn window_target_at(&self, at: Pt) -> Option<HoverTarget> {
        let mut target = self.listed_target_at(at)?;
        let Some(geometry) = &self.geometry else {
            return Some(target);
        };
        if !geometry.window_shows(target.position, at) {
            return None;
        }
        if let Some(monitor) = geometry.window_clip(target.position) {
            target.rect = target.rect.intersect(monitor)?;
        }
        Some(target)
    }

    /// The smallest verified control under the point, or else its window.
    fn target_at(&self, at: Pt) -> Option<HoverTarget> {
        let window = self.window_target_at(at)?;
        if self.whole_windows {
            return Some(window);
        }
        let element = self
            .controls
            .as_ref()
            .and_then(|controls| controls.element_in(window.position, at))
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

    /// Whether the target is still offered for a press at this point.
    fn offered(&self, target: &HoverTarget, at: Pt) -> bool {
        if target.element {
            self.controls
                .as_ref()
                .is_some_and(|controls| controls.offers(target.position, target.rect))
        } else {
            self.geometry
                .as_ref()
                .is_none_or(|geometry| geometry.window_shows(target.position, at))
        }
    }

    /// Switches to the rules of the frozen screenshot overlay.
    ///
    /// The hover target changes only when the pointer moves. A click takes the outline
    /// the last paint put on screen when that is certainly the one the press was aimed
    /// at, and otherwise the whole window the freeze shows under the press. A dragged edge
    /// snaps only to the visible edges the element index holds. Without this call (the
    /// recording picker) a click hit-tests the window list when the button is released
    /// and edges snap to every window rectangle.
    ///
    /// `index` is the first freeze's ([`ElementFreeze::index`]): its geometry says which
    /// window shows where and where the visible edges run, and the scan adds controls
    /// to it. The geometry is complete before the first paint, so whole windows, `W` and
    /// snapping never wait for the scan or depend on it. Without one (no metadata could be
    /// read, or the geometry took too long) the window list alone decides.
    pub fn aim_at_frozen_picture(&mut self, index: Option<ElementIndex>) {
        self.frozen = true;
        self.geometry = index.as_ref().map(ElementIndex::geometry);
        self.key = Some((self.windows.clone(), self.geometry.clone()));
        self.live = false;
        self.controls = index;
        self.hover = self.target_at(self.pointer);
    }

    /// The live desktop is on screen. The first freeze's controls end for good, and
    /// no frozen geometry describes what is shown: a click takes the listed window.
    pub fn picture_live(&mut self) {
        self.close_elements();
        self.geometry = None;
        self.live = true;
        self.outline_cannot_be_drawn();
        self.seen = None;
        self.cancel_press();
        self.hover = self.listed_target_at(self.pointer);
    }

    /// A picture frozen in live mode is on screen, with the window list read with it and
    /// the geometry worked out for it (`None` when it took too long or there was no
    /// stacking record: then that list alone decides). Whole windows are offered as on
    /// the first freeze, covered and cut alike; controls are not.
    pub fn refrozen(&mut self, windows: Vec<Window>, geometry: Option<WindowGeometry>) {
        self.close_elements();
        self.windows = Cow::Owned(windows);
        self.geometry = geometry;
        self.live = false;
        self.seen = None;
        self.cancel_press();
        self.hover = self.target_at(self.pointer);
    }

    /// A press held across a change of picture was aimed at one no longer on screen: its
    /// release takes nothing.
    fn cancel_press(&mut self) {
        if self.latch.is_some() {
            self.latch = Some(Latch::Nothing);
        }
    }

    /// Whether the last picture change was to the live desktop.
    pub fn showing_live(&self) -> bool {
        self.live
    }

    /// Live capture failed and the overlay shows the first freeze again: its window list
    /// and geometry decide once more. Its controls ended with live mode and stay ended.
    pub fn back_to_key(&mut self) {
        let Some((windows, geometry)) = self.key.clone() else {
            return;
        };
        self.close_elements();
        self.windows = windows;
        self.geometry = geometry;
        self.live = false;
        self.seen = None;
        self.cancel_press();
        self.hover = self.target_at(self.pointer);
    }

    /// The outline to paint while nothing is selected or dragged.
    pub fn outline(&self) -> Option<HoverTarget> {
        if self.frozen {
            self.hover
        } else {
            self.listed_target_at(self.pointer)
        }
    }

    /// Records what a finished paint left on screen. `tick` is the input clock now.
    ///
    /// An outline counts as seen from the paint that first showed it over this picture.
    /// The live desktop is another picture: an outline shown again after it, over a
    /// refrozen one, is new.
    pub fn presented(&mut self, shown: Shown, tick: u32) {
        match shown {
            Shown::Outline(target) if self.seen.is_none_or(|(before, _)| before != target) => {
                self.seen = Some((target, tick));
            }
            Shown::Live => self.seen = None,
            // While the outline is hidden the pointer may leave the target and come back.
            // The outline shown again then is a new one.
            Shown::Hidden if self.seen.is_some_and(|(before, _)| before != self.hover) => {
                self.seen = None;
            }
            Shown::Outline(_) | Shown::Hidden => {}
        }
        self.shown = Some(shown);
    }

    /// Says when the next event happened, by the input clock.
    pub fn stamp(&mut self, tick: Option<u32>) {
        self.input_tick = tick;
    }

    /// What a press at this point takes, decided when the button goes down.
    fn latch_at(&self, at: Pt) -> Latch {
        let taken = if self.selection.rect().is_some() {
            // No outline is up. A click outside the selection only clears it, on the
            // frozen picture and the live desktop alike.
            None
        } else if self.shown == Some(Shown::Live) {
            self.listed_target_at(at)
        } else {
            self.certain_outline(at)
                .or_else(|| self.window_target_at(at))
        };
        taken.map_or(Latch::Nothing, Latch::Target)
    }

    /// The outline on screen, if the press was certainly aimed at it: it covers the
    /// press, is still offered there, and has been this outline for long enough to have
    /// been seen by the time the press was made.
    fn certain_outline(&self, at: Pt) -> Option<HoverTarget> {
        let Some(Shown::Outline(Some(target))) = self.shown else {
            return None;
        };
        let (seen, since) = self.seen?;
        (seen == Some(target)
            && target.rect.contains(at)
            && self.offered(&target, at)
            && self
                .input_tick
                .is_none_or(|tick| (tick.wrapping_sub(since) as i32) >= SETTLE_MS))
        .then_some(target)
    }

    /// Starts looking for controls in the first freeze's windows. Call only with the
    /// overlay open and after its first paint. If the scan cannot start, nothing else
    /// changes: windows are offered as before and controls never are.
    pub fn start_elements(&mut self, freeze: ElementFreeze, limits: ScanLimits, wake: Wake) {
        self.set_element_scan(ElementScan::start(freeze, limits, Some(wake)));
    }

    fn set_element_scan(&mut self, start: std::io::Result<ElementScan>) {
        match start {
            Ok(scan) => self.scan = Some(scan),
            Err(error) => self
                .element_log
                .push(format!("elements not started: {error}")),
        }
    }

    /// Stops element detection for good: the overlay is closing, or the picture on screen
    /// is no longer the first freeze. The scan and its controls end; the window geometry
    /// of the picture on screen is not theirs and stays.
    pub fn close_elements(&mut self) {
        self.scan = None;
        self.controls = None;
        if self.frozen {
            self.hover = self.target_at(self.pointer);
        }
    }

    /// Takes in whatever the scan has reported. This never changes the hover target or
    /// what is painted: the next pointer move reads the updated index.
    pub fn elements_wake(&mut self) {
        while let Some(scan) = &self.scan {
            match scan.try_recv() {
                Ok(event) => self.scan_event(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.scan = None;
                    self.element_log.push("elements scan ended".into());
                }
            }
        }
    }

    fn scan_event(&mut self, event: ScanEvent) {
        match event {
            ScanEvent::Prepared { windows, eligible } => self
                .element_log
                .push(format!("elements windows={windows} eligible={eligible}")),
            ScanEvent::Elements(batch) => {
                let line = format!(
                    "elements window={} offered={}",
                    batch.window_index(),
                    batch.elements().len()
                );
                if self
                    .controls
                    .as_mut()
                    .is_some_and(|controls| controls.apply(batch))
                {
                    self.element_log.push(line);
                }
            }
            ScanEvent::Withdrawn(gone) => {
                let window = gone.window_index();
                if self
                    .controls
                    .as_mut()
                    .is_some_and(|controls| controls.withdraw(gone))
                {
                    self.element_log
                        .push(format!("elements window={window} withheld=moved"));
                }
            }
            ScanEvent::Withheld {
                window_index,
                reason,
            } => self.element_log.push(format!(
                "elements window={window_index} withheld={}",
                reason.as_str()
            )),
        }
    }

    /// What the scan has said about each window since the last call: how many windows
    /// were eligible, and for each one asked, how many control pieces it offers or why it
    /// offers none.
    pub fn take_element_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.element_log)
    }

    /// The picture shown on this display is no longer the frozen GDI copy.
    pub fn picture_replaced(&mut self, display: Rect) {
        if let Some(controls) = &mut self.controls {
            controls.picture_replaced(display);
        }
        // The outline painted next must not be a control that is no longer offered.
        if self.frozen {
            self.hover = self.target_at(self.pointer);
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
        self.freeform = None;
        self.window = target.and_then(|target| target.window);
        self.rounded = target.and_then(|target| target.rounded);
        self.selection.set_rect(target.map(|target| target.rect));
    }

    pub fn pick_last(&mut self) {
        if let Some(region) = &self.last {
            self.rounded = None;
            self.window = None;
            self.freeform = None;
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
        self.freeform = None;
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
        if matches!(event, Event::Down(..) | Event::Right | Event::Key(_)) {
            self.note = None;
        }
        if self.sizing
            && self.size.is_empty()
            && matches!(event, Event::Right | Event::Key(Key::Enter | Key::Escape))
        {
            self.sizing = false;
            return None;
        }
        // A size is typed until it is set or anything else is done.
        self.sizing &= matches!(
            event,
            Event::Move(..) | Event::Wake | Event::Key(Key::Size(_) | Key::Backspace)
        );
        if let Some(handled) = self.armed_event(event) {
            return handled;
        }
        match event {
            Event::Close => {
                self.close_elements();
                return Some(Action::DisplaysChanged);
            }
            Event::Wake => {}
            Event::Down(at, _) => {
                self.latch = self.frozen.then(|| self.latch_at(at));
                self.before_drag = Some(self.state());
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
                                None => self.pick_target(self.listed_target_at(at)),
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
                    self.freeform = None;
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
            Event::Key(Key::Unavailable(HINT_FREEFORM)) if self.frozen => self.arm_outline(),
            Event::Key(Key::Unavailable(HINT_POINTER)) if self.frozen => {
                return Some(Action::Pointer);
            }
            // Keys reserved for features this version does not have do nothing in the
            // screenshot overlay (the recording picker reads S, R, P, T, V and H before this point).
            Event::Key(Key::Unavailable(_)) => {}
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
            // "x" only separates the two numbers of a typed size; as the first character it
            // would start a redaction, which this version does not have.
            Event::Key(Key::Size('x')) if self.size.is_empty() => {}
            // A preset's digit may still begin a size: the next digit or "x" decides.
            Event::Key(Key::Size(c))
                if self.size.is_empty() && !self.sizing && self.arm_digit(c) => {}
            Event::Key(Key::Size(c)) if self.size.len() < 24 => {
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

    fn state(&self) -> DragStart {
        DragStart {
            selection: self.selection,
            rounded: self.rounded,
            window: self.window,
            full: self.full,
            repeat: self.repeat.clone(),
            freeform: self.freeform.clone(),
        }
    }

    fn restore(&mut self, before: DragStart) {
        self.selection = before.selection;
        self.rounded = before.rounded;
        self.window = before.window;
        self.full = before.full;
        self.repeat = before.repeat;
        self.freeform = before.freeform;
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
        // A handle stretches a freeform selection and Space moves it. Anything else draws a
        // new rectangle.
        if !self.handle && !mods.space {
            self.freeform = None;
        }
        self.moved = true;
        self.full = false;
        self.snapped = (None, None);
        if !mods.ctrl && !mods.space {
            let snap = |at: Pt| {
                if !self.frozen {
                    Pt::new(
                        snap_edge(at.x, &self.edges.0, 8),
                        snap_edge(at.y, &self.edges.1, 8),
                    )
                } else if let Some(geometry) = &self.geometry {
                    geometry.snap(at, 8, self.controls.as_ref())
                } else {
                    // Without the frozen picture's geometry nothing snaps.
                    at
                }
            };
            let raw = at;
            at = snap(raw);
            // A pointer exactly on an edge is not moved, but a pixel beside it would be.
            let near = snap(Pt::new(raw.x + 1, raw.y + 1));
            let on = |at: i32, raw: i32, near: i32| (at != raw || near == raw).then_some(at);
            self.snapped = (on(at.x, raw.x, near.x), on(at.y, raw.y, near.y));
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

    use std::time::Duration;

    use mdcap_capture::elements::{
        GEOMETRY_BUDGET, Reason,
        test_support::{Feed, busy_scan_slot, index_within, stacking_under, stream, stream_under},
        window_geometry,
    };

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

    /// The frozen overlay's aiming over these windows, painted at tick 1000, with a
    /// hand-fed scan that has finished preparing.
    fn frozen<'a>(windows: &'a [Window], at: Pt) -> (Aim<'a>, Feed) {
        frozen_under(&[], windows, at)
    }

    /// As [`frozen`], with these rectangles recorded in front of every pick as windows
    /// that are no picks themselves.
    fn frozen_under<'a>(covers: &[Rect], windows: &'a [Window], at: Pt) -> (Aim<'a>, Feed) {
        let (scan, feed) = stream_under(covers.to_vec(), windows.to_vec(), vec![DESKTOP]);
        let mut aim = Aim::new(DESKTOP, at, windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(Some(feed.index()));
        aim.scan = Some(scan);
        feed.ready();
        aim.elements_wake();
        paint(&mut aim, 1000);
        (aim, feed)
    }

    /// What the painter does: the outline shows while nothing is selected or dragged.
    fn paint(aim: &mut Aim<'_>, tick: u32) -> Option<Rect> {
        let shown = if aim.selection.rect().is_none() && !aim.dragging() {
            Shown::Outline(aim.outline())
        } else {
            Shown::Hidden
        };
        aim.presented(shown, tick);
        match shown {
            Shown::Outline(Some(target)) => Some(target.rect),
            _ => None,
        }
    }

    fn click(aim: &mut Aim<'_>, at: Pt, tick: u32) -> Option<Action> {
        aim.stamp(Some(tick));
        aim.event(Event::Down(at, MODS));
        paint(aim, tick);
        aim.stamp(Some(tick + 5));
        let action = aim.event(Event::Up(at, MODS));
        paint(aim, tick + 5);
        action
    }

    fn move_to(aim: &mut Aim<'_>, at: Pt, tick: u32) -> Option<Rect> {
        aim.stamp(Some(tick));
        aim.event(Event::Move(at, MODS, false));
        paint(aim, tick)
    }

    fn escape(aim: &mut Aim<'_>, tick: u32) -> Option<Rect> {
        aim.event(Event::Key(Key::Escape));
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
        // It asks for no repaint and the outline stays the window.
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(aim.outline().unwrap().rect, window.rect);
        assert_eq!(paint(&mut aim, 1500), Some(window.rect));
        assert_eq!(click(&mut aim, at, 2000), None);
        assert_eq!(aim.selection.rect(), Some(window.rect));
        assert_eq!(aim.window, Some(window.identity));

        // Only a pointer move reads the new index.
        assert_eq!(escape(&mut aim, 2100), Some(window.rect));
        assert_eq!(
            move_to(&mut aim, Pt::new(at.x + 1, at.y), 2200),
            Some(button)
        );
        // A smaller control arriving while that outline is up does not replace it either.
        let smaller = Rect::new(-1100, -40, 16, 18);
        feed.publish(feed.batch(0, &[smaller]));
        aim.elements_wake();
        assert_eq!(paint(&mut aim, 2300), Some(button));
        // The index no longer offers the outlined rectangle. The click takes the whole
        // window under the press, never the control that arrived unseen.
        assert_eq!(click(&mut aim, at, 2400), None);
        assert_eq!(aim.selection.rect(), Some(window.rect));
        assert_eq!(aim.window, Some(window.identity));

        feed.publish(feed.batch(0, &[button, smaller]));
        aim.elements_wake();
        assert_eq!(escape(&mut aim, 2500), Some(button));
        assert_eq!(click(&mut aim, Pt::new(at.x + 2, at.y), 2600), None);
        assert_eq!(aim.selection.rect(), Some(button));
        assert_eq!(aim.window, None);
        assert_eq!(aim.rounded, None);
        assert_eq!(aim.event(Event::Key(Key::Copy)), Some(Action::Copy));
    }

    #[test]
    fn a_press_made_before_its_outline_could_be_seen_takes_the_whole_window() {
        let left = pick(1, Rect::new(-1200, -70, 300, 200));
        let right = pick(2, Rect::new(-800, -70, 300, 200));
        let windows = [left.clone(), right.clone()];
        let in_left = Pt::new(-1100, 0);
        let on_button = Pt::new(-700, 0);
        let button = Rect::new(-750, -20, 100, 60);
        let other = Rect::new(-750, 60, 100, 40);
        let on_other = Pt::new(-700, 80);
        let (mut aim, feed) = frozen(&windows, in_left);
        feed.publish(feed.batch(1, &[button, other]));
        aim.elements_wake();

        // Presses stamped before the paint of the button's outline, at it, and inside the
        // settling time take the window the press is in, and one after it the button.
        let mut base: u32 = 5000;
        for (early, taken) in [
            (-10, right.rect),
            (0, right.rect),
            (63, right.rect),
            (64, button),
        ] {
            assert_eq!(move_to(&mut aim, in_left, base), Some(left.rect));
            assert_eq!(move_to(&mut aim, on_button, base + 500), Some(button));
            click(&mut aim, on_button, (base as i32 + 500 + early) as u32);
            assert_eq!(aim.selection.rect(), Some(taken), "{early}");
            assert_eq!(aim.window.is_some(), taken == right.rect);
            escape(&mut aim, base + 900);
            base += 2000;
        }

        // Hiding and showing the same outline does not restart the wait: a press and
        // release, then Escape, then a press 20 ms after the outline is back.
        assert_eq!(move_to(&mut aim, in_left, 20_000), Some(left.rect));
        assert_eq!(move_to(&mut aim, on_button, 20_500), Some(button));
        click(&mut aim, on_button, 20_510);
        assert_eq!(aim.selection.rect(), Some(right.rect));
        assert_eq!(escape(&mut aim, 20_560), Some(button));
        click(&mut aim, on_button, 20_580);
        assert_eq!(aim.selection.rect(), Some(button));

        // A different target under the pointer when the outline comes back does restart it.
        aim.stamp(Some(21_000));
        aim.event(Event::Move(on_other, MODS, false));
        assert_eq!(paint(&mut aim, 21_000), None);
        assert_eq!(escape(&mut aim, 22_000), Some(other));
        click(&mut aim, on_other, 22_030);
        assert_eq!(aim.selection.rect(), Some(right.rect));
        assert_eq!(escape(&mut aim, 22_040), Some(other));
        click(&mut aim, on_other, 22_064);
        assert_eq!(aim.selection.rect(), Some(other));

        // With a selection up, a click outside it only clears it.
        click(&mut aim, in_left, 23_000);
        assert_eq!(aim.selection.rect(), None);
        assert_eq!(aim.window, None);

        // A press at a place the shown outline does not cover, after a move that was
        // never painted: the window under the press.
        assert_eq!(move_to(&mut aim, in_left, 24_000), Some(left.rect));
        aim.stamp(Some(25_000));
        aim.event(Event::Move(on_button, MODS, false));
        aim.event(Event::Down(on_button, MODS));
        aim.event(Event::Up(on_button, MODS));
        assert_eq!(aim.selection.rect(), Some(right.rect));
        assert_eq!(aim.window, Some(right.identity));
    }

    #[test]
    fn whole_windows_work_from_the_first_paint_whatever_becomes_of_the_scan() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let windows = [window.clone()];
        let cover = Rect::new(-1150, -20, 120, 80);
        let at = Pt::new(-1000, 100);
        let under_cover = Pt::new(-1100, 0);
        let button = Rect::new(-1020, 80, 60, 40);
        let works = |aim: &mut Aim<'_>| {
            // Outlined at the first paint, clickable, taken by `W`, and with the
            // stacking rule in force: nothing under the window in front that is no pick.
            assert_eq!(paint(aim, 1000), Some(window.rect));
            click(aim, at, 2000);
            assert_eq!(aim.selection.rect(), Some(window.rect));
            assert_eq!(aim.window, Some(window.identity));
            assert_eq!(escape(aim, 2100), Some(window.rect));
            aim.event(Event::Key(Key::Window));
            assert_eq!(aim.selection.rect(), Some(window.rect));
            escape(aim, 2200);
            assert_eq!(move_to(aim, under_cover, 2300), None);
            click(aim, under_cover, 2500);
            assert_eq!(aim.selection.rect(), None);
            assert_eq!(move_to(aim, at, 2600), Some(window.rect));
        };
        let geometry = || stream_under(vec![cover], windows.to_vec(), vec![DESKTOP]);

        // The scan could not start: another one still holds the process's scan slot, and
        // the start is refused as `ElementScan::start` refuses it. There is no scan at all.
        let (_, feed) = geometry();
        let mut aim = Aim::new(DESKTOP, at, &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(Some(feed.index()));
        let busy = busy_scan_slot().expect("no other scan runs in this test");
        aim.set_element_scan(feed.start(ScanLimits::default()));
        assert_eq!(
            aim.take_element_log(),
            ["elements not started: An element scan is still running"]
        );
        assert!(aim.scan_finished());
        works(&mut aim);

        // With the slot free the same start runs a real scan on its own threads. Its
        // reports (prepared, then the window withheld) leave the window picks as they were.
        drop(busy);
        let mut aim = Aim::new(DESKTOP, at, &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(Some(feed.index()));
        aim.set_element_scan(feed.start(ScanLimits::default()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !aim.scan_finished() {
            assert!(std::time::Instant::now() < deadline, "the scan did not end");
            std::thread::sleep(std::time::Duration::from_millis(5));
            aim.elements_wake();
        }
        assert_eq!(
            aim.take_element_log(),
            [
                "elements windows=1 eligible=1",
                "elements window=0 withheld=provider",
                "elements scan ended",
            ]
        );
        works(&mut aim);

        // The scan started and ended without a word: cancelled, out of time, or failed.
        let (scan, feed) = geometry();
        let mut aim = Aim::new(DESKTOP, at, &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(Some(feed.index()));
        aim.scan = Some(scan);
        drop(feed);
        aim.elements_wake();
        assert!(aim.scan_finished());
        works(&mut aim);
        assert_eq!(aim.take_element_log(), ["elements scan ended"]);

        // The scan is still running and has said nothing yet.
        let (scan, feed) = geometry();
        let mut aim = Aim::new(DESKTOP, at, &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(Some(feed.index()));
        aim.scan = Some(scan);
        works(&mut aim);
        // When it does report, the window either gains controls or says why not.
        feed.ready();
        feed.publish(feed.withheld(0, Reason::Budget));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 3000), Some(window.rect));
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 3100), Some(button));
        // A withdrawal takes the controls away and leaves the window.
        feed.publish(feed.withdrawal(0));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 3200), Some(window.rect));
        works(&mut aim);
        assert_eq!(
            aim.take_element_log(),
            [
                "elements windows=1 eligible=1",
                "elements window=0 withheld=budget",
                "elements window=0 offered=1",
                "elements window=0 withheld=moved",
            ]
        );

        // Without any geometry (no metadata could be read) the window list alone decides.
        let mut aim = Aim::new(DESKTOP, at, &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(None);
        assert_eq!(paint(&mut aim, 1000), Some(window.rect));
    }

    #[test]
    fn a_maximised_window_pick_is_cut_to_its_monitor() {
        use mdcap_capture::elements::test_support::stream_maximised;

        let monitor = Rect::new(0, 0, 1000, 900);
        let zoomed = pick(1, Rect::new(-8, -8, 1016, 916));
        let windows = [zoomed.clone()];
        let (_, feed) = stream_maximised(zoomed.clone(), monitor, vec![DESKTOP]);
        let at = Pt::new(500, 400);
        let mut aim = Aim::new(DESKTOP, at, &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(Some(feed.index()));
        assert_eq!(paint(&mut aim, 1000), Some(monitor));
        click(&mut aim, at, 2000);
        assert_eq!(aim.selection.rect(), Some(monitor));
        assert_eq!(aim.window, Some(zoomed.identity));
        // In the overhang nothing of it shows.
        escape(&mut aim, 2100);
        assert_eq!(move_to(&mut aim, Pt::new(-4, 400), 2200), None);
    }

    #[test]
    fn a_window_is_offered_only_where_the_freeze_shows_it() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let behind = pick(2, Rect::new(-1300, -90, 600, 400));
        let windows = [window.clone(), behind.clone()];
        // A click-through overlay, a disabled dialog or another mdcap window: recorded in
        // front, and no pick.
        let cover = Rect::new(-1150, -20, 120, 80);
        let covered = Pt::new(-1100, 0);
        let clear = Pt::new(-1000, 100);
        let (mut aim, _feed) = frozen_under(&[cover], &windows, covered);
        // Neither the window the cover hides there nor the one behind it.
        assert_eq!(aim.outline(), None);
        assert_eq!(click(&mut aim, covered, 2000), None);
        assert_eq!(aim.selection.rect(), None);
        aim.event(Event::Key(Key::Window));
        assert_eq!(aim.selection.rect(), None);

        assert_eq!(move_to(&mut aim, clear, 3000), Some(window.rect));
        // With the window outlined, a press under the cover still takes nothing.
        aim.stamp(Some(4000));
        aim.event(Event::Down(covered, MODS));
        aim.event(Event::Up(covered, MODS));
        assert_eq!(aim.selection.rect(), None);
        click(&mut aim, clear, 5000);
        assert_eq!(aim.selection.rect(), Some(window.rect));
        assert_eq!(aim.window, Some(window.identity));
    }

    #[test]
    fn a_replayed_script_clicks_what_was_painted_without_waiting() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let windows = [window.clone()];
        let at = Pt::new(-1100, 0);
        let button = Rect::new(-1150, -20, 100, 60);
        let (mut aim, feed) = frozen(&windows, Pt::new(0, 500));
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        aim.stamp(None);
        aim.event(Event::Move(at, MODS, false));
        assert_eq!(paint(&mut aim, 1000), Some(button));
        aim.event(Event::Down(at, MODS));
        aim.event(Event::Up(at, MODS));
        assert_eq!(aim.selection.rect(), Some(button));
    }

    #[test]
    fn a_moved_window_stays_pickable_from_the_freeze_and_loses_its_controls() {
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
        // is, and a click on it falls back to the frozen front window.
        feed.publish(feed.withdrawal(0));
        aim.elements_wake();
        assert_eq!(paint(&mut aim, 1200), Some(button));
        assert_eq!(click(&mut aim, at, 2000), None);
        assert_eq!(aim.selection.rect(), Some(front.rect));
        assert_eq!(aim.window, Some(front.identity));
        escape(&mut aim, 2050);
        assert_eq!(
            move_to(&mut aim, Pt::new(at.x + 1, at.y), 2100),
            Some(front.rect)
        );
        aim.event(Event::Key(Key::Window));
        assert_eq!(aim.selection.rect(), Some(front.rect));
        escape(&mut aim, 2300);
        // Its controls cannot come back.
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 2400), Some(front.rect));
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
        // window stays, and the next paint outlines the window. A click takes the window.
        aim.picture_replaced(DESKTOP);
        assert_eq!(aim.outline().unwrap().rect, window.rect);
        assert_eq!(click(&mut aim, at, 2000), None);
        assert_eq!(aim.selection.rect(), Some(window.rect));
        assert_eq!(aim.window, Some(window.identity));
        escape(&mut aim, 2050);
        assert_eq!(move_to(&mut aim, at, 2100), Some(window.rect));
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 2200), Some(window.rect));

        // Entering live mode cancels the scan. On the live desktop a click takes the
        // window under it from the list, as before.
        let (mut aim, feed) = frozen(&windows, at);
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, at, 1100), Some(button));
        aim.picture_live();
        assert!(feed.canceled());
        assert!(aim.scan_finished());
        assert_eq!(aim.outline().unwrap().rect, window.rect);
        aim.presented(Shown::Live, 1200);
        aim.stamp(Some(1210));
        aim.event(Event::Down(at, MODS));
        aim.event(Event::Up(at, MODS));
        assert_eq!(aim.selection.rect(), Some(window.rect));
        assert_eq!(aim.window, Some(window.identity));

        // Closing the overlay cancels it too.
        let (mut aim, feed) = frozen(&windows, at);
        assert_eq!(aim.event(Event::Close), Some(Action::DisplaysChanged));
        assert!(feed.canceled());
    }

    /// What the overlay does when `Tab` freezes the live desktop again: the window list
    /// read with the new picture, these covers in front of every window, and the geometry
    /// worked out within `budget`.
    fn refreeze(aim: &mut Aim<'_>, covers: &[Rect], windows: &[Window], budget: Duration) {
        let stacking = stacking_under(covers, windows, &[DESKTOP]);
        let geometry = window_geometry(windows, &stacking, &[DESKTOP], budget);
        aim.refrozen(windows.to_vec(), geometry);
    }

    #[test]
    fn an_outline_shown_again_after_live_mode_has_to_settle_again() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let windows = [window.clone()];
        let at = Pt::new(-1100, 0);
        let (mut aim, _feed) = frozen(&windows, at);
        assert_eq!(move_to(&mut aim, at, 1100), Some(window.rect));
        aim.stamp(Some(2000));
        assert_eq!(aim.certain_outline(at).map(|t| t.rect), Some(window.rect));

        // Live mode, then a refreeze that shows the same window in the same place, with
        // the pointer where it was. The outline is the same one, over a new picture.
        aim.picture_live();
        aim.presented(Shown::Live, 3000);
        refreeze(&mut aim, &[], &windows, Duration::from_secs(1));
        assert_eq!(paint(&mut aim, 4000), Some(window.rect));
        // A press inside the settling time is not certainly aimed at it, and takes what
        // any unsettled outline's press takes: the whole window the picture shows there.
        aim.stamp(Some(4010));
        assert_eq!(aim.certain_outline(at), None);
        click(&mut aim, at, 4010);
        assert_eq!(aim.selection.rect(), Some(window.rect));
        assert_eq!(aim.window, Some(window.identity));
        // Hiding and showing it again does not restart the time from the refreeze's paint.
        assert_eq!(escape(&mut aim, 4030), Some(window.rect));
        aim.stamp(Some(4064));
        assert_eq!(aim.certain_outline(at).map(|t| t.rect), Some(window.rect));

        // The live desktop alone, without a paint in between, also clears it.
        aim.presented(Shown::Live, 5000);
        assert_eq!(paint(&mut aim, 5100), Some(window.rect));
        aim.stamp(Some(5110));
        assert_eq!(aim.certain_outline(at), None);
    }

    #[test]
    fn an_outline_left_and_found_again_while_hidden_has_to_settle_again() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let other = pick(2, Rect::new(-500, 300, 400, 300));
        let windows = [window.clone(), other.clone()];
        let at = Pt::new(-1100, 0);
        let away = Pt::new(-300, 400);
        let (mut aim, _feed) = frozen(&windows, at);
        assert_eq!(move_to(&mut aim, at, 1100), Some(window.rect));
        click(&mut aim, at, 2000);
        assert_eq!(aim.selection.rect(), Some(window.rect));
        // With the selection up nothing is outlined. The pointer goes away and comes back.
        assert_eq!(move_to(&mut aim, away, 2010), None);
        assert_eq!(move_to(&mut aim, at, 2020), None);
        assert_eq!(escape(&mut aim, 2030), Some(window.rect));
        aim.stamp(Some(2040));
        assert_eq!(aim.certain_outline(at), None);
        aim.stamp(Some(2094));
        assert_eq!(aim.certain_outline(at).map(|t| t.rect), Some(window.rect));
    }

    #[test]
    fn falling_back_from_live_mode_to_the_first_freeze_aims_with_its_geometry_again() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let windows = [window.clone()];
        let cover = Rect::new(-1150, -50, 100, 60);
        let under = Pt::new(-1100, 0);
        let (mut aim, _feed) = frozen_under(&[cover], &windows, under);
        assert_eq!(aim.outline(), None);
        aim.picture_live();
        assert!(aim.showing_live());
        assert_eq!(aim.outline().unwrap().rect, window.rect);
        // A refreeze in between, then the key picture again: its list and covers decide.
        let moved = pick(1, Rect::new(-900, 100, 300, 200));
        refreeze(
            &mut aim,
            &[],
            std::slice::from_ref(&moved),
            Duration::from_secs(1),
        );
        aim.picture_live();
        aim.back_to_key();
        assert!(!aim.showing_live());
        assert_eq!(aim.windows[0].rect, window.rect);
        assert_eq!(aim.outline(), None);
        assert_eq!(
            move_to(&mut aim, Pt::new(-1190, 100), 3000),
            Some(window.rect)
        );
        assert!(aim.scan_finished());
    }

    #[test]
    fn a_press_held_across_live_mode_takes_nothing_from_the_old_picture() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let windows = [window.clone()];
        let at = Pt::new(-1100, 0);
        let (mut aim, _feed) = frozen(&windows, at);
        aim.stamp(Some(1100));
        aim.event(Event::Down(at, MODS));
        aim.picture_live();
        aim.event(Event::Up(at, MODS));
        assert_eq!(aim.selection.rect(), None);
        aim.event(Event::Down(at, MODS));
        refreeze(&mut aim, &[], &windows, Duration::from_secs(1));
        aim.event(Event::Up(at, MODS));
        assert_eq!(aim.selection.rect(), None);
        aim.event(Event::Down(at, MODS));
        aim.picture_live();
        aim.back_to_key();
        aim.event(Event::Up(at, MODS));
        assert_eq!(aim.selection.rect(), None);
    }

    #[test]
    fn on_the_live_desktop_a_click_outside_the_selection_only_clears_it() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let other = pick(2, Rect::new(-500, 300, 400, 300));
        let windows = [window.clone(), other.clone()];
        let at = Pt::new(-1100, 0);
        let outside = Pt::new(-300, 400);
        let (mut aim, _feed) = frozen(&windows, at);
        click(&mut aim, at, 2000);
        assert_eq!(aim.selection.rect(), Some(window.rect));

        aim.picture_live();
        aim.presented(Shown::Live, 2100);
        let press = |aim: &mut Aim<'_>, tick| {
            aim.stamp(Some(tick));
            aim.event(Event::Down(outside, MODS));
            aim.stamp(Some(tick + 5));
            aim.event(Event::Up(outside, MODS));
        };
        press(&mut aim, 2200);
        assert_eq!(aim.selection.rect(), None);
        assert_eq!(aim.window, None);
        // With nothing selected, a click there takes the listed window under it.
        press(&mut aim, 2300);
        assert_eq!(aim.selection.rect(), Some(other.rect));
        assert_eq!(aim.window, Some(other.identity));
    }

    #[test]
    fn a_freeze_out_of_time_picks_from_the_window_list_and_offers_no_controls() {
        let window = pick(1, Rect::new(-1200, -70, 300, 200));
        let windows = [window.clone()];
        let cover = Rect::new(-1150, -20, 120, 80);
        let under_cover = Pt::new(-1100, 0);
        let button = Rect::new(-1140, -10, 30, 20);
        // Given the time, the geometry hides the window under the cover.
        let index = index_within(&[cover], &windows, &[DESKTOP], Duration::from_secs(1));
        let mut aim = Aim::new(DESKTOP, under_cover, &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(index);
        assert_eq!(paint(&mut aim, 1000), None);

        // Out of time there is none, and no scan starts: the window list decides, as it
        // does without any geometry, and a batch has nowhere to go.
        let index = index_within(&[cover], &windows, &[DESKTOP], Duration::ZERO);
        assert!(index.is_none());
        let mut aim = Aim::new(DESKTOP, under_cover, &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(index);
        let (scan, feed) = stream(windows.to_vec(), vec![DESKTOP]);
        aim.scan = Some(scan);
        feed.ready();
        feed.publish(feed.batch(0, &[button]));
        aim.elements_wake();
        assert_eq!(aim.take_element_log(), ["elements windows=1 eligible=1"]);
        assert_eq!(move_to(&mut aim, under_cover, 1100), Some(window.rect));
        click(&mut aim, under_cover, 2000);
        assert_eq!(aim.selection.rect(), Some(window.rect));
        assert_eq!(aim.window, Some(window.identity));
        escape(&mut aim, 2100);
        aim.event(Event::Key(Key::Window));
        assert_eq!(aim.selection.rect(), Some(window.rect));

        // A refreeze out of time is the same.
        escape(&mut aim, 2200);
        refreeze(&mut aim, &[cover], &windows, Duration::ZERO);
        assert_eq!(paint(&mut aim, 3000), Some(window.rect));
    }

    #[test]
    fn a_refrozen_picture_has_its_own_window_geometry_and_no_controls() {
        let rear = pick(1, Rect::new(-1300, -90, 600, 400));
        let mover = pick(2, Rect::new(200, 200, 300, 200));
        let windows = [mover.clone(), rear.clone()];
        let in_rear = Pt::new(-1000, 0);
        let button = Rect::new(-1050, -50, 100, 100);
        let (mut aim, feed) = frozen(&windows, in_rear);
        feed.publish(feed.batch(1, &[button]));
        aim.elements_wake();
        assert_eq!(move_to(&mut aim, in_rear, 1100), Some(button));

        // In live mode the mover moves in front of the rear window, and a window that is
        // no pick (a disabled dialog, another mdcap window) opens over another part of it.
        aim.picture_live();
        aim.presented(Shown::Live, 1200);
        let moved = pick(2, Rect::new(-1100, -50, 200, 150));
        let cover = Rect::new(-900, 150, 150, 100);
        let under_cover = Pt::new(-850, 200);
        let refrozen = [moved.clone(), rear.clone()];
        refreeze(&mut aim, &[cover], &refrozen, GEOMETRY_BUDGET);

        // Where the mover now is, it covers the rear window: no control, and the mover.
        assert_eq!(paint(&mut aim, 2000), Some(moved.rect));
        click(&mut aim, in_rear, 3000);
        assert_eq!(aim.selection.rect(), Some(moved.rect));
        assert_eq!(aim.window, Some(moved.identity));
        escape(&mut aim, 3100);
        // Under the cover nothing is offered, not the rear window behind it.
        assert_eq!(move_to(&mut aim, under_cover, 3200), None);
        click(&mut aim, under_cover, 3300);
        assert_eq!(aim.selection.rect(), None);
        aim.event(Event::Key(Key::Window));
        assert_eq!(aim.selection.rect(), None);
        // Where the rear window shows, it is offered whole. The first freeze's scan and
        // controls ended with live mode and do not come back.
        let in_view = Pt::new(-1200, 300);
        assert_eq!(move_to(&mut aim, in_view, 3400), Some(rear.rect));
        assert!(feed.canceled());
        assert!(aim.scan_finished());
        assert!(aim.controls.is_none());
        // Edges snap to what the refrozen picture shows: the mover's left edge.
        aim.stamp(None);
        aim.event(Event::Down(Pt::new(-300, 500), MODS));
        aim.event(Event::Move(Pt::new(-1103, 0), MODS, true));
        aim.event(Event::Up(Pt::new(-1103, 0), MODS));
        assert_eq!(aim.selection.rect().unwrap().x, -1100);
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

        // Without the freeze's geometry nothing snaps, not even to a plain window
        // rectangle. With it, edges snap from the start, before any scan report.
        let mut aim = Aim::new(DESKTOP, Pt::new(0, 0), &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(None);
        assert_eq!(drag(&mut aim, Pt::new(-597, 104)), Pt::new(-597, 104));
        let (scan, feed) = stream(windows.to_vec(), vec![DESKTOP]);
        let mut aim = Aim::new(DESKTOP, Pt::new(0, 0), &windows, &[], &Mode::Select);
        aim.aim_at_frozen_picture(Some(feed.index()));
        aim.scan = Some(scan);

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
    fn keys_of_features_this_version_lacks_do_nothing_in_the_screenshot_overlay() {
        let bounds = Rect::new(0, 0, 400, 300);
        let mut aim = Aim::new(bounds, Pt::new(40, 40), &[], &[], &Mode::Select);
        for label in [
            "Freeform",
            "Ellipse",
            "Pen",
            "Highlighter",
            "Step marker",
            "Callout",
            "Spotlight",
            "Magnifier",
            "Measure",
            "Colour picker",
            "Crop tool",
            "Delete annotation",
            "Save as",
            "Pin",
            "Recognise text",
            "Select text",
            "Undo",
            "Redo",
            "Line",
            "Redact",
            "Window alone and arrow",
            "Full screen shortcut",
            "Set drawing colour",
            mdcap_capture::HINT_SOUND,
            mdcap_capture::HINT_RATE,
            mdcap_capture::HINT_POINTER,
            mdcap_capture::HINT_COUNTDOWN,
        ] {
            assert_eq!(
                aim.event(Event::Key(Key::Unavailable(label))),
                None,
                "{label}"
            );
            assert_eq!(aim.hint, None, "{label}");
        }
        // "x" cannot start a size; a digit starts one without any flash; "x" then separates.
        aim.event(Event::Key(Key::Size('x')));
        assert!(aim.size.is_empty());
        assert_eq!(aim.hint, None);
        for c in ['6', '4', '0', 'x', '4', '8', '0'] {
            aim.event(Event::Key(Key::Size(c)));
        }
        assert_eq!(aim.size, "640x480");
        assert_eq!(aim.hint, None);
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
        aim.event(Event::Key(Key::Swallow));
        aim.event(Event::Key(Key::Size('5')));
        assert_eq!(aim.size, "5");
        assert_eq!(aim.hint, None);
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
