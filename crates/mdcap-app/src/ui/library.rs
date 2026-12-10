use super::{CaptureId, Face, Painter, Palette, Rect, chrome};
use mdcap_library::HistoryEntry;
use mdcap_model::journal::CaptureKind;
use mdshared_text::{bitmap::Bitmap, image::Image};
use mdshared_ui::overlay::draw_dialog_button;
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
};
use windows::{
    Win32::Foundation::HWND,
    Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    },
    core::{PWSTR, w},
};

pub(super) const WIDTH: f32 = 156.;
pub(super) const TOP: f32 = chrome::TITLE_H + 44.;
const ROW: f32 = 104.;
const FOOT: f32 = 29.;

#[derive(Default)]
pub(super) struct History {
    pub entries: Vec<HistoryEntry>,
    pub error: Option<String>,
    pub has_snapshot: bool,
    pub revision: u64,
    pub reading: bool,
    pub refresh_requested: bool,
    pub thumbnails: HashMap<CaptureId, Option<Image>>,
    pub loading_thumbnails: bool,
    offset: usize,
}

impl History {
    fn visible(h: f32) -> usize {
        (((h - TOP - FOOT) / ROW).floor() as usize).max(1)
    }

    pub fn page(&self, h: f32) -> &[HistoryEntry] {
        let start = self
            .offset
            .min(self.entries.len().saturating_sub(Self::visible(h)));
        &self.entries[start..(start + Self::visible(h)).min(self.entries.len())]
    }

    pub fn scroll(&mut self, h: f32, delta: isize) {
        let max = self.entries.len().saturating_sub(Self::visible(h));
        self.offset = self.offset.min(max).saturating_add_signed(delta).min(max);
    }

    pub fn reveal(&mut self, h: f32, id: CaptureId) {
        if let Some(index) = self.entries.iter().position(|entry| entry.capture.id == id) {
            let visible = Self::visible(h);
            self.offset = self
                .offset
                .min(index)
                .max((index + 1).saturating_sub(visible));
        }
    }

    pub fn hit(&self, h: f32, x: f32, y: f32) -> Option<CaptureId> {
        if x >= WIDTH || y < TOP || y >= h - FOOT {
            return None;
        }
        self.page(h)
            .get(((y - TOP) / ROW) as usize)
            .map(|entry| entry.capture.id)
    }

    pub fn draw(&self, p: &mut Painter, pal: &Palette, h: f32, selected: Option<CaptureId>) {
        let pane = Rect::new(0., TOP, WIDTH, (h - TOP - FOOT).max(0.));
        p.fill(pane, pal.bar);
        p.fill(Rect::new(WIDTH - 1., TOP, 1., pane.h), pal.line);
        let clip = p.clip(pane);
        for (i, entry) in self.page(h).iter().enumerate() {
            let capture = &entry.capture;
            let r = Rect::new(16., TOP + 9. + i as f32 * ROW, 124., 72.);
            if Some(capture.id) == selected {
                p.rbox(r.inset(-3.), 7., pal.accent);
            }
            p.rbox(r, 4., pal.field);
            let recording = capture.kind == CaptureKind::Recording;
            if let Some(Some(thumbnail)) = self.thumbnails.get(&capture.id) {
                let aspect = thumbnail.width as f32 / thumbnail.height as f32;
                let width = r.w.min(r.h * aspect);
                let height = width / aspect;
                paint_image(
                    p,
                    r,
                    Rect::new(r.cx() - width / 2., r.cy() - height / 2., width, height),
                    thumbnail,
                    pal.field,
                );
            } else {
                let label = if entry.directory.is_none() {
                    "Missing files"
                } else if recording {
                    "Recording"
                } else {
                    "Screenshot"
                };
                p.text_center(Face::Ui, 12., r, label, pal.muted);
            }
            if let Some(finished) = &capture.finished {
                let seconds = finished.duration_ms / 1000;
                let label = format!("{}:{:02}", seconds / 60, seconds % 60);
                let plate = Rect::new(r.right() - 49., r.bottom() - 21., 45., 17.);
                p.rbox(plate, 4., mdshared_ui::gfx::rgb(0x16181c));
                p.text_center(
                    Face::Semibold,
                    11.,
                    plate,
                    &label,
                    mdshared_ui::gfx::rgb(0xffffff),
                );
            }
            let when = mdcap_library::local_fields(capture.time_ms).map_or_else(
                |_| capture.id.to_text(),
                |f| format!("{:02}/{:02}  {:02}:{:02}", f.day, f.month, f.hour, f.minute),
            );
            p.text(
                Face::Ui,
                11.5,
                r.x + 2.,
                r.bottom() + 11.,
                &when,
                pal.text,
                r.w,
            );
        }
        p.restore(clip);
        if self.entries.len() > Self::visible(h) {
            let fraction = Self::visible(h) as f32 / self.entries.len() as f32;
            let position = self.offset.min(self.entries.len() - Self::visible(h)) as f32
                / self.entries.len() as f32;
            p.rbox(
                Rect::new(
                    WIDTH - 7.,
                    TOP + pane.h * position,
                    3.,
                    (pane.h * fraction).max(8.),
                ),
                2.,
                pal.muted,
            );
        }
    }
}

pub(super) fn thumbnail(entry: &HistoryEntry) -> Option<Image> {
    let picture = if entry.capture.kind == CaptureKind::Recording {
        mdcap_library::thumbnail_picture(entry).ok()?
    } else {
        mdcap_library::screenshot_picture(entry).ok()?
    };
    picture.scaled_to_fit(248, 144)
}

fn paint_image(p: &mut Painter, clip: Rect, placed: Rect, image: &Image, background: [u8; 3]) {
    let (left, top, right, bottom) = p.dev_rect(clip);
    let (x, y, x1, y1) = p.dev_rect(placed);
    let left = left.max(x);
    let top = top.max(y);
    let right = right.min(x1);
    let bottom = bottom.min(y1);
    if left >= right || top >= bottom {
        return;
    }
    let mut bitmap = Bitmap::new((right - left) as u32, (bottom - top) as u32);
    bitmap.clear(background);
    bitmap.image(
        &image.rgba,
        image.width,
        image.height,
        (x - left) as f32,
        (y - top) as f32,
        (x1 - x) as f32,
        (y1 - y) as f32,
    );
    p.blit(&bitmap, 0, bottom - top, left, top);
}

#[derive(Default)]
struct Viewport {
    zoom: Option<f32>,
    pan: (f32, f32),
    pub drag: Option<(f32, f32)>,
}

impl Viewport {
    fn scale(&self, canvas: Rect, image: &Image) -> f32 {
        self.zoom.unwrap_or_else(|| {
            ((canvas.w - 32.).max(1.) / image.width as f32)
                .min((canvas.h - 32.).max(1.) / image.height as f32)
                .min(1.)
        })
    }

    // The capture and future objects share this image-space to canvas transform.
    fn image_rect(&self, canvas: Rect, image: &Image) -> Rect {
        let scale = self.scale(canvas, image);
        let w = image.width as f32 * scale;
        let h = image.height as f32 * scale;
        Rect::new(
            canvas.cx() + self.pan.0 - w / 2.,
            canvas.cy() + self.pan.1 - h / 2.,
            w,
            h,
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum Tool {
    ZoomOut,
    Fit,
    ZoomIn,
    Save,
    Copy,
}

pub(super) struct Viewer {
    pub source: mdcap_library::ScreenshotSource,
    pub image: std::sync::Arc<Image>,
    viewport: Viewport,
    pub note: String,
}

impl Viewer {
    pub fn new(image: Image, source: mdcap_library::ScreenshotSource) -> Self {
        Self {
            image: std::sync::Arc::new(image),
            source,
            viewport: Viewport::default(),
            note: String::new(),
        }
    }

    pub fn canvas(w: f32, h: f32) -> Rect {
        Rect::new(WIDTH, TOP, (w - WIDTH).max(0.), (h - TOP - FOOT).max(0.))
    }

    fn buttons(w: f32) -> [(Tool, &'static str, Rect); 5] {
        let y = chrome::TITLE_H + 6.;
        [
            (Tool::ZoomOut, "−", Rect::new(WIDTH + 12., y, 32., 32.)),
            (Tool::Fit, "Fit", Rect::new(WIDTH + 48., y, 44., 32.)),
            (Tool::ZoomIn, "+", Rect::new(WIDTH + 96., y, 32., 32.)),
            (Tool::Save, "Save As…", Rect::new(w - 184., y, 94., 32.)),
            (Tool::Copy, "Copy", Rect::new(w - 82., y, 70., 32.)),
        ]
    }

    pub fn hit(w: f32, x: f32, y: f32) -> Option<Tool> {
        Self::buttons(w)
            .into_iter()
            .find(|(_, _, r)| r.contains(x, y))
            .map(|(tool, _, _)| tool)
    }

    pub fn fit(&mut self) {
        self.viewport = Viewport::default();
    }

    pub fn zoom(&mut self, canvas: Rect, at: (f32, f32), factor: f32) {
        let scale = self.viewport.scale(canvas, &self.image);
        let zoom = (scale * factor).clamp(scale.min(0.02), 8.);
        let ratio = zoom / scale;
        let (dx, dy) = (at.0 - canvas.cx(), at.1 - canvas.cy());
        self.viewport.pan = (
            dx + (self.viewport.pan.0 - dx) * ratio,
            dy + (self.viewport.pan.1 - dy) * ratio,
        );
        self.viewport.zoom = Some(zoom);
        self.clamp_pan(canvas);
    }

    pub fn drag(&mut self, at: Option<(f32, f32)>) {
        self.viewport.drag = at;
    }

    pub fn pan(&mut self, canvas: Rect, at: (f32, f32)) -> bool {
        let Some(last) = self.viewport.drag else {
            return false;
        };
        self.viewport.pan.0 += at.0 - last.0;
        self.viewport.pan.1 += at.1 - last.1;
        self.viewport.drag = Some(at);
        self.clamp_pan(canvas);
        true
    }

    fn clamp_pan(&mut self, canvas: Rect) {
        let placed = self.viewport.image_rect(canvas, &self.image);
        let x = (canvas.w + placed.w) / 2. - 32.;
        let y = (canvas.h + placed.h) / 2. - 32.;
        self.viewport.pan.0 = self.viewport.pan.0.clamp(-x.max(0.), x.max(0.));
        self.viewport.pan.1 = self.viewport.pan.1.clamp(-y.max(0.), y.max(0.));
    }

    pub fn draw(&self, p: &mut Painter, pal: &Palette, w: f32, h: f32) {
        let canvas = Self::canvas(w, h);
        let placed = self.viewport.image_rect(canvas, &self.image);
        let clip = p.clip(canvas);
        p.shadow(placed, 0., pal.dark);
        paint_image(p, canvas, placed, &self.image, pal.field);
        p.restore(clip);
        for (tool, label, r) in Self::buttons(w) {
            draw_dialog_button(p, pal, r, label, matches!(tool, Tool::Copy), false, false);
        }
        let status = Rect::new(0., h - FOOT, w, FOOT);
        p.fill(status, pal.bar);
        let detail = format!(
            "{} × {}   PNG   {:.0}%     {}",
            self.image.width,
            self.image.height,
            self.viewport.scale(canvas, &self.image) * 100.,
            self.note
        );
        p.text(Face::Ui, 12., 16., status.cy(), &detail, pal.muted, w - 32.);
    }
}

pub(super) fn copy(image: &Image) -> Result<(), String> {
    let pixels = mdcap_clip::Pixels::new(image.width, image.height, &image.rgba)
        .ok_or_else(|| "Invalid screenshot pixels".to_string())?;
    let png = mdcap_library::png(image).map_err(|e| e.to_string())?;
    mdcap_capture::publish_clipboard(&mdcap_clip::Formats::picture_with_png(&pixels, png))
        .map_err(|e| e.to_string())
}

pub(super) fn choose_path(parent: HWND, id: CaptureId) -> io::Result<Option<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = vec![0u16; 32768];
    let name = format!("mdcap-{}.png", id.to_text());
    for (slot, unit) in buffer.iter_mut().zip(name.encode_utf16()) {
        *slot = unit;
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: parent,
        lpstrFilter: w!("PNG image\0*.png\0\0"),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("png"),
        Flags: OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: The modal dialog runs on the UI thread, with a live owner and output buffer.
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        let code = unsafe { CommDlgExtendedError() }.0;
        return if code == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("Save dialog error {code}")))
        };
    }
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    Ok(Some(
        PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len])).with_extension("png"),
    ))
}

pub(super) fn save(image: &Image, path: &Path, library: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Choose a destination folder"))?
        .canonicalize()?;
    if parent.starts_with(library.canonicalize()?) {
        return Err(io::Error::other(
            "Choose a folder outside the mdcap library",
        ));
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("Choose a file name"))?;
    mdcap_library::save_png_as(&parent.join(name), image)
}
