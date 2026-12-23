//! The made-up library: a dozen drawn captures of different shapes, and what the library knows
//! about each (time, kind, size, program, window title, star, annotated, HDR, length).
//!
//! Each capture is drawn once into a bitmap of its own; the screens scale it into a thumbnail,
//! a tile or the stage. Every name is invented.

use mdshared_text::bitmap::Bitmap;
use mdshared_ui::gfx::{Along, Face, Gfx, Painter, Path, Rect, Rgb, mix, rgb};

use super::ds::{BLACK, WHITE, dot};

pub struct Entry {
    pub title: &'static str,
    pub app: &'static str,
    /// The clock time of the capture.
    pub time: &'static str,
    /// 0 today, 1 yesterday, 2 and 3 earlier days.
    pub day: usize,
    /// The capture's own pixels, as the library reports them.
    pub px: (u32, u32),
    /// A recording's length.
    pub length: Option<&'static str>,
    pub star: bool,
    pub annotated: bool,
    pub hdr: bool,
    /// The size it is drawn at here, and what draws it.
    size: (f32, f32),
    draw: fn(&mut Painter, f32, f32),
}

impl Entry {
    pub fn aspect(&self) -> f32 {
        self.size.0 / self.size.1
    }
    /// "1624 × 920".
    pub fn pixels(&self) -> String {
        format!("{} × {}", self.px.0, self.px.1)
    }
}

pub const DAYS: [(&str, &str); 4] = [
    ("Today", "Wednesday 23 December"),
    ("Yesterday", "Tuesday 22 December"),
    ("Monday", "21 December"),
    ("Last week", "14 to 20 December"),
];

const fn e(
    title: &'static str,
    app: &'static str,
    time: &'static str,
    day: usize,
    px: (u32, u32),
    size: (f32, f32),
    draw: fn(&mut Painter, f32, f32),
) -> Entry {
    Entry { title, app, time, day, px, length: None, star: false, annotated: false, hdr: false, size, draw }
}

pub const WEB: usize = 0;
pub const VIDEO: usize = 2;
pub const INVOICE: usize = 3;

pub const ENTRIES: [Entry; 16] = [
    Entry { annotated: true, ..e("Weekly orders – Larkspur", "Fennel", "14:02", 0, (1624, 920), (812.0, 460.0), web) },
    Entry { star: true, ..e("layout.rs – shelf", "Codewright", "13:40", 0, (1520, 960), (760.0, 480.0), code) },
    Entry { length: Some("0:41"), hdr: true, ..e("Harbour walk.mp4", "Reel", "11:15", 0, (1920, 1080), (800.0, 450.0), video) },
    e("Invoice 2041", "Fennel", "11:02", 0, (880, 1152), (440.0, 576.0), invoice),
    e("cargo test", "Terminal", "10:58", 0, (1280, 800), (640.0, 400.0), terminal),
    e("Route to Alder Quay", "Waymark", "09:40", 0, (1440, 920), (720.0, 460.0), map),
    Entry { star: true, ..e("Desktop, both displays", "Whole screen", "09:12", 0, (5120, 1440), (1200.0, 338.0), pano) },
    e("Notes on slow starts", "Fennel", "16:05", 1, (800, 2960), (400.0, 1480.0), tall),
    Entry { length: Some("0:12"), ..e("Menu flicker", "Codewright", "12:12", 1, (1280, 800), (640.0, 400.0), terminal_b) },
    Entry { annotated: true, ..e("Sound", "Settings", "09:31", 1, (840, 1040), (420.0, 520.0), dialog) },
    e("Design review", "Parley", "21:30", 2, (760, 1120), (380.0, 560.0), chat),
    Entry { annotated: true, ..e("Budget 2027.sheet", "Tally", "19:02", 2, (1520, 840), (760.0, 420.0), sheet) },
    e("Could not save", "Codewright", "15:47", 2, (840, 300), (420.0, 150.0), error),
    Entry { hdr: true, star: true, ..e("Lake at dusk.jxl", "Photos", "11:26", 2, (2560, 1920), (640.0, 480.0), photo) },
    Entry { length: Some("1:03"), ..e("Onboarding flow", "Fennel", "16:48", 3, (1624, 920), (812.0, 460.0), web_b) },
    e("Release checklist", "Fennel", "10:20", 3, (1400, 900), (700.0, 450.0), checklist),
];

/// Writes the captures themselves, and the frames of a short clip, to fill a trial library with.
pub fn write_samples(dir: &std::path::Path, gfx: &mut Gfx) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut save = |name: String, (w, h): (f32, f32), draw: &dyn Fn(&mut Painter, f32, f32)| {
        let mut bmp = Bitmap::new((w * 2.0) as u32, (h * 2.0) as u32);
        draw(&mut Painter::new(&mut bmp, gfx, 2.0), w, h);
        bmp.write_png(&dir.join(name))
    };
    for (i, e) in ENTRIES.iter().enumerate() {
        save(format!("{i:02}.png"), e.size, &e.draw)?;
    }
    for i in 0..120 {
        let sun = 0.2 + 0.6 * i as f32 / 120.0;
        save(format!("frame{i:03}.png"), (640.0, 360.0), &|p, w, h| video_at(p, w, h, sun))?;
    }
    Ok(())
}

/// The captures drawn to pixels.
pub struct Shots {
    pics: Vec<(Vec<u8>, u32, u32)>,
}

impl Shots {
    pub fn render(gfx: &mut Gfx, scale: f32) -> Shots {
        let mut pics = Vec::new();
        for entry in &ENTRIES {
            let (w, h) = entry.size;
            let (bw, bh) = ((w * scale) as u32, (h * scale) as u32);
            let mut bmp = Bitmap::new(bw, bh);
            {
                let mut p = Painter::new(&mut bmp, gfx, scale);
                (entry.draw)(&mut p, w, h);
            }
            let mut rgba = bmp.pixels;
            for px in rgba.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }
            pics.push((rgba, bw, bh));
        }
        Shots { pics }
    }

    /// The whole capture scaled into `dst`.
    pub fn draw(&self, p: &mut Painter, i: usize, dst: Rect, radius: f32) {
        let (rgba, w, h) = &self.pics[i];
        p.image(rgba, *w, *h, dst, radius, 1.0);
    }

    /// The capture as its library thumbnail (`tw` pixels wide) enlarged into `dst`: what the
    /// editor shows while the picture itself is decoded.
    pub fn thumb(&self, p: &mut Painter, i: usize, dst: Rect, tw: u32) {
        let (rgba, w, h) = &self.pics[i];
        let th = (tw * h / w).max(1);
        let mut small = vec![0u8; (tw * th * 4) as usize];
        for y in 0..th {
            for x in 0..tw {
                let (x0, x1) = (x * w / tw, ((x + 1) * w / tw).max(x * w / tw + 1));
                let (y0, y1) = (y * h / th, ((y + 1) * h / th).max(y * h / th + 1));
                let mut sum = [0u32; 3];
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let at = ((sy * w + sx) * 4) as usize;
                        for c in 0..3 {
                            sum[c] += rgba[at + c] as u32;
                        }
                    }
                }
                let n = (x1 - x0) * (y1 - y0);
                let at = ((y * tw + x) * 4) as usize;
                for c in 0..3 {
                    small[at + c] = (sum[c] / n) as u8;
                }
                small[at + 3] = 255;
            }
        }
        p.image(&small, tw, th, dst, 0.0, 1.0);
    }

    /// The capture filling `dst`, cut to its aspect: a tall one keeps its top, a wide one its
    /// middle.
    pub fn cover(&self, p: &mut Painter, i: usize, dst: Rect, radius: f32) {
        let a = ENTRIES[i].aspect();
        let da = dst.w / dst.h;
        let old = p.clip(dst);
        if a < da {
            let h = dst.w / a;
            self.draw(p, i, Rect::new(dst.x, dst.y, dst.w, h), 0.0);
        } else {
            let w = dst.h * a;
            self.draw(p, i, Rect::new(dst.x - (w - dst.w) / 2.0, dst.y, w, dst.h), 0.0);
        }
        p.restore(old);
        let _ = radius;
    }
}

// ---- Drawing helpers ---------------------------------------------------------------------------

fn bars(p: &mut Painter, x: f32, y: f32, widths: &[f32], lh: f32, th: f32, c: Rgb) {
    for (i, w) in widths.iter().enumerate() {
        p.rbox(Rect::new(x, y + i as f32 * lh, *w, th), th / 2.0, c);
    }
}

fn poly_line(p: &mut Painter, pts: &[(f32, f32)], width: f32, c: Rgb) {
    let mut path = Path::new().move_to(pts[0].0, pts[0].1);
    for pt in &pts[1..] {
        path = path.line_to(pt.0, pt.1);
    }
    p.stroke_path(&path, width, c, 1.0);
}

// ---- The captures ------------------------------------------------------------------------------

const INK: Rgb = rgb(0x1F2328);
const SOFT: Rgb = rgb(0x656D76);
const RULE: Rgb = rgb(0xE3E6EA);
const BLUE: Rgb = rgb(0x2F6FEB);
const TEAL: Rgb = rgb(0x4B57C9);

/// A web dashboard: the editor's sample.
fn web(p: &mut Painter, w: f32, h: f32) {
    web_page(p, w, h, false);
}
fn web_b(p: &mut Painter, w: f32, h: f32) {
    web_page(p, w, h, true);
}

fn web_page(p: &mut Painter, w: f32, h: f32, alt: bool) {
    p.fill(Rect::new(0.0, 0.0, w, h), rgb(0xF6F7F9));
    // The site's own navigation.
    p.fill(Rect::new(0.0, 0.0, w, 44.0), WHITE);
    p.fill(Rect::new(0.0, 44.0, w, 1.0), RULE);
    p.rbox(Rect::new(20.0, 12.0, 20.0, 20.0), 5.0, TEAL);
    p.text(Face::Semibold, 14.0, 48.0, 22.0, "Larkspur", INK, 120.0);
    let mut x = 150.0;
    for (i, tab) in ["Orders", "Products", "Customers", "Reports"].iter().enumerate() {
        let on = i == if alt { 2 } else { 0 };
        let tw = p.text(Face::Ui, 12.5, x, 22.0, tab, if on { INK } else { SOFT }, 100.0);
        if on {
            p.fill(Rect::new(x, 42.0, tw, 2.0), TEAL);
        }
        x += tw + 26.0;
    }
    dot(p, w - 32.0, 22.0, 11.0, rgb(0xD9C7F5));
    p.text_center(Face::Semibold, 10.5, Rect::new(w - 43.0, 11.0, 22.0, 22.0), "MO", rgb(0x4B2E83));
    p.rbox(Rect::new(w - 230.0, 10.0, 170.0, 24.0), 12.0, rgb(0xF0F2F5));
    p.text(Face::Ui, 11.5, w - 216.0, 22.0, "Search orders", SOFT, 140.0);

    p.text(Face::Semibold, 20.0, 24.0, 76.0, if alt { "Welcome, Mira" } else { "Weekly orders" }, INK, 400.0);
    p.text(Face::Ui, 12.0, 24.0, 98.0, "14 to 20 December 2026 · all shops", SOFT, 400.0);
    let b = Rect::new(w - 24.0 - 96.0, 64.0, 96.0, 28.0);
    p.rbox(b, 6.0, TEAL);
    p.text_center(Face::Semibold, 12.0, b, "Export CSV", WHITE);
    let b2 = Rect::new(b.x - 8.0 - 104.0, 64.0, 104.0, 28.0);
    p.frame(b2, 6.0, WHITE, rgb(0xD0D5DB));
    p.text_center(Face::Ui, 12.0, b2, "Last 7 days", INK);

    // Three figures.
    let figs = [
        ("Orders", "1,284", "+8.2 %", true),
        ("Revenue", "€ 38,410", "+3.1 %", true),
        ("Refunds", "17", "+6", false),
    ];
    let cw = (w - 48.0 - 24.0) / 3.0;
    for (i, (name, value, delta, good)) in figs.iter().enumerate() {
        let r = Rect::new(24.0 + i as f32 * (cw + 12.0), 120.0, cw, 72.0);
        p.frame(r, 8.0, WHITE, RULE);
        p.text(Face::Ui, 11.5, r.x + 14.0, r.y + 20.0, name, SOFT, cw);
        p.text(Face::Semibold, 21.0, r.x + 14.0, r.y + 47.0, value, INK, cw);
        let c = if *good { rgb(0x1A7F4B) } else { rgb(0xC0362C) };
        p.text_right(Face::Semibold, 11.5, r.right() - 14.0, r.y + 49.0, delta, c);
    }

    // The chart.
    let chart = Rect::new(24.0, 204.0, w - 48.0 - 236.0, h - 204.0 - 20.0);
    p.frame(chart, 8.0, WHITE, RULE);
    p.text(Face::Semibold, 13.0, chart.x + 14.0, chart.y + 22.0, "Orders by day", INK, 200.0);
    dot(p, chart.right() - 150.0, chart.y + 22.0, 4.0, TEAL);
    p.text(Face::Ui, 11.0, chart.right() - 142.0, chart.y + 22.0, "This week", SOFT, 70.0);
    dot(p, chart.right() - 74.0, chart.y + 22.0, 4.0, rgb(0xC5CBD3));
    p.text(Face::Ui, 11.0, chart.right() - 66.0, chart.y + 22.0, "Last week", SOFT, 70.0);
    let plot = Rect::new(chart.x + 44.0, chart.y + 44.0, chart.w - 62.0, chart.h - 76.0);
    for i in 0..5 {
        let y = plot.y + plot.h * i as f32 / 4.0;
        p.fill(Rect::new(plot.x, y, plot.w, 1.0), if i == 4 { rgb(0xC9CED6) } else { rgb(0xEEF0F3) });
        let label = ["240", "180", "120", "60", "0"][i];
        p.text_right(Face::Ui, 10.5, plot.x - 8.0, y, label, SOFT);
    }
    let this = [0.52, 0.61, 0.58, 0.74, 0.33, 0.86, 0.79];
    let last = [0.48, 0.55, 0.60, 0.62, 0.57, 0.70, 0.66];
    let days = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let step = plot.w / 7.0;
    for i in 0..7 {
        let cx = plot.x + step * (i as f32 + 0.5);
        let bw = (step * 0.26).min(18.0);
        let (a, b) = (plot.h * last[i], plot.h * this[i]);
        p.rbox(Rect::new(cx - bw - 1.5, plot.bottom() - a, bw, a), 2.0, rgb(0xD5DAE1));
        p.rbox(Rect::new(cx + 1.5, plot.bottom() - b, bw, b), 2.0, if alt { BLUE } else { TEAL });
        p.text_center(Face::Ui, 10.5, Rect::new(cx - 20.0, plot.bottom() + 6.0, 40.0, 14.0), days[i], SOFT);
    }

    // The table at the right.
    let t = Rect::new(chart.right() + 12.0, chart.y, 224.0, chart.h);
    p.frame(t, 8.0, WHITE, RULE);
    p.text(Face::Semibold, 13.0, t.x + 14.0, t.y + 22.0, "Top shops", INK, 200.0);
    let rows = [
        ("Alder Quay", "312", "m.okafor@larkspur.example"),
        ("Brightwater", "268", "j.lindqvist@larkspur.example"),
        ("Cinder Lane", "241", "p.ferrand@larkspur.example"),
        ("Dunmore", "198", "s.achterberg@larkspur.example"),
        ("Eastgate", "154", "t.nakamura@larkspur.example"),
    ];
    for (i, (name, n, mail)) in rows.iter().enumerate() {
        let y = t.y + 44.0 + i as f32 * 36.0;
        if y + 36.0 > t.bottom() {
            break;
        }
        p.fill(Rect::new(t.x + 14.0, y, t.w - 28.0, 1.0), rgb(0xEEF0F3));
        p.text(Face::Ui, 12.0, t.x + 14.0, y + 13.0, name, INK, 130.0);
        p.text(Face::Ui, 10.5, t.x + 14.0, y + 27.0, mail, SOFT, t.w - 70.0);
        p.text_right(Face::Semibold, 12.0, t.right() - 14.0, y + 13.0, n, INK);
    }
}

/// Where things are in the web capture, as fractions of it: what the editor's annotations
/// point at.
pub mod web_at {
    /// The Friday bar of the chart (its top middle).
    pub const DIP: (f32, f32) = (0.455, 0.775);
    /// The "Refunds" figure card.
    pub const REFUNDS: (f32, f32, f32, f32) = (0.6798, 0.2609, 0.2906, 0.1565);
    /// The e-mail column of the table: x, first row's y, width, row step, height.
    pub const MAILS: (f32, f32, f32, f32, f32) = (0.7118, 0.5880, 0.1750, 0.0783, 0.024);
}

const C_BG: Rgb = rgb(0x1E1F24);
const C_SIDE: Rgb = rgb(0x191A1E);
const C_TEXT: Rgb = rgb(0xD7DAE0);
const C_DIM: Rgb = rgb(0x6F7682);
const C_KEY: Rgb = rgb(0xC792EA);
const C_FN: Rgb = rgb(0x82AAFF);
const C_STR: Rgb = rgb(0xC3E88D);
const C_NUM: Rgb = rgb(0xF78C6C);

fn code(p: &mut Painter, w: f32, h: f32) {
    p.fill(Rect::new(0.0, 0.0, w, h), C_BG);
    p.fill(Rect::new(0.0, 0.0, 168.0, h), C_SIDE);
    p.text(Face::Semibold, 10.5, 14.0, 20.0, "SHELF", C_DIM, 100.0);
    let files = ["src", "  main.rs", "  layout.rs", "  rows.rs", "  thumbs.rs", "  search.rs", "tests", "  layout.rs", "Cargo.toml", "README.md"];
    for (i, f) in files.iter().enumerate() {
        let y = 44.0 + i as f32 * 22.0;
        if i == 2 {
            p.fill(Rect::new(0.0, y - 11.0, 168.0, 22.0), rgb(0x2A2C33));
        }
        p.text(Face::Ui, 12.0, 14.0, y, f, if i == 2 { WHITE } else { C_TEXT }, 150.0);
    }
    p.fill(Rect::new(168.0, 0.0, w - 168.0, 32.0), C_SIDE);
    p.fill(Rect::new(168.0, 0.0, 110.0, 32.0), C_BG);
    p.fill(Rect::new(168.0, 0.0, 110.0, 2.0), C_FN);
    p.text(Face::Ui, 12.0, 182.0, 17.0, "layout.rs", WHITE, 90.0);
    p.text(Face::Ui, 12.0, 292.0, 17.0, "rows.rs", C_DIM, 90.0);
    let src: [&[(&str, Rgb)]; 17] = [
        &[("/// Lays tiles out in rows of one height.", C_DIM)],
        &[("pub fn ", C_KEY), ("justify", C_FN), ("(tiles: &[Tile], width: f32) -> Vec<Row> {", C_TEXT)],
        &[("    let mut ", C_KEY), ("rows = Vec::new();", C_TEXT)],
        &[("    let mut ", C_KEY), ("run = Run::new(", C_TEXT), ("132.0", C_NUM), (");", C_TEXT)],
        &[("    for ", C_KEY), ("tile ", C_TEXT), ("in ", C_KEY), ("tiles {", C_TEXT)],
        &[("        let ", C_KEY), ("a = tile.aspect().clamp(", C_TEXT), ("0.6", C_NUM), (", ", C_TEXT), ("2.6", C_NUM), (");", C_TEXT)],
        &[("        if ", C_KEY), ("run.width_with(a) > width {", C_TEXT)],
        &[("            rows.push(run.close(width));", C_TEXT)],
        &[("        }", C_TEXT)],
        &[("        run.add(tile.id, a);", C_TEXT)],
        &[("    }", C_TEXT)],
        &[("    rows.push(run.leave());", C_TEXT)],
        &[("    rows", C_TEXT)],
        &[("}", C_TEXT)],
        &[("", C_TEXT)],
        &[("#[test]", C_DIM)],
        &[("fn ", C_KEY), ("a_lone_tile_keeps_its_height", C_FN), ("() { assert_eq!(", C_TEXT), ("\"132\"", C_STR), (", h()); }", C_TEXT)],
    ];
    for (i, line) in src.iter().enumerate() {
        let y = 54.0 + i as f32 * 21.0;
        if i == 5 {
            p.fill(Rect::new(168.0, y - 10.5, w - 168.0, 21.0), rgb(0x26282F));
        }
        p.text_right(Face::Mono, 11.5, 206.0, y, &format!("{}", i + 41), C_DIM);
        let mut x = 222.0;
        for (s, c) in line.iter() {
            x += p.text(Face::Mono, 12.0, x, y, s, *c, w - x);
        }
    }
    p.fill(Rect::new(0.0, h - 22.0, w, 22.0), rgb(0x2B5FD9));
    p.text(Face::Ui, 11.0, 12.0, h - 11.0, "main  ·  rust-analyzer", WHITE, 300.0);
    p.text_right(Face::Ui, 11.0, w - 12.0, h - 11.0, "Ln 46, Col 38   UTF-8", WHITE);
}

fn term(p: &mut Painter, w: f32, h: f32, lines: &[(&str, Rgb)]) {
    p.fill(Rect::new(0.0, 0.0, w, h), rgb(0x10131A));
    for (i, (s, c)) in lines.iter().enumerate() {
        p.text(Face::Mono, 12.0, 16.0, 22.0 + i as f32 * 19.0, s, *c, w - 32.0);
    }
}

const T_OK: Rgb = rgb(0x7FD88F);
const T_FG: Rgb = rgb(0xC9D1D9);
const T_DIM: Rgb = rgb(0x7D8590);
const T_ERR: Rgb = rgb(0xFF7B72);

fn terminal(p: &mut Painter, w: f32, h: f32) {
    term(p, w, h, &[
        ("mira@quill ~/src/shelf $ cargo test", T_FG),
        ("   Compiling shelf v0.3.1 (/home/mira/src/shelf)", T_DIM),
        ("    Finished `test` profile in 4.12s", T_DIM),
        ("     Running unittests src/main.rs", T_DIM),
        ("", T_FG),
        ("running 38 tests", T_FG),
        ("test layout::a_lone_tile_keeps_its_height ... ok", T_OK),
        ("test layout::rows_fill_the_width ............ ok", T_OK),
        ("test layout::tall_tiles_are_clamped ......... ok", T_OK),
        ("test rows::groups_by_day .................... ok", T_OK),
        ("test search::matches_title_and_program ...... ok", T_OK),
        ("test thumbs::decodes_two_at_once ............ FAILED", T_ERR),
        ("", T_FG),
        ("failures:", T_FG),
        ("    thumbs::decodes_two_at_once", T_ERR),
        ("", T_FG),
        ("test result: FAILED. 37 passed; 1 failed; finished in 0.84s", T_FG),
        ("", T_FG),
        ("mira@quill ~/src/shelf $ ", T_FG),
    ]);
}

fn terminal_b(p: &mut Painter, w: f32, h: f32) {
    code(p, w, h);
    // A menu open over the editor: what the recording is of.
    let m = Rect::new(250.0, 60.0, 190.0, 168.0);
    p.rbox(Rect::new(m.x + 2.0, m.y + 4.0, m.w, m.h), 6.0, rgb(0x0E0F12));
    p.frame(m, 6.0, rgb(0x2B2D34), rgb(0x3B3E47));
    for (i, s) in ["Rename symbol", "Go to definition", "Find references", "Peek", "Format", "Copy path"].iter().enumerate() {
        let y = m.y + 18.0 + i as f32 * 26.0;
        if i == 2 {
            p.rbox(Rect::new(m.x + 4.0, y - 12.0, m.w - 8.0, 24.0), 4.0, rgb(0x3A3D48));
        }
        p.text(Face::Ui, 12.0, m.x + 14.0, y, s, C_TEXT, 160.0);
    }
}

fn dialog(p: &mut Painter, w: f32, h: f32) {
    p.fill(Rect::new(0.0, 0.0, w, h), rgb(0xF3F3F3));
    p.text(Face::Semibold, 22.0, 24.0, 40.0, "Sound", INK, 300.0);
    p.text(Face::Ui, 12.0, 24.0, 64.0, "System  ›  Sound", SOFT, 300.0);
    let rows = [
        ("Output", "Speakers (Halden DAC)", None),
        ("Volume", "", Some(0.62)),
        ("Mono audio", "Off", None),
        ("Input", "Desk microphone", None),
        ("Input volume", "", Some(0.4)),
        ("Enhance audio", "On", None),
        ("Spatial sound", "Off", None),
    ];
    for (i, (name, value, level)) in rows.iter().enumerate() {
        let r = Rect::new(24.0, 90.0 + i as f32 * 56.0, w - 48.0, 48.0);
        p.frame(r, 6.0, WHITE, rgb(0xE5E5E5));
        p.text(Face::Ui, 13.0, r.x + 16.0, r.cy(), name, INK, 160.0);
        if let Some(l) = level {
            let track = Rect::new(r.right() - 16.0 - 150.0, r.cy() - 2.0, 150.0, 4.0);
            p.rbox(track, 2.0, rgb(0xC8C8C8));
            p.rbox(Rect::new(track.x, track.y, track.w * l, 4.0), 2.0, BLUE);
            dot(p, track.x + track.w * l, r.cy(), 8.0, WHITE);
            dot(p, track.x + track.w * l, r.cy(), 5.0, BLUE);
        } else if *value == "On" || *value == "Off" {
            let on = *value == "On";
            let t = Rect::new(r.right() - 16.0 - 40.0, r.cy() - 10.0, 40.0, 20.0);
            if on {
                p.rbox(t, 10.0, BLUE);
                dot(p, t.right() - 10.0, t.cy(), 6.0, WHITE);
            } else {
                p.frame(t, 10.0, WHITE, rgb(0x8A8A8A));
                dot(p, t.x + 10.0, t.cy(), 5.0, rgb(0x5C5C5C));
            }
            p.text_right(Face::Ui, 12.5, t.x - 10.0, r.cy(), value, INK);
        } else {
            p.text_right(Face::Ui, 12.5, r.right() - 16.0, r.cy(), value, SOFT);
        }
    }
}

fn map(p: &mut Painter, w: f32, h: f32) {
    let land = rgb(0xEAF0E4);
    p.fill(Rect::new(0.0, 0.0, w, h), land);
    // Water: a bay at the lower right, a river into it.
    let water = rgb(0xA9D3F2);
    p.fill_path(
        &Path::new()
            .move_to(w * 0.56, h)
            .curve_to((w * 0.58, h * 0.78), (w * 0.72, h * 0.72), w * 0.80, h * 0.56)
            .curve_to((w * 0.86, h * 0.44), (w * 0.94, h * 0.42), w, h * 0.30)
            .line_to(w, h)
            .close(),
        water,
        1.0,
    );
    p.stroke_path(
        &Path::new().move_to(0.0, h * 0.18).curve_to((w * 0.25, h * 0.30), (w * 0.40, h * 0.62), w * 0.62, h * 0.80),
        9.0,
        water,
        1.0,
    );
    // Parks.
    for r in [Rect::new(60.0, 250.0, 150.0, 110.0), Rect::new(430.0, 40.0, 120.0, 80.0)] {
        p.rbox(r, 14.0, rgb(0xCDE6BE));
    }
    // Blocks.
    for i in 0..9 {
        for j in 0..6 {
            let r = Rect::new(20.0 + i as f32 * 82.0 + (j % 2) as f32 * 8.0, 16.0 + j as f32 * 78.0, 58.0, 54.0);
            if (i * 3 + j * 5) % 4 == 0 {
                continue;
            }
            p.rbox(r, 3.0, mix(land, rgb(0xD9D2C5), 0.55));
        }
    }
    // Roads.
    let road = WHITE;
    for y in [0.14, 0.48, 0.83] {
        p.fill(Rect::new(0.0, h * y, w, 7.0), road);
    }
    for x in [0.12, 0.36, 0.58, 0.81] {
        p.fill(Rect::new(w * x, 0.0, 7.0, h), road);
    }
    p.stroke_path(&Path::new().move_to(0.0, h * 0.95).line_to(w * 0.5, h * 0.3).line_to(w, h * 0.05), 11.0, rgb(0xFBE7A8), 1.0);
    // Water over the roads at the bay.
    p.fill_path(
        &Path::new()
            .move_to(w * 0.60, h)
            .curve_to((w * 0.62, h * 0.82), (w * 0.74, h * 0.76), w * 0.82, h * 0.60)
            .curve_to((w * 0.88, h * 0.48), (w * 0.95, h * 0.46), w, h * 0.36)
            .line_to(w, h)
            .close(),
        water,
        1.0,
    );
    p.text(Face::Ui, 11.0, w * 0.80, h * 0.86, "Alder Bay", rgb(0x4C86B5), 100.0);
    // The route.
    let route = [(w * 0.14, h * 0.86), (w * 0.14, h * 0.50), (w * 0.37, h * 0.50), (w * 0.37, h * 0.16), (w * 0.59, h * 0.16), (w * 0.59, h * 0.44), (w * 0.70, h * 0.56)];
    poly_line(p, &route, 7.0, WHITE);
    poly_line(p, &route, 4.5, BLUE);
    dot(p, route[0].0, route[0].1, 8.0, WHITE);
    dot(p, route[0].0, route[0].1, 5.0, BLUE);
    let (ex, ey) = route[6];
    dot(p, ex, ey - 14.0, 11.0, rgb(0xD93A3A));
    p.polygon(&[(ex - 8.0, ey - 8.0), (ex + 8.0, ey - 8.0), (ex, ey + 3.0)], rgb(0xD93A3A));
    dot(p, ex, ey - 14.0, 4.0, WHITE);
    // The card.
    let c = Rect::new(16.0, 16.0, 232.0, 92.0);
    p.rbox(Rect::new(c.x, c.y + 2.0, c.w, c.h), 8.0, rgb(0xC9CFC4));
    p.rbox(c, 8.0, WHITE);
    p.text(Face::Semibold, 13.5, c.x + 14.0, c.y + 22.0, "Alder Quay", INK, 200.0);
    p.text(Face::Ui, 11.5, c.x + 14.0, c.y + 42.0, "18 min · 6.4 km · light traffic", SOFT, 210.0);
    let go = Rect::new(c.x + 14.0, c.y + 58.0, 64.0, 24.0);
    p.rbox(go, 12.0, BLUE);
    p.text_center(Face::Semibold, 11.5, go, "Start", WHITE);
    p.text(Face::Ui, 11.5, go.right() + 12.0, go.cy(), "Arrive 19:04", SOFT, 120.0);
}

/// Hills at dusk: the wallpaper of the wide capture and the picture of the recording.
fn dusk(p: &mut Painter, r: Rect, sun: f32) {
    let old = p.clip(r);
    p.gradient(Rect::new(r.x, r.y, r.w, r.h * 0.7), 0.0, rgb(0x2B2F5E), rgb(0xE9916B), Along::Y, 1.0);
    p.fill(Rect::new(r.x, r.y + r.h * 0.7 - 1.0, r.w, r.h * 0.3 + 1.0), rgb(0xE9916B));
    let (sx, sy) = (r.x + r.w * sun, r.y + r.h * 0.56);
    dot(p, sx, sy, r.h * 0.20, rgb(0xF3B08A));
    dot(p, sx, sy, r.h * 0.13, rgb(0xFBD7A9));
    dot(p, sx, sy, r.h * 0.085, rgb(0xFFF3D6));
    let ridge = |p: &mut Painter, base: f32, amp: f32, phase: f32, c: Rgb| {
        let mut pts = vec![(r.x, r.bottom())];
        let n = 48;
        for i in 0..=n {
            let t = i as f32 / n as f32;
            let y = base + amp * ((t * 6.3 + phase).sin() * 0.6 + (t * 14.0 + phase * 2.0).sin() * 0.25 + (t * 31.0 + phase).sin() * 0.08);
            pts.push((r.x + r.w * t, r.y + r.h * y));
        }
        pts.push((r.right(), r.bottom()));
        p.polygon(&pts, c);
    };
    ridge(p, 0.60, 0.07, 0.4, rgb(0x8A5A7A));
    ridge(p, 0.70, 0.06, 2.1, rgb(0x5B3F6B));
    ridge(p, 0.80, 0.05, 4.0, rgb(0x3A2B52));
    ridge(p, 0.91, 0.03, 5.5, rgb(0x231C38));
    p.restore(old);
}

fn video(p: &mut Painter, w: f32, h: f32) {
    video_at(p, w, h, 0.63);
}

/// The recording's picture with the sun at `sun` (0 to 1 across): the timeline's frames.
pub fn video_at(p: &mut Painter, w: f32, h: f32, sun: f32) {
    dusk(p, Rect::new(0.0, 0.0, w, h), sun);
    // A harbour: masts and a quay in front.
    let dark = rgb(0x17132A);
    p.fill(Rect::new(0.0, h * 0.9, w, h * 0.1), dark);
    for (x, mh) in [(0.12, 0.34), (0.19, 0.26), (0.31, 0.40), (0.78, 0.30), (0.86, 0.22)] {
        let bx = w * x;
        p.fill(Rect::new(bx, h * (0.9 - mh), 2.5, h * mh), dark);
        p.polygon(&[(bx - 34.0, h * 0.9), (bx + 40.0, h * 0.9), (bx + 28.0, h * 0.9 - 12.0), (bx - 26.0, h * 0.9 - 12.0)], dark);
        p.polygon(&[(bx + 4.0, h * (0.9 - mh) + 6.0), (bx + 4.0, h * 0.9 - 22.0), (bx + 30.0, h * 0.9 - 22.0)], mix(dark, rgb(0xE9916B), 0.18));
    }
}

fn pano(p: &mut Painter, w: f32, h: f32) {
    dusk(p, Rect::new(0.0, 0.0, w, h), 0.5);
    // Two displays' worth of windows.
    let win = |p: &mut Painter, r: Rect, dark: bool| {
        p.rbox(Rect::new(r.x + 2.0, r.y + 5.0, r.w, r.h), 6.0, rgb(0x1A1530));
        p.rbox(r, 6.0, if dark { C_BG } else { WHITE });
        p.fill(Rect::new(r.x + 6.0, r.y + 16.0, r.w - 12.0, 1.0), if dark { rgb(0x33353D) } else { RULE });
        let c = if dark { rgb(0x4A4E59) } else { rgb(0xCDD3DB) };
        let ws: Vec<f32> = (0..8).map(|i| r.w * (0.35 + ((i * 5) % 7) as f32 * 0.07)).collect();
        bars(p, r.x + 12.0, r.y + 28.0, &ws, 14.0, 4.0, c);
    };
    win(p, Rect::new(40.0, 28.0, 330.0, 230.0), true);
    win(p, Rect::new(300.0, 70.0, 250.0, 200.0), false);
    win(p, Rect::new(660.0, 36.0, 300.0, 210.0), false);
    win(p, Rect::new(900.0, 90.0, 250.0, 180.0), true);
    p.fill(Rect::new(0.0, h - 24.0, w, 24.0), rgb(0x1C1A2B));
    for i in 0..6 {
        p.rbox(Rect::new(w / 4.0 - 60.0 + i as f32 * 22.0, h - 19.0, 14.0, 14.0), 3.0, [BLUE, TEAL, C_KEY, C_NUM, WHITE, C_STR][i]);
    }
    p.fill(Rect::new(w / 2.0, 0.0, 1.0, h), rgb(0x1C1A2B));
}

fn tall(p: &mut Painter, w: f32, h: f32) {
    p.fill(Rect::new(0.0, 0.0, w, h), rgb(0xFFFDF8));
    p.text(Face::Ui, 10.5, 28.0, 30.0, "FIELD NOTES", rgb(0xB0552F), 200.0);
    p.text(Face::Semibold, 21.0, 28.0, 62.0, "Notes on slow starts", INK, w - 56.0);
    p.text(Face::Ui, 11.5, 28.0, 88.0, "Mira Okafor · 9 minute read", SOFT, 300.0);
    let para = "A program that takes a second to open is opened less often. We measured ours on six machines and wrote down where the time went, one step at a time, before changing anything.";
    let para2 = "Most of the wait was not ours. Fonts, the first frame and a settings file read twice made up nine tenths of it; the code we had been tuning for a month was the last tenth.";
    let mut y = 112.0;
    let mut k = 0;
    while y < h - 40.0 {
        match k % 4 {
            0 | 2 => {
                y += p.paragraph(Face::Ui, 12.0, 28.0, y, w - 56.0, if k % 4 == 0 { para } else { para2 }, rgb(0x33373D)) + 16.0;
            }
            1 => {
                let r = Rect::new(28.0, y, w - 56.0, 150.0);
                p.rbox(r, 6.0, rgb(0xF4EEE3));
                let vals = [0.9, 0.62, 0.48, 0.3, 0.22, 0.12];
                for (i, v) in vals.iter().enumerate() {
                    let bw = (r.w - 110.0) * v;
                    let by = r.y + 18.0 + i as f32 * 20.0;
                    p.rbox(Rect::new(r.x + 84.0, by, bw, 10.0), 3.0, if i == 0 { rgb(0xB0552F) } else { rgb(0xDDB899) });
                    p.text(Face::Ui, 10.0, r.x + 12.0, by + 5.0, ["Fonts", "First frame", "Settings", "Window", "Library", "Our code"][i], SOFT, 70.0);
                }
                y += 166.0;
            }
            _ => {
                p.text(Face::Semibold, 15.0, 28.0, y + 10.0, ["What we changed", "What we left alone", "What it cost"][(k / 4) % 3], INK, w - 56.0);
                y += 34.0;
            }
        }
        k += 1;
    }
}

fn chat(p: &mut Painter, w: f32, h: f32) {
    p.fill(Rect::new(0.0, 0.0, w, h), rgb(0x17191E));
    p.fill(Rect::new(0.0, 0.0, w, 48.0), rgb(0x1F2228));
    dot(p, 28.0, 24.0, 13.0, rgb(0x3D7A6B));
    p.text(Face::Semibold, 13.0, 50.0, 18.0, "Design review", WHITE, 200.0);
    p.text(Face::Ui, 11.0, 50.0, 34.0, "5 people · 2 here now", T_DIM, 200.0);
    let msgs: [(&str, &str, bool); 7] = [
        ("Ines", "The strip is fine but the toolbar is twenty icons in a row.", false),
        ("", "Agreed. Nothing leads. What do people do most?", true),
        ("Ines", "Find the last capture, mark it up, copy it. That is the whole job.", false),
        ("Tomas", "Then Copy is the one button and the picture gets the room.", false),
        ("", "Trying a dock under the picture, like the overlay has.", true),
        ("Ines", "Send a still when you have one?", false),
        ("", "Tonight.", true),
    ];
    let mut y = 64.0;
    for (who, text, mine) in msgs {
        let bw = (w * 0.68).min(p.measure(Face::Ui, 12.5, text) + 24.0);
        let ph = p.paragraph_height(Face::Ui, 12.5, bw - 24.0, text);
        let bh = ph + 16.0 + if who.is_empty() { 0.0 } else { 16.0 };
        let x = if mine { w - 16.0 - bw } else { 16.0 };
        p.rbox(Rect::new(x, y, bw, bh), 12.0, if mine { rgb(0x2E5BD0) } else { rgb(0x262A32) });
        let mut ty = y + 8.0;
        if !who.is_empty() {
            p.text(Face::Semibold, 11.0, x + 12.0, ty + 7.0, who, rgb(0x7FC8B4), 100.0);
            ty += 16.0;
        }
        p.paragraph(Face::Ui, 12.5, x + 12.0, ty, bw - 24.0, text, if mine { WHITE } else { T_FG });
        y += bh + 10.0;
    }
    let field = Rect::new(16.0, h - 48.0, w - 32.0, 32.0);
    p.rbox(field, 16.0, rgb(0x262A32));
    p.text(Face::Ui, 12.5, field.x + 16.0, field.cy(), "Message", T_DIM, 100.0);
}

fn sheet(p: &mut Painter, w: f32, h: f32) {
    p.fill(Rect::new(0.0, 0.0, w, h), WHITE);
    p.fill(Rect::new(0.0, 0.0, w, 30.0), rgb(0x1F7A4D));
    p.text(Face::Semibold, 12.5, 14.0, 15.0, "Budget 2027.sheet", WHITE, 300.0);
    p.fill(Rect::new(0.0, 30.0, w, 26.0), rgb(0xF3F5F4));
    p.text(Face::Mono, 11.5, 14.0, 43.0, "F7    =SUM(B7:E7)", INK, 300.0);
    let cols = [150.0, 96.0, 96.0, 96.0, 96.0, 110.0];
    let head = ["", "Q1", "Q2", "Q3", "Q4", "Year"];
    let rows = [
        ("Rent", [8400, 8400, 8400, 8400]),
        ("Salaries", [41200, 41200, 43800, 43800]),
        ("Equipment", [3100, 650, 1200, 5400]),
        ("Software", [1280, 1280, 1310, 1310]),
        ("Travel", [900, 2400, 600, 1900]),
        ("Training", [0, 1500, 0, 1500]),
        ("Insurance", [2200, 0, 0, 0]),
        ("Utilities", [1150, 870, 790, 1240]),
        ("Marketing", [3000, 3000, 4500, 6000]),
        ("Other", [420, 380, 510, 460]),
    ];
    let top = 56.0;
    let rh = 26.0;
    let mut x = 36.0;
    p.fill(Rect::new(0.0, top, w, rh), rgb(0xF3F5F4));
    for (i, cw) in cols.iter().enumerate() {
        p.fill(Rect::new(x, top, 1.0, h - top), rgb(0xE1E4E3));
        if i > 0 {
            p.text_right(Face::Semibold, 11.5, x + cw - 10.0, top + rh / 2.0, head[i], SOFT);
        }
        x += cw;
    }
    p.fill(Rect::new(x, top, 1.0, h - top), rgb(0xE1E4E3));
    for (j, (name, v)) in rows.iter().enumerate() {
        let y = top + rh * (j + 1) as f32;
        p.fill(Rect::new(0.0, y, w, 1.0), rgb(0xE1E4E3));
        p.text_center(Face::Ui, 10.5, Rect::new(0.0, y, 36.0, rh), &format!("{}", j + 2), SOFT);
        p.text(Face::Ui, 12.0, 46.0, y + rh / 2.0, name, INK, 130.0);
        let mut x = 36.0 + cols[0];
        let mut sum = 0;
        for (i, n) in v.iter().enumerate() {
            sum += n;
            p.text_right(Face::Ui, 12.0, x + cols[i + 1] - 10.0, y + rh / 2.0, &thousands(*n), INK);
            x += cols[i + 1];
        }
        if j == 5 {
            let cell = Rect::new(x, y, cols[5], rh);
            p.fill(cell, rgb(0xE4F2EA));
            p.frame(cell, 0.0, rgb(0xE4F2EA), rgb(0x1F7A4D));
        }
        p.text_right(Face::Semibold, 12.0, x + cols[5] - 10.0, y + rh / 2.0, &thousands(sum), INK);
    }
}

fn thousands(n: i32) -> String {
    if n >= 1000 { format!("{},{:03}", n / 1000, n % 1000) } else { n.to_string() }
}

fn error(p: &mut Painter, w: f32, h: f32) {
    p.fill(Rect::new(0.0, 0.0, w, h), rgb(0x2B2D34));
    dot(p, 36.0, 40.0, 14.0, rgb(0xE5484D));
    p.fill(Rect::new(34.5, 32.0, 3.0, 10.0), WHITE);
    dot(p, 36.0, 47.0, 1.8, WHITE);
    p.text(Face::Semibold, 14.0, 64.0, 32.0, "Could not save layout.rs", WHITE, w - 80.0);
    p.text(Face::Ui, 12.0, 64.0, 54.0, "The file changed on disk after you opened it.", rgb(0xB7BCC6), w - 80.0);
    let mut x = w - 20.0;
    for (label, primary) in [("Overwrite", false), ("Compare", true)] {
        let bw = p.measure(Face::Ui, 12.5, label) + 28.0;
        let r = Rect::new(x - bw, h - 48.0, bw, 30.0);
        p.frame(r, 5.0, if primary { rgb(0x4C8DFF) } else { rgb(0x3A3D47) }, if primary { rgb(0x4C8DFF) } else { rgb(0x50545F) });
        p.text_center(if primary { Face::Semibold } else { Face::Ui }, 12.5, r, label, WHITE);
        x -= bw + 8.0;
    }
}

fn photo(p: &mut Painter, w: f32, h: f32) {
    p.gradient(Rect::new(0.0, 0.0, w, h * 0.55), 0.0, rgb(0x20305A), rgb(0xF0A070), Along::Y, 1.0);
    // Mountains and their reflection in a lake.
    let peaks = [(0.0, 0.50), (0.12, 0.34), (0.22, 0.44), (0.36, 0.22), (0.50, 0.42), (0.62, 0.30), (0.78, 0.46), (0.90, 0.36), (1.0, 0.48)];
    let mut pts: Vec<(f32, f32)> = peaks.iter().map(|(x, y)| (w * x, h * y)).collect();
    pts.push((w, h * 0.55));
    pts.push((0.0, h * 0.55));
    p.polygon(&pts, rgb(0x2C2A4A));
    p.polygon(&[(w * 0.36, h * 0.22), (w * 0.31, h * 0.30), (w * 0.35, h * 0.29), (w * 0.38, h * 0.33), (w * 0.42, h * 0.30)], rgb(0xF4D9C6));
    p.gradient(Rect::new(0.0, h * 0.55, w, h * 0.45), 0.0, rgb(0xD98E6C), rgb(0x1B2242), Along::Y, 1.0);
    let mut refl: Vec<(f32, f32)> = peaks.iter().map(|(x, y)| (w * x, h * (1.10 - y))).collect();
    refl.push((w, h * 0.55));
    refl.push((0.0, h * 0.55));
    let old = p.clip(Rect::new(0.0, h * 0.55, w, h * 0.45));
    p.polygon(&refl, rgb(0x2A2947));
    for i in 0..9 {
        let y = h * (0.60 + i as f32 * 0.045);
        p.fill_a(Rect::new(w * (0.1 + (i % 3) as f32 * 0.2), y, w * 0.45, 1.5), rgb(0xE9A27C), 0.35);
    }
    p.restore(old);
    // Reeds in front.
    for i in 0..26 {
        let x = w * (0.02 + i as f32 * 0.011) + if i > 12 { w * 0.62 } else { 0.0 };
        let top = h * (0.74 + ((i * 7) % 5) as f32 * 0.03);
        p.stroke_path(&Path::new().move_to(x, h).quad_to(x + 3.0, (top + h) / 2.0, x + 8.0 - (i % 4) as f32 * 4.0, top), 1.6, rgb(0x0F1326), 1.0);
    }
}

fn invoice(p: &mut Painter, w: f32, h: f32) {
    p.fill(Rect::new(0.0, 0.0, w, h), WHITE);
    p.rbox(Rect::new(32.0, 32.0, 28.0, 28.0), 6.0, rgb(0xC8553D));
    p.text(Face::Semibold, 15.0, 70.0, 46.0, "Cinder & Rye", INK, 200.0);
    p.text_right(Face::Semibold, 20.0, w - 32.0, 44.0, "Invoice 2041", INK);
    p.text_right(Face::Ui, 11.5, w - 32.0, 66.0, "Issued 21 December 2026", SOFT);
    p.text(Face::Ui, 11.0, 32.0, 104.0, "BILLED TO", SOFT, 200.0);
    p.text(Face::Ui, 12.5, 32.0, 124.0, "Halden Works", INK, 200.0);
    p.text(Face::Ui, 12.0, 32.0, 142.0, "14 Quarry Row, Alder Quay", SOFT, 240.0);
    p.fill(Rect::new(32.0, 178.0, w - 64.0, 1.0), INK);
    let items = [("Sourdough, large", "40", "220.00"), ("Rye loaf", "25", "112.50"), ("Seeded rolls, dozen", "12", "86.40"), ("Delivery, weekly", "4", "48.00")];
    for (i, (name, q, amt)) in items.iter().enumerate() {
        let y = 202.0 + i as f32 * 34.0;
        p.text(Face::Ui, 12.5, 32.0, y, name, INK, 220.0);
        p.text_right(Face::Ui, 12.5, w - 130.0, y, q, SOFT);
        p.text_right(Face::Ui, 12.5, w - 32.0, y, amt, INK);
        p.fill(Rect::new(32.0, y + 17.0, w - 64.0, 1.0), RULE);
    }
    p.text_right(Face::Ui, 12.5, w - 130.0, 356.0, "Total", SOFT);
    p.text_right(Face::Semibold, 16.0, w - 32.0, 356.0, "€ 466.90", INK);
    p.text(Face::Ui, 11.0, 32.0, 420.0, "PAY TO", SOFT, 200.0);
    p.text(Face::Mono, 12.0, 32.0, 440.0, "NL00 EXMP 0123 4567 89", INK, 300.0);
    p.text(Face::Ui, 11.0, 32.0, 472.0, "QUESTIONS", SOFT, 200.0);
    p.text(Face::Ui, 12.0, 32.0, 491.0, "accounts@cinder-rye.example", INK, 300.0);
    p.text(Face::Ui, 12.0, 32.0, 509.0, "+31 20 555 0142", INK, 300.0);
    qr(p, w - 32.0 - 84.0, 420.0, 84.0);
    p.text(Face::Ui, 11.5, 32.0, h - 40.0, "Thank you. Payment is due within 14 days.", SOFT, w - 64.0);
}

/// A made-up QR code: the three finders and a fixed scatter of modules.
fn qr(p: &mut Painter, x: f32, y: f32, size: f32) {
    let n = 25;
    let m = size / n as f32;
    let finder = |i: usize, j: usize| {
        let near = |a: usize, b: usize| (a < 7 && b < 7) || (a < 7 && b >= n - 7) || (a >= n - 7 && b < 7);
        if !near(i, j) {
            return None;
        }
        let (a, b) = (if i >= n - 7 { i - (n - 7) } else { i }, if j >= n - 7 { j - (n - 7) } else { j });
        let ring = a == 0 || a == 6 || b == 0 || b == 6;
        let core = (2..=4).contains(&a) && (2..=4).contains(&b);
        Some(ring || core)
    };
    for j in 0..n {
        for i in 0..n {
            let on = finder(i, j).unwrap_or_else(|| {
                let quiet = (i == 7 && (j < 8 || j >= n - 8)) || (j == 7 && (i < 8 || i >= n - 8)) || (i < 8 && j == n - 8) || (j < 8 && i == n - 8);
                !quiet && (i * 7 + j * 13 + (i * j) % 5 + (i ^ j)) % 3 != 0
            });
            if on {
                p.fill(Rect::new(x + i as f32 * m, y + j as f32 * m, m + 0.05, m + 0.05), INK);
            }
        }
    }
}

/// Where things are in the invoice capture, in its own 440 by 576: what text mode marks.
pub mod invoice_at {
    pub const SIZE: (f32, f32) = (440.0, 576.0);
    /// The bank number, the e-mail address and the telephone number: x, centre y, width.
    pub const IBAN: (f32, f32, f32) = (32.0, 440.0, 160.0);
    pub const MAIL: (f32, f32, f32) = (32.0, 491.0, 172.0);
    pub const PHONE: (f32, f32, f32) = (32.0, 509.0, 96.0);
    pub const QR: (f32, f32, f32) = (324.0, 420.0, 84.0);
    /// The billed-to lines, selected in the still: x, centre y, width.
    pub const BILLED: [(f32, f32, f32); 2] = [(32.0, 124.0, 84.0), (32.0, 142.0, 152.0)];
}

fn checklist(p: &mut Painter, w: f32, h: f32) {
    p.fill(Rect::new(0.0, 0.0, w, h), rgb(0xFAFBFC));
    p.text(Face::Semibold, 19.0, 32.0, 44.0, "Release checklist", INK, 400.0);
    p.text(Face::Ui, 12.0, 32.0, 68.0, "Shelf 0.4 · 6 of 9 done", SOFT, 400.0);
    p.rbox(Rect::new(32.0, 86.0, w - 64.0, 6.0), 3.0, rgb(0xE3E6EA));
    p.rbox(Rect::new(32.0, 86.0, (w - 64.0) * 0.66, 6.0), 3.0, rgb(0x2E9E5B));
    let items = ["Version and notes", "Windows build signed", "Installer tested on a clean PC", "Update feed points at 0.4", "Screens checked at 150 %", "High contrast pass", "Licence notices", "Tag pushed", "Announce"];
    for (i, s) in items.iter().enumerate() {
        let y = 122.0 + i as f32 * 34.0;
        let done = i < 6;
        let b = Rect::new(32.0, y - 9.0, 18.0, 18.0);
        if done {
            p.rbox(b, 4.0, rgb(0x2E9E5B));
            p.stroke_path(&Path::new().move_to(b.x + 4.5, b.cy()).line_to(b.x + 7.8, b.cy() + 3.2).line_to(b.x + 13.5, b.cy() - 3.5), 1.8, WHITE, 1.0);
        } else {
            p.frame(b, 4.0, WHITE, rgb(0xB8BEC6));
        }
        p.text(Face::Ui, 13.0, 62.0, y, s, if done { SOFT } else { INK }, w - 200.0);
        p.text_right(Face::Ui, 11.5, w - 32.0, y, ["Mira", "Tomas", "Ines"][i % 3], SOFT);
    }
    let _ = (BLACK, h);
}
