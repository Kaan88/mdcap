//! The open screenshot: its picture and annotations, where it lies on the stage, and what stands
//! over it: the command bar, the dock and the zoom control.
//!
//! [`layout`] says where the stage is and which part of it the picture is fitted in; [`Laid`] is
//! that with the bar and the dock laid out for what they hold now. The window keeps one [`Laid`]
//! and draws, hit-tests and names things from it, so a press and the picture cannot disagree.

use super::{
    bar::{self, Bar},
    captures,
    commands::Command,
    library::paint_image,
    look::*,
    parts,
    shell::{self, ShellRects, TALL},
};
use crate::annotation::DockKey;
use mdcap_draw::{
    dock::{self, Dock, Place, Spec},
    marks,
};
use mdcap_library::Output;
use mdshared_text::image::Image;
use mdshared_ui::{
    gfx::{Face, Painter, Rect},
    tooltip::Over,
};
use std::io;

/// Where the stage is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct EditorRects {
    /// Everything under the command bar: the stage. The info bars, the dock and the zoom
    /// control float on it, and a picture zoomed in fills it.
    pub stage: Rect,
    /// The part a fitted picture lies in: clear of the stage's edges, the info bars and the
    /// dock with its options, whether or not there are options now, so that choosing a tool
    /// never moves the picture.
    pub room: Rect,
}

/// How much of the stage's bottom is kept free of a fitted picture: for the dock and its
/// options, for the dock alone in a low window, or for the zoom control alone.
fn foot(tall: bool, docked: bool) -> f32 {
    match (docked, tall) {
        (false, _) => 56.,
        (true, true) => 116.,
        (true, false) => 72.,
    }
}

/// Lays the stage out on the card, with `notices` of its top taken by info bars. `docked` says
/// whether the dock is there.
pub(super) fn layout(s: &ShellRects, notices: f32, docked: bool) -> EditorRects {
    let stage = shell::under(s.card, shell::bar(s.card));
    // An info bar has its own air above it, so the picture comes a little closer to it.
    let top = if notices > 0. { notices + S4 } else { S6 };
    let y = stage.y + top.min(stage.h);
    let bottom = stage.bottom() - foot(s.card.bottom() >= TALL, docked);
    EditorRects {
        stage,
        room: Rect::new(
            stage.x + S6,
            y,
            (stage.w - 2. * S6).max(0.),
            (bottom - y).max(0.),
        ),
    }
}

/// A picture of `size` fitted in `room` and centred there, never over 100 %. `px` is the size of
/// a device pixel: at 100 % a pixel of the picture is one of the screen's.
pub(super) fn fit(room: Rect, size: (u32, u32), px: f32) -> Rect {
    let (w, h) = (size.0.max(1) as f32, size.1.max(1) as f32);
    placed(room, size, fit_scale(room, w, h, px), (0., 0.), px)
}

fn fit_scale(room: Rect, w: f32, h: f32, px: f32) -> f32 {
    (room.w.max(1.) / w).min(room.h.max(1.) / h).min(px)
}

/// The picture at `scale` logical px a pixel, moved by `pan` from the room's middle. It starts
/// on a whole device pixel, so that it is sharp at 100 %.
fn placed(room: Rect, size: (u32, u32), scale: f32, pan: (f32, f32), px: f32) -> Rect {
    let whole = |v: f32| (v / px).round() * px;
    let (w, h) = (
        whole(size.0 as f32 * scale).max(px),
        whole(size.1 as f32 * scale).max(px),
    );
    Rect::new(
        whole(room.cx() + pan.0 - w / 2.),
        whole(room.cy() + pan.1 - h / 2.),
        w,
        h,
    )
}

/// The zoom control at the stage's bottom right, on the dock's line: zoom out, the percentage,
/// zoom in. It is left out where it would come near the dock; the keys and More still zoom.
pub(super) fn zoom_rects(stage: Rect, dock: Option<Rect>) -> Option<[(Command, Rect); 3]> {
    const W: f32 = 100.;
    let near = dock.is_some_and(|dock| stage.w < dock.w + 2. * (W + S4 + S2));
    if near || stage.h < S4 + dock::TOOLS_H {
        return None;
    }
    let cy = stage.bottom() - dock::MARGIN - dock::TOOLS_H / 2.;
    let right = stage.right() - S4;
    let cell = |x: f32, w: f32| Rect::new(x, cy - 14., w, 28.);
    Some([
        (Command::ZoomOut, cell(right - W, 28.)),
        (Command::Fit, cell(right - 72., 44.)),
        (Command::ZoomIn, cell(right - 28., 28.)),
    ])
}

/// Something in a view of one capture that the pointer or the keyboard can be on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    /// A button of the command bar or of the zoom control.
    Do(Command),
    /// An item of the dock.
    Dock(DockKey),
    /// The strip at the left.
    Strip(captures::Hit),
    /// Something of a recording's timeline.
    Time(super::recording::Spot),
}

/// The editor laid out for what it shows now.
#[derive(Clone, Debug)]
pub(super) struct Laid {
    pub at: EditorRects,
    pub bar: Bar<Command>,
    /// None while there is nothing to draw on.
    pub dock: Option<Dock<DockKey>>,
    pub zoom: Option<[(Command, Rect); 3]>,
}

impl Laid {
    pub fn new(
        s: &ShellRects,
        notices: f32,
        content: bar::Content<Command>,
        dock: Option<Spec<DockKey>>,
        zooms: bool,
        measure: &mut dyn FnMut(Face, f32, &str) -> f32,
    ) -> Self {
        let at = layout(s, notices, dock.is_some());
        let bar = Bar::layout(s.card, s.bar_x(), content, &mut *measure);
        let dock = dock.map(|spec| Dock::layout(spec, Place::Stage(at.stage), &mut *measure));
        let zoom = zooms
            .then(|| zoom_rects(at.stage, dock.as_ref().map(Dock::rect)))
            .flatten();
        Self {
            at,
            bar,
            dock,
            zoom,
        }
    }

    /// The usable thing at a point.
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        if let Some(dock) = self.dock.as_ref().filter(|dock| dock.contains(x, y)) {
            return dock.hit(x, y).map(Hit::Dock);
        }
        let zoom = self.zoom.iter().flatten();
        zoom.copied()
            .find(|(_, r)| r.contains(x, y))
            .map(|(command, _)| command)
            .or_else(|| self.bar.hit(x, y))
            .map(Hit::Do)
    }

    /// Whether a press at a point is the picture's: on the stage and on nothing that floats.
    pub fn on_stage(&self, x: f32, y: f32) -> bool {
        self.at.stage.contains(x, y)
            && !self.dock.as_ref().is_some_and(|dock| dock.contains(x, y))
            && self.hit(x, y).is_none()
    }

    /// The thing at a point that has a tooltip.
    pub fn over(&self, x: f32, y: f32) -> Option<Over<Hit>> {
        if let Some(Hit::Dock(key)) = self.hit(x, y) {
            let tip = self.dock.as_ref()?.tip(key)?;
            return Some(Over {
                key: Hit::Dock(key),
                text: tip.text.into(),
                anchor: tip.anchor,
            });
        }
        let zoom = self.zoom.iter().flatten();
        if let Some((command, r)) = zoom.copied().find(|(_, r)| r.contains(x, y)) {
            return Some(Over {
                key: Hit::Do(command),
                text: command.tip(),
                anchor: r,
            });
        }
        let over = self.bar.over(x, y)?;
        Some(Over {
            key: Hit::Do(over.key),
            text: over.text,
            anchor: over.anchor,
        })
    }

    /// Everything that can be used, in tab order, with its name and its place.
    pub fn items(&self) -> Vec<(Hit, String, Rect)> {
        let bar = self.bar.parts().iter();
        let mut all: Vec<_> = bar
            .filter(|(part, _)| part.enabled)
            .map(|(part, r)| (Hit::Do(part.key), part.name.clone(), *r))
            .collect();
        for placed in self.dock.iter().flat_map(Dock::items) {
            if let Some(key) = placed.item.key.filter(|_| placed.item.enabled) {
                let name = placed.item.tip.split(bar::DOT).next().unwrap_or_default();
                all.push((Hit::Dock(key), name.into(), placed.rect));
            }
        }
        for (command, r) in self.zoom.iter().flatten() {
            let name = command.face().label;
            all.push((Hit::Do(*command), name.into(), *r));
        }
        all
    }
}

struct Viewport {
    zoom: Option<f32>,
    pan: (f32, f32),
    drag: Option<(f32, f32)>,
    /// A device pixel in logical px.
    px: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            zoom: None,
            pan: (0., 0.),
            drag: None,
            px: 1.,
        }
    }
}

impl Viewport {
    /// Logical px a pixel of the picture.
    fn scale(&self, at: &EditorRects, image: &Image) -> f32 {
        let (w, h) = (image.width as f32, image.height as f32);
        self.zoom
            .unwrap_or_else(|| fit_scale(at.room, w.max(1.), h.max(1.), self.px))
    }

    // The capture and its objects share this image-space to stage transform.
    fn image_rect(&self, at: &EditorRects, image: &Image) -> Rect {
        let size = (image.width, image.height);
        placed(at.room, size, self.scale(at, image), self.pan, self.px)
    }
}

/// Why the visible edits are not saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveFailure {
    /// Another window saved a different revision first. Saving again cannot succeed, so it
    /// is not tried again; the edits stay on screen until the user decides.
    Conflict,
    /// Anything else. The next edit and the next close try again.
    Other,
}

pub(super) struct Viewer {
    pub source: mdcap_library::ScreenshotSource,
    pub image: std::sync::Arc<Image>,
    viewport: Viewport,
    /// An edit that was refused, in words.
    pub note: String,
    pub edit: crate::annotation::Session,
    pub saved: mdcap_library::annotations::Document,
    pub saving: bool,
    /// The last save failed and the edits on screen are still the user's own.
    pub save_failure: Option<SaveFailure>,
    /// Why it failed.
    save_error: String,
    /// What was asked for and cannot be done before the user decides about those edits.
    pub held_up: Option<&'static str>,
    /// The user was told that closing now discards those edits; the next close does.
    pub discard_on_close: bool,
    annotation_error: Option<String>,
    /// The capture's copy in the user's own folder, while it is there.
    pub copy: Option<std::path::PathBuf>,
    /// An HDR original is kept beside the picture.
    pub hdr: bool,
    preview: mdcap_library::annotations::PreviewCache,
}

impl Viewer {
    pub fn new(image: Image, source: mdcap_library::ScreenshotSource) -> Self {
        let (saved, annotation_error) = match mdcap_library::annotations::load(source.entry()) {
            Ok(document) => (document, None),
            Err(error) => (Default::default(), Some(error.to_string())),
        };
        let entry = source.entry();
        let copy = entry
            .capture
            .copied_to
            .as_ref()
            .map(std::path::PathBuf::from);
        let copy = copy.filter(|path| path.is_absolute() && path.is_file());
        let hdr = entry
            .directory
            .as_ref()
            .is_some_and(|directory| directory.join(mdcap_library::owned::ORIGINAL_HDR).is_file());
        let mut viewer = Self {
            copy,
            hdr,
            image: std::sync::Arc::new(image),
            source,
            viewport: Viewport::default(),
            note: String::new(),
            edit: crate::annotation::Session::new(saved.clone()),
            saved,
            saving: false,
            save_failure: None,
            save_error: String::new(),
            held_up: None,
            discard_on_close: false,
            annotation_error,
            preview: Default::default(),
        };
        if let Err(error) = viewer.render() {
            viewer.annotation_error = Some(error.to_string());
        }
        viewer
    }

    pub fn can_edit(&self) -> bool {
        self.output() == Output::Allowed && self.annotation_error.is_none()
    }

    pub fn render(&mut self) -> io::Result<()> {
        if !self.edit.document.is_empty() || self.preview.image().is_some() {
            self.preview.update(&self.image, &self.edit.document)?;
        }
        Ok(())
    }

    pub fn dirty(&self) -> bool {
        self.saving || self.saved != self.edit.document
    }

    /// Whether the edits on screen can no longer be saved and wait for the user's decision.
    pub fn conflicted(&self) -> bool {
        self.save_failure == Some(SaveFailure::Conflict)
    }

    /// Whether a save of the visible edits may be started now. A conflicting save is never
    /// repeated: it cannot succeed, and repeating it is what kept the window from closing.
    pub fn may_save(&self) -> bool {
        !self.saving
            && !self.conflicted()
            && self.saved != self.edit.document
            && !self.edit.active()
    }

    /// Records a failed save. The edits stay on screen. `closing` says the window was
    /// waiting for this save in order to close; that close is not repeated, and the info bar
    /// says what the next one will do.
    pub fn save_failed(&mut self, conflict: bool, error: &str, closing: bool) {
        self.save_failure = Some(if conflict {
            SaveFailure::Conflict
        } else {
            SaveFailure::Other
        });
        self.save_error = error.into();
        self.discard_on_close = closing;
        self.held_up = None;
    }

    /// What the info bar says of the failed save: why, that nothing is lost, and what pressing
    /// on would do. `None` while there is none.
    pub fn save_words(&self) -> Option<String> {
        let mut words = match self.save_failure? {
            SaveFailure::Conflict => String::from(
                "Another window changed these annotations. Yours are still here, but they \
                 can\u{2019}t be saved over the other ones.",
            ),
            SaveFailure::Other => format!(
                "{}. Your annotations are still here; nothing was lost.",
                self.save_error.trim_end_matches('.')
            ),
        };
        if self.discard_on_close {
            words.push_str(" Close again to discard them.");
        } else if let Some(held_up) = self.held_up {
            words.push(' ');
            words.push_str(held_up);
        }
        Some(words)
    }

    /// Answers a request to close the window: whether closing may go on. Edits that could
    /// not be saved never keep the window open for good and are never dropped unannounced:
    /// the first close says what closing will do, the second one does it.
    pub fn close_requested(&mut self) -> bool {
        if self.save_failure.is_none() {
            return true;
        }
        if self.discard_on_close {
            self.abandon_edits();
            return true;
        }
        if self.conflicted() {
            self.discard_on_close = true;
            return false;
        }
        // Any other failure is tried once more by the close itself.
        true
    }

    /// Gives up the unsaved edits: the viewer shows the last revision it saved or loaded.
    pub fn abandon_edits(&mut self) {
        self.edit = crate::annotation::Session::new(self.saved.clone());
        self.saved_well();
        let _ = self.render();
    }

    /// No save is outstanding any more, by success or because its edits were given up.
    pub fn saved_well(&mut self) {
        self.save_failure = None;
        self.save_error.clear();
        self.discard_on_close = false;
        self.held_up = None;
    }

    pub fn rendered(&self) -> &Image {
        self.preview.image().unwrap_or(&self.image)
    }

    /// A device pixel in logical px, from the display's scale.
    pub fn set_px(&mut self, px: f32) {
        self.viewport.px = px;
    }

    /// The zoom in per cent: 100 is a pixel of the picture on a pixel of the screen.
    pub fn percent(&self, at: &EditorRects) -> f32 {
        self.viewport.scale(at, self.rendered()) / self.viewport.px * 100.
    }

    /// Where the picture lies.
    pub fn picture(&self, at: &EditorRects) -> Rect {
        self.viewport.image_rect(at, self.rendered())
    }

    pub fn point(&self, at: &EditorRects, (x, y): (f32, f32), clamp: bool) -> Option<[f32; 2]> {
        let image = self.rendered();
        let r = self.picture(at);
        if !clamp && !r.contains(x, y) {
            return None;
        }
        let crop = self.edit.document.crop;
        Some([
            ((x - r.x) * image.width as f32 / r.w).clamp(0., image.width as f32)
                + crop.map_or(0., |c| c.x as f32),
            ((y - r.y) * image.height as f32 / r.h).clamp(0., image.height as f32)
                + crop.map_or(0., |c| c.y as f32),
        ])
    }

    /// Where a point of the document is on the stage.
    fn on_stage(&self, at: &EditorRects, [x, y]: [f32; 2]) -> (f32, f32) {
        let (r, image) = (self.picture(at), self.rendered());
        let crop = self.edit.document.crop;
        (
            r.x + (x - crop.map_or(0., |c| c.x as f32)) * r.w / image.width as f32,
            r.y + (y - crop.map_or(0., |c| c.y as f32)) * r.h / image.height as f32,
        )
    }

    /// The selected object's frame on the stage.
    pub fn selection(&self, at: &EditorRects) -> Option<Rect> {
        let (low, high) = self.edit.handle()?;
        let (x, y) = self.on_stage(at, low);
        let (right, bottom) = self.on_stage(at, high);
        Some(Rect::new(x, y, right - x, bottom - y))
    }

    /// How far beside an object a press still takes it, in the picture's pixels.
    pub fn tolerance(&self, at: &EditorRects) -> f32 {
        7. / self.viewport.scale(at, self.rendered())
    }

    pub fn pixel(&self, point: [f32; 2]) -> Option<[u8; 3]> {
        let crop = self.edit.document.crop;
        let x = (point[0] as u32).saturating_sub(crop.map_or(0, |c| c.x));
        let y = (point[1] as u32).saturating_sub(crop.map_or(0, |c| c.y));
        let image = self.rendered();
        if x >= image.width || y >= image.height {
            return None;
        }
        let at = ((y * image.width + x) * 4) as usize;
        let [r, g, b, a] = image.rgba[at..][..4].try_into().ok()?;
        (a != 0).then_some([r, g, b])
    }

    /// Whether Copy and Save As are offered, and if not, why.
    pub fn output(&self) -> Output {
        self.source.output()
    }

    /// Whether the annotation file itself could not be verified.
    pub fn annotations_unreadable(&self) -> bool {
        self.annotation_error.is_some()
    }

    pub fn fit(&mut self) {
        self.viewport = Viewport {
            px: self.viewport.px,
            ..Viewport::default()
        };
    }

    /// A pixel of the picture on a pixel of the screen, about the stage's middle.
    pub fn actual_size(&mut self, at: &EditorRects) {
        let factor = 100. / self.percent(at);
        self.zoom(at, (at.room.cx(), at.room.cy()), factor);
        self.viewport.zoom = Some(self.viewport.px);
    }

    pub fn zoom(&mut self, at: &EditorRects, about: (f32, f32), factor: f32) {
        let scale = self.viewport.scale(at, self.rendered());
        let zoom = (scale * factor).clamp(scale.min(0.02), 8.);
        let ratio = zoom / scale;
        let (dx, dy) = (about.0 - at.room.cx(), about.1 - at.room.cy());
        self.viewport.pan = (
            dx + (self.viewport.pan.0 - dx) * ratio,
            dy + (self.viewport.pan.1 - dy) * ratio,
        );
        self.viewport.zoom = Some(zoom);
        self.clamp_pan(at);
    }

    pub fn drag(&mut self, at: Option<(f32, f32)>) {
        self.viewport.drag = at;
    }

    /// Whether the picture is being dragged.
    pub fn panning(&self) -> bool {
        self.viewport.drag.is_some()
    }

    /// Whether the picture is being dragged, or an annotation on it.
    pub fn held(&self) -> bool {
        self.panning() || self.edit.active()
    }

    pub fn pan(&mut self, at: &EditorRects, to: (f32, f32)) -> bool {
        let Some(last) = self.viewport.drag else {
            return false;
        };
        self.viewport.drag = Some(to);
        self.pan_by(at, (to.0 - last.0, to.1 - last.1))
    }

    /// Moves the picture. A fitted one stays where it is. Whether it moved.
    pub fn pan_by(&mut self, at: &EditorRects, (dx, dy): (f32, f32)) -> bool {
        if self.viewport.zoom.is_none() {
            return false;
        }
        let from = self.viewport.pan;
        self.viewport.pan = (from.0 + dx, from.1 + dy);
        self.clamp_pan(at);
        self.viewport.pan != from
    }

    /// Keeps a part of the picture on the stage.
    fn clamp_pan(&mut self, at: &EditorRects) {
        let image = self.rendered();
        let scale = self.viewport.scale(at, image);
        let (w, h) = (image.width as f32 * scale, image.height as f32 * scale);
        let keep = |pan: f32, middle: f32, half: f32, from: f32, to: f32| {
            let (low, high) = (from + 32. - half - middle, to - 32. + half - middle);
            pan.clamp(low.min(high), high.max(low))
        };
        let (room, stage) = (at.room, at.stage);
        let (x, y) = self.viewport.pan;
        self.viewport.pan = (
            keep(x, room.cx(), w / 2., stage.x, stage.right()),
            keep(y, room.cy(), h / 2., stage.y, stage.bottom()),
        );
    }

    /// Draws the picture on the stage with the selected object's handles.
    fn draw(&self, p: &mut Painter, look: &Look, at: &EditorRects) {
        let placed = self.picture(at);
        parts::lift(p, look, placed);
        paint_image(p, at.stage, placed, self.rendered(), look.stage());
        if let Some((low, high)) = self.edit.outline() {
            let (x, y) = self.on_stage(at, low);
            let (right, bottom) = self.on_stage(at, high);
            let r = Rect::new(x, y, (right - x).max(1.), (bottom - y).max(1.));
            marks::frame_dashed(p, r, 1.5, look.pal.accent);
        }
        for point in self.edit.handles() {
            let (x, y) = self.on_stage(at, point);
            marks::object_handle(p, x, y, ACCENT_LIGHT);
        }
    }
}

/// What lies on the stage.
pub(super) enum Shown<'a> {
    Capture(&'a Viewer),
    /// The capture is still opening: its thumbnail, when there is one, at the place and size
    /// the picture will have.
    Opening(Option<&'a Image>, (u32, u32)),
    /// It could not be opened, and why.
    Trouble {
        title: &'a str,
        text: &'a str,
    },
}

/// How the pointer, the keyboard and the clock stand on the editor.
#[derive(Clone, Copy, Debug)]
pub(super) struct Pose<'a> {
    pub hover: Option<Hit>,
    pub pressed: Option<Hit>,
    /// What the keyboard is visibly on.
    pub focus: Option<Hit>,
    pub thumbnail: Option<&'a Image>,
    pub progress: Option<bar::Progress>,
    /// How far the dock's options have grown out, 0 to 1.
    pub grown: f32,
}

impl Default for Pose<'_> {
    fn default() -> Self {
        Self {
            hover: None,
            pressed: None,
            focus: None,
            thumbnail: None,
            progress: None,
            grown: 1.,
        }
    }
}

/// Draws the editor on the card: the stage and what lies on it, the command bar, the zoom
/// control and the dock.
pub(super) fn draw(p: &mut Painter, look: &Look, laid: &Laid, shown: &Shown<'_>, pose: &Pose<'_>) {
    let pal = &look.pal;
    let at = &laid.at;
    p.fill(at.stage, look.stage());
    let clip = p.clip(at.stage);
    match shown {
        Shown::Capture(viewer) => viewer.draw(p, look, at),
        Shown::Opening(thumbnail, size) => {
            let r = fit(at.room, *size, p.px());
            parts::lift(p, look, r);
            match thumbnail {
                Some(image) => parts::cover(p, image, r),
                None => p.fill(r, pal.field),
            }
        }
        Shown::Trouble { title, text } => {
            let room = at.room;
            let title_at = Rect::new(room.x, room.cy() - 26., room.w, 24.);
            p.text_center(Face::Semibold, T_STRONG, title_at, title, pal.text);
            let h = (room.bottom() - room.cy()).max(0.);
            let w = room.w.min(520.);
            let text_at = Rect::new(room.cx() - w / 2., room.cy() + 2., w, h);
            for line in p.paragraph_lines(Face::Ui, T_BODY, text_at.w, text, pal.muted) {
                let words = text.get(line.range.clone()).unwrap_or_default().trim();
                let r = Rect::new(text_at.x, text_at.y + line.y, text_at.w, line.height);
                p.text_center(Face::Ui, T_BODY, r, words, pal.muted);
            }
        }
    }
    p.restore(clip);
    let command = |hit: Option<Hit>| match hit {
        Some(Hit::Do(command)) => Some(command),
        _ => None,
    };
    let state = bar::State {
        hover: command(pose.hover),
        pressed: command(pose.pressed),
        focus: command(pose.focus),
        picture: pose.thumbnail,
        progress: pose.progress,
    };
    laid.bar.draw(p, look, &state);
    let percent = match shown {
        Shown::Capture(viewer) => Some(viewer.percent(at)),
        _ => None,
    };
    if let (Some(cells), Some(percent)) = (&laid.zoom, percent) {
        draw_zoom(p, look, cells, percent, &state);
    }
    if let Some(dock) = &laid.dock {
        let key = |hit: Option<Hit>| match hit {
            Some(Hit::Dock(key)) => Some(key),
            _ => None,
        };
        let state = dock::State {
            hover: key(pose.hover),
            pressed: key(pose.pressed),
            focus: key(pose.focus),
            grown: pose.grown,
            high_contrast: look.high_contrast,
        };
        dock.draw(p, pal, &state);
    }
}

/// The zoom control. On a picture that fills the stage it has a ground of its own, so that it
/// reads on any capture.
fn draw_zoom(
    p: &mut Painter,
    look: &Look,
    cells: &[(Command, Rect); 3],
    percent: f32,
    state: &bar::State<'_, Command>,
) {
    let pal = &look.pal;
    if percent > 100.5
        || state
            .hover
            .is_some_and(|c| cells.iter().any(|(o, _)| *o == c))
    {
        let [(_, a), _, (_, b)] = *cells;
        let r = Rect::new(a.x - 2., a.y - 2., b.right() - a.x + 4., a.h + 4.);
        p.frame(r, R_CONTROL + 1., pal.popup, pal.popup_line);
    }
    for (command, r) in cells {
        let on = |key: Option<Command>| key == Some(*command);
        if on(state.hover) {
            let fill = if on(state.pressed) {
                pal.press
            } else {
                pal.hover
            };
            p.rbox(*r, R_CONTROL, fill);
        }
        if *command == Command::Fit {
            let words = format!("{percent:.0}%");
            p.text_center(Face::Ui, T_META, *r, &words, pal.text);
        } else {
            let icon = command.face().icon;
            p.icon(icon, 16., r.cx(), r.cy(), pal.muted);
        }
        if on(state.focus) {
            mdshared_ui::focus::draw_ring(p, pal, *r, R_CONTROL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::deliver::{output_pixels, save};
    use super::super::library::{DECODE_GATE, thumbnail};
    use super::super::shell::{View, Words};
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn a_save_conflict_keeps_the_edits_and_never_loops_on_close() {
        use crate::annotation::{Command, Tool as Pen};
        let directory = crate::annotation::TestDirectory::new("conflict");
        let library = directory.path().join("library");
        let bounds = mdcap_model::geom::Rect::new(0, 0, 40, 30);
        let stored = mdcap_library::store(
            &library,
            &mdcap_library::Shot {
                time_ms: 10,
                fields: mdcap_model::names::Fields {
                    year: 2026,
                    month: 12,
                    day: 11,
                    ..Default::default()
                },
                bounds,
                pointer: None,
                displays: "",
                coverage: &[bounds],
                cursor: None,
            },
            &vec![0x00405060; 40 * 30],
        )
        .unwrap();
        mdcap_library::finish(
            &library,
            &stored,
            Some(bounds),
            "confirmed-key",
            None,
            "gdi",
            &[
                "selection_rounding=none".into(),
                "picture_file=original.png".into(),
            ],
        )
        .unwrap();
        let open = || {
            let (image, source) = mdcap_library::load_stored_screenshot(&library, &stored).unwrap();
            Viewer::new(image, source)
        };
        let draw = |viewer: &mut Viewer, to: [f32; 2]| {
            viewer.edit.command(Command::Tool(Pen::Line));
            viewer.edit.press([2., 2.], 5.);
            viewer.edit.moved(to, false);
            viewer.edit.release();
            viewer.render().unwrap();
        };
        // Two windows open the same capture and both draw.
        let (mut mine, mut theirs) = (open(), open());
        draw(&mut theirs, [30., 20.]);
        let saved = mdcap_library::annotations::save(
            &library,
            &theirs.source,
            &theirs.saved,
            &theirs.edit.document,
        );
        super::super::editor::log_annotation_save(&library, &theirs.source, &saved);
        saved.unwrap();
        draw(&mut mine, [10., 25.]);
        let edits = mine.edit.document.clone();
        assert!(mine.may_save());
        let refused = mdcap_library::annotations::save(
            &library,
            &mine.source,
            &mine.saved,
            &mine.edit.document,
        );
        super::super::editor::log_annotation_save(&library, &mine.source, &refused);
        // One line per save: the lock time of the one that published, the reason of the other.
        let log = std::fs::read_to_string(library.join("log").join("annotation-save.log")).unwrap();
        let lines: Vec<_> = log.lines().collect();
        let id = stored.id.to_text();
        assert_eq!(lines.len(), 2, "{log}");
        assert!(
            lines[0].starts_with(&format!("annotation_save id={id} lock_held_us=")),
            "{log}"
        );
        assert!(
            lines[1].starts_with(&format!("annotation_save id={id} failed:")),
            "{log}"
        );
        let error = refused.unwrap_err();
        assert!(mdcap_library::annotations::is_conflict(&error));
        mine.save_failed(true, &error.to_string(), false);
        assert_eq!(mine.edit.document, edits);
        assert!(mine.dirty() && mine.conflicted());
        // The same save is not started again, whatever asks for it.
        assert!(!mine.may_save());
        assert!(mine.note.contains("Discard my changes and reload"));
        // The explicit way out is offered where the pointer can reach it.
        let window = shell::shell(1200., 800., View::Editor, Words::default());
        let at = layout(&window, 0.);
        let (_, button) = mine
            .options_row(at.options)
            .item(Hit::View(Tool::Reload))
            .unwrap();
        assert_eq!(
            mine.hit(&at, button.cx(), button.cy()),
            Some(Hit::View(Tool::Reload))
        );
        assert!(!matches!(
            theirs.hit(&at, button.cx(), button.cy()),
            Some(Hit::View(Tool::Reload))
        ));
        // Closing: told once, then it closes without the edits and without another save.
        assert!(!mine.close_requested());
        assert!(mine.note.contains("Close again"));
        assert_eq!(mine.edit.document, edits);
        assert!(mine.close_requested());
        assert!(!mine.dirty() && mine.save_failure.is_none());
        assert_ne!(mine.edit.document, edits);

        // The other way out: discard and reload shows the other window's revision.
        let mut mine = open();
        assert_eq!(mine.saved, theirs.edit.document);
        draw(&mut mine, [5., 5.]);
        mine.save_failed(true, "conflict", false);
        mine.abandon_edits();
        assert!(!mine.dirty() && !mine.conflicted());
        assert_eq!(mine.edit.document, theirs.edit.document);
        assert!(mine.close_requested());

        // A failure that is not a conflict is tried again; one that fails a close is not
        // repeated behind the user's back either.
        draw(&mut mine, [8., 12.]);
        mine.save_failed(false, "disk full", false);
        assert!(mine.may_save() && mine.close_requested() && mine.dirty());
        mine.save_failed(false, "disk full", true);
        assert!(mine.note.contains("Close again to discard"));
        assert!(mine.close_requested() && !mine.dirty());
    }

    #[test]
    fn annotated_handoffs_match_the_compositor() {
        use crate::annotation::{file_formats, note_thumbnail, picture_formats};
        use mdcap_clip::FormatId;
        use mdcap_library::annotations::{self, Document, Geometry, Object};
        use mdcap_model::{geom::Rect as Area, names::Fields};
        use std::fs;

        let directory = crate::annotation::TestDirectory::new("handoff");
        let root = directory.path();
        let library = root.join("library");
        let bounds = Area::new(-23, 15, 340, 186);
        let fields = Fields {
            year: 2026,
            month: 12,
            day: 11,
            width: 340,
            height: 186,
            ..Fields::default()
        };
        let stored = mdcap_library::store(
            &library,
            &mdcap_library::Shot {
                time_ms: 10,
                fields: fields.clone(),
                bounds,
                pointer: None,
                displays: "",
                coverage: &[Area::new(-23, 15, 337, 186)],
                cursor: None,
            },
            &vec![0x0072a5b2; 340 * 186],
        )
        .unwrap();
        mdcap_library::finish(
            &library,
            &stored,
            Some(bounds),
            "confirmed-key",
            None,
            "gdi",
            &[
                "selection_rounding=none".into(),
                "picture_file=original.png".into(),
            ],
        )
        .unwrap();
        let (base, source) = mdcap_library::load_stored_screenshot(&library, &stored).unwrap();
        let document = Document {
            crop: None,
            objects: vec![Object {
                colour: [231, 17, 42],
                shape: Geometry::Arrow {
                    from: [5., 40.],
                    to: [300., 153.],
                    width: 8.,
                },
            }],
        };
        annotations::save(&library, &source, &Document::default(), &document).unwrap();
        let expected = annotations::composite(base.clone(), &document).unwrap();
        let png = mdcap_library::png(&expected).unwrap();
        let (_, source) = mdcap_library::load_stored_screenshot(&library, &stored).unwrap();
        let viewer = Viewer::new(base, source);
        assert_eq!(viewer.rendered().rgba, expected.rgba);
        let prepared =
            output_pixels(&library, &viewer.source, Some((&viewer.image, &document))).unwrap();
        let outbound = prepared.image();
        let outbound_png = mdcap_library::png(outbound).unwrap();
        let formats = picture_formats(outbound, outbound_png.clone()).unwrap();
        assert_eq!(formats[0], (FormatId::Png, png.clone()));
        let expected_pixels =
            mdcap_clip::Pixels::new(expected.width, expected.height, &expected.rgba).unwrap();
        assert_eq!(
            formats[1],
            (FormatId::DibV5, mdcap_clip::dibv5(&expected_pixels))
        );
        assert_eq!(
            formats[2],
            (FormatId::Dib, mdcap_clip::dib(&expected_pixels))
        );
        let save_as = root.join("Save As.png");
        save(outbound, &save_as, &library, false).unwrap();
        assert_eq!(fs::read(save_as).unwrap(), png);
        let folder_copy =
            mdcap_library::save(&library, &root.join("Pictures"), &fields, &outbound_png).unwrap();
        assert_eq!(fs::read(folder_copy).unwrap(), png);
        let staged =
            mdcap_library::handoff::stage(&library, &prepared, &|| Ok(Vec::new())).unwrap();
        let prepared = staged.path();
        assert!(prepared.starts_with(library.join(mdcap_library::handoff::DIR)));
        let formats = file_formats(prepared).unwrap();
        assert_eq!(formats[0].0, FormatId::HDrop);
        let words: Vec<_> = formats[0].1[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .take_while(|word| *word != 0)
            .collect();
        let path = String::from_utf16(&words).unwrap();
        assert_eq!(fs::read(path).unwrap(), png);
        assert_eq!(fs::read(prepared).unwrap(), png);
        let cancel = AtomicBool::new(false);
        let thumb = thumbnail(&library, viewer.source.entry(), &DECODE_GATE, &cancel).unwrap();
        assert_eq!(
            thumb.image.rgba,
            expected.scaled_to_fit(248, 144).unwrap().rgba
        );
        let quiet = note_thumbnail(outbound).unwrap();
        assert_eq!(quiet.rgba, expected.scaled_to_fit(308, 171).unwrap().rgba);
        drop(viewer);
    }

    #[test]
    fn a_view_only_screenshot_shows_its_reason_and_offers_no_output() {
        use mdcap_model::{geom::Rect as Area, names::Fields};
        let directory = crate::annotation::TestDirectory::new("view-only");
        let root = directory.path().to_path_buf();
        let bounds = Area::new(0, 0, 2, 1);
        let shot = mdcap_library::Shot {
            time_ms: 10,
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
        let stored = mdcap_library::store(&root, &shot, &[0x010203, 0x040506]).unwrap();
        let load = || {
            let entry = mdcap_library::history(&root).unwrap().entries.remove(0);
            let (image, source) = mdcap_library::load_screenshot(&entry, &|| Ok(())).unwrap();
            Viewer::new(image, source)
        };
        // Not confirmed yet: the whole original, to look at only.
        let mut unused = load();
        unused.note = "Copied".into();
        assert!(matches!(unused.output(), Output::ViewOnly(_)));
        assert_eq!(
            unused.status(),
            "View only: no selection was confirmed for this screenshot."
        );
        let rounding = ["selection_rounding=none".to_string()];
        let crop = Area::new(1, 0, 1, 1);
        mdcap_library::finish(&root, &stored, Some(crop), "copied", None, "sdr", &rounding)
            .unwrap();
        let mut confirmed = load();
        assert_eq!(confirmed.output(), Output::Allowed);
        assert_eq!(confirmed.image.rgba, [4, 5, 6, 255]);
        confirmed.note = "Copied".into();
        assert_eq!(confirmed.status(), "Copied");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_editors_parts_follow_each_other_down_the_card() {
        for (w, h) in [(560., 360.), (720., 520.), (1120., 740.), (1720., 960.)] {
            let s = shell::shell(w, h, View::Editor, Words::default());
            for notices in [0., 70., 2000.] {
                let at = layout(&s, notices);
                assert_eq!(at.tools.cy(), shell::bar(s.card).cy());
                assert!(at.tools.x >= s.back.map_or(s.card.x, Rect::right));
                assert!(at.options.y >= shell::bar(s.card).bottom());
                assert!(at.content.y >= at.options.bottom());
                assert!(at.canvas.y >= at.content.y && at.canvas.h >= 0.);
                assert_eq!(at.canvas.bottom(), at.status.y);
                assert_eq!(at.status.bottom(), h);
                for r in [at.tools, at.options, at.canvas, at.status] {
                    assert!(r.x >= s.card.x && r.right() <= w && r.w > 0.);
                }
            }
            let moved = layout(&s, 70.).canvas.y - layout(&s, 0.).canvas.y;
            assert_eq!(moved, 70., "the picture is fitted under the info bars");
        }
    }
}
