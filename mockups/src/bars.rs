//! The annotation toolbars, laid out and drawn by the application's own `mdcap_draw::toolbar`.
//! The rows are built here as `annotation.rs` builds them in the application (the same icons,
//! tips, groups and order), for one made-up state: the rectangle around the note is selected.

use mdcap_draw::icons;
use mdcap_draw::toolbar::{Group, Item, Row, Strip};
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::glyph;
use mdshared_ui::overlay::Bubble;
use mdshared_ui::theme::Palette;

/// An item's name in the mockups: its tip, which is unique.
pub type Key = &'static str;

const COLOURS: [([u8; 3], &str); 6] = [
    ([229, 57, 53], "Red"),
    ([255, 225, 40], "Yellow"),
    ([0, 164, 83], "Green"),
    ([47, 110, 235], "Blue"),
    ([255; 3], "White"),
    ([25; 3], "Black"),
];
const WIDTHS: [&str; 6] = [
    "Width 2", "Width 4", "Width 8", "Width 14", "Width 24", "Width 38",
];

fn icon(icon: &'static str, tip: Key) -> Item<Key> {
    Item::icon(tip, icon, tip)
}

/// The tools: Select (and Crop and Pick in the editor), the drawing tools, the marking tools,
/// then Undo and Redo. `current` is the chosen tool's tip.
pub fn tools(editor: bool, current: Key) -> Vec<Group<Key>> {
    let on = |item: Item<Key>| {
        let chosen = item.tip == current;
        item.on(chosen)
    };
    let mut first = vec![on(icon(icons::SELECT, "Select · V"))];
    if editor {
        first.push(on(icon(icons::CROP, "Crop · K")));
        first.push(on(icon(
            icons::PICK,
            "Pick a colour · I, Shift+I to draw with it",
        )));
    }
    let draw = [
        (icons::ARROW, "Arrow · A"),
        (icons::LINE, "Line · Shift+A"),
        (icons::RECT, "Rectangle · R"),
        (icons::ELLIPSE, "Ellipse · E"),
        (icons::PEN, "Pen · D"),
        (icons::MARKER, "Highlighter · H"),
        (icons::TEXT, "Text · T"),
    ];
    let mark = [
        (icons::STEP, "Step number · N"),
        (icons::CALLOUT, "Callout · B"),
        (icons::REDACT, "Redact · X"),
        (icons::SPOTLIGHT, "Spotlight · G"),
        (icons::MAGNIFIER, "Magnifier · M"),
        (icons::MEASURE, "Measure · U"),
    ];
    vec![
        Group::new(first),
        Group::new(draw.into_iter().map(|(i, t)| on(icon(i, t))).collect()),
        Group::new(mark.into_iter().map(|(i, t)| on(icon(i, t))).collect()),
        Group::new(vec![
            icon(glyph::UNDO, "Undo · Ctrl+Z"),
            icon(glyph::REDO, "Redo · Ctrl+Y").enabled(false),
        ]),
    ]
}

/// The options of a rectangle: the caption, the colours and the widths (red, width 4).
pub fn rectangle_options() -> Vec<Group<Key>> {
    let mut width = vec![Item::caption("Width")];
    width.extend(
        WIDTHS
            .iter()
            .enumerate()
            .map(|(i, &tip)| Item::weight(tip, 1.5 + i as f32 * 1.7, tip).on(i == 1)),
    );
    vec![
        Group::new(vec![Item::caption("Rectangle")]),
        Group::new(
            COLOURS
                .iter()
                .enumerate()
                .map(|(i, &(c, name))| Item::swatch(name, c, name).on(i == 0))
                .collect(),
        ),
        Group::joined(width),
    ]
}

/// Duplicate, Back, Front and Delete; usable, since an object is selected.
pub fn selection() -> Group<Key> {
    Group::new(vec![
        icon(icons::DUPLICATE, "Duplicate · Ctrl+D"),
        icon(icons::BACKWARD, "Send backward · ["),
        icon(icons::FORWARD, "Bring forward · ]"),
        icon(glyph::DELETE, "Delete · Del"),
    ])
}

/// The same, with nothing selected: shown, but not usable.
pub fn selection_off() -> Group<Key> {
    let mut group = selection();
    for item in &mut group.items {
        item.enabled = false;
    }
    group
}

/// Copy as a file and drag the file out.
pub fn files() -> Group<Key> {
    Group::new(vec![
        icon(icons::COPY_FILE, "Copy as a file · Ctrl+Shift+C"),
        icon(icons::DRAG, "Drag the file into another app"),
    ])
}

/// The editor's delivery buttons.
pub fn delivery() -> Group<Key> {
    Group::new(vec![
        Item::button(
            "Save As a PNG · Ctrl+S",
            Some(glyph::SAVE_AS),
            "Save As…",
            false,
            "Save As a PNG · Ctrl+S",
        ),
        Item::button(
            "Copy · Ctrl+C",
            Some(glyph::COPY),
            "Copy",
            true,
            "Copy · Ctrl+C",
        ),
    ])
}

/// The zoom controls of the editor's status line.
pub fn zoom() -> Group<Key> {
    Group::new(vec![
        icon(glyph::ZOOM_OUT, "Zoom out · Ctrl+−"),
        Item::text(
            "Fit to the window · Ctrl+0",
            "100%",
            "Fit to the window · Ctrl+0",
        ),
        icon(glyph::ZOOM, "Zoom in · Ctrl++"),
    ])
}

/// Lays a row out in `r` and draws it, `hover` lit.
pub fn draw(
    p: &mut Painter,
    pal: &Palette,
    r: Rect,
    row: Row<Key>,
    hover: Option<Key>,
) -> Strip<Key> {
    let strip = Strip::layout(r, row);
    strip.draw(p, pal, hover, None);
    strip
}

/// The tip of `key` in `strip`, as the application shows it after a short hover.
pub fn tip(p: &mut Painter, pal: &Palette, strip: &Strip<Key>, key: Key, win: (f32, f32)) {
    if let Some((item, at)) = strip.item(key) {
        let text = item.tip.clone();
        Bubble::tip(p, &text, at, win.0, win.1).draw(p, pal);
    }
}
