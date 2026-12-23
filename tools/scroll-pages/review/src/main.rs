//! r3 DIR [-m modes] [-s none,hover,lag] [-x] [-k kinds] [-r A-B] [-j N] [-l] [-i] [-t] [-v]
//! -x: scroll bar, sticky section heads, a floating button after 200 rows. lag: the shade stays on
//! its row while the page moves and goes to the row under the pointer once it rests.
use mdcap_model::join::{Joiner, Limits, Step};
use std::{collections::BTreeMap, sync::{Mutex, atomic::{AtomicUsize, Ordering::Relaxed}}};
thread_local! { static LAST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; static UP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; static TICK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
struct Dice(u64);
impl Dice {
    fn next(&mut self) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0.wrapping_mul(0x2545F4914F6CDD1D) >> 11 }
    fn to(&mut self, n: usize) -> usize { (self.next() % n.max(1) as u64) as usize }
}
struct Page { w: usize, h: usize, rows: usize, head: usize, side: usize, foot: usize, dark: bool, paper: u8, boxes: Vec<[usize; 4]>, heads: Vec<[usize; 2]>, photos: Vec<[usize; 4]>, page: Vec<u8>, bars: Vec<u8> }
fn load(path: &str) -> Page {
    let d = std::fs::read(path).unwrap();
    let mut at = 0;
    let mut line = || { let e = at + d[at..].iter().position(|&b| b == b'\n').unwrap(); let v: Vec<usize> = std::str::from_utf8(&d[at..e]).unwrap().split(' ').map(|v| v.parse().unwrap()).collect(); at = e + 1; v };
    let n = line();
    let boxes = (0..n[8]).map(|_| line().try_into().unwrap()).collect();
    let heads = (0..n[9]).map(|_| line().try_into().unwrap()).collect();
    let photos = (0..n[10]).map(|_| line().try_into().unwrap()).collect();
    let _ = line;
    let (w, h, rows) = (n[0], n[1], n[2]);
    Page { w, h, rows, head: n[3], side: n[4], foot: n[5], dark: n[6] == 1, paper: n[7] as u8, boxes, heads, photos, page: d[at..at + w * rows].to_vec(), bars: d[at + w * rows..].to_vec() }
}
#[derive(Clone, Copy)]
struct Hover { x: usize, y: usize, level: i32, style: usize, page_y: Option<usize> }
impl Page {
    fn body(&self) -> usize { self.h - self.head - self.foot }
    fn view(&self, top: usize, hover: Option<Hover>, extras: bool) -> Vec<u32> {
        let mut v = self.bars.clone();
        let b = self.body();
        for y in 0..b {
            let (a, p) = ((y + self.head) * self.w, (y + top) * self.w);
            v[a + self.side..a + self.w].copy_from_slice(&self.page[p + self.side..p + self.w]);
        }
        if let Some(o) = hover {
            let py = o.page_y.unwrap_or(o.y + top);
            if let Some(&[x, y, w, h]) = self.boxes.iter().find(|b| (b[0]..b[0] + b[2]).contains(&o.x) && (b[1]..b[1] + b[3]).contains(&py)) {
                let over: Vec<_> = self.photos.iter().filter(|p| p[0] < x + w && p[0] + p[2] > x && p[1] < y + h && p[1] + p[3] > y).collect();
                for row in y.max(top)..(y + h).min(top + b) { for c in x..(x + w).min(self.w) {
                    if over.iter().any(|p| (p[0]..p[0] + p[2]).contains(&c) && (p[1]..p[1] + p[3]).contains(&row)) { continue; }
                    let p = &mut v[(row - top + self.head) * self.w + c];
                    let q = i32::from(*p);
                    let edge = row == y || row + 1 == y + h || c == x || c + 1 == x + w;
                    *p = if o.style == 1 && c < x + 4 || o.style == 2 && edge { 125 } else if self.dark { q + o.level * (255 - q) / 225 } else { q - o.level * q / 250 }.clamp(0, 255) as u8;
                } }
            }
        }
        if extras {
            let ex = std::env::var("EX").unwrap_or("shb".into());
            if ex.contains('h') && let Some(&[y, h]) = self.heads.iter().rev().find(|s| s[0] <= top) {
                let next = self.heads.iter().map(|s| s[0]).find(|&n| n > top).unwrap_or(usize::MAX);
                let up = (h).saturating_sub(next - top);
                for r in up..h { let a = (r - up + self.head) * self.w; v[a + self.side..a + self.w].copy_from_slice(&self.page[(y + r) * self.w + self.side..(y + r + 1) * self.w]); }
            }
            let (th, ty) = ((b * b / self.rows).max(20), b * top / self.rows);
            let was = LAST.with(|l| l.replace(top));
            let up = UP.with(|u| { if top != was { u.set(top < was); } u.get() });
            let bar = if ex.contains('c') && top > 150 { 44 } else if ex.contains('u') && (up || top < 56) { 56 } else { 0 };
            for y in 0..bar { for x in self.side..self.w { let q = &mut v[(y + self.head) * self.w + x]; let src = self.page[(y + 20) * self.w + x]; *q = if y + 1 == bar { 128 } else if x < self.side + 200 { src } else if self.dark { 60 } else { 235 }; } }
            if ex.contains('v') { let n = TICK.with(|t| { t.set(t.get() + 1); t.get() }); let (x0, y0) = (self.side + 40, 500); if self.w - self.side > 300 { for y in 0..130 { for x in 0..220 { let py = y0 + y; if py >= top && py < top + b { v[(py - top + self.head) * self.w + x0 + x] = { let mut z = ((x / 20) as u64 + 1).wrapping_mul(0x9E3779B97F4A7C15) ^ ((y / 13) as u64 + 7).wrapping_mul(0xC2B2AE3D27D4EB4F) ^ (n as u64).wrapping_mul(0x165667B19E3779F9); z ^= z >> 29; z = z.wrapping_mul(0xBF58476D1CE4E5B9); (z >> 40) as u8 }; } } } } }
            if ex.contains('s') { for y in 0..b { for x in self.w - 14..self.w { v[(y + self.head) * self.w + x] = if y >= ty && y < ty + th && x > self.w - 11 && x < self.w - 3 { 130 } else { self.paper.wrapping_add(if self.dark { 8 } else { 248 }) } } } }
            if (ex.contains('b') || ex.contains('B')) && (top > 200 || ex.contains('B')) && self.w > 300 { let q = std::env::var("BTN").map_or(36, |v| v.parse().unwrap()) as i32; let inset = std::env::var("INSET").map_or(34, |v| v.parse::<usize>().unwrap());
                for y in 0..q { for x in 0..q { let (dx, dy) = (x - q / 2, y - q / 2); if dx * dx + dy * dy < q * q / 4 - 2 { v[(self.h - self.foot - 20 - q as usize + y as usize) * self.w + self.w - inset - q as usize + x as usize] = if dx.abs() == dy && dy < q / 4 { 255 } else { 90 } } } } }
        }
        v.into_iter().map(|p| u32::from(p) * 0x010101).collect()
    }
}
#[derive(Default, Clone)]
struct Out { runs: usize, wrong: usize, silent: usize, words: usize, complete: usize, rowsbad: usize, up: usize, trouble: usize, pictures: usize, notes: Vec<String>, times: Vec<f64> }
fn run(p: &Page, seed: u64, mode: &str, shade: &str, extras: bool, dump: Option<usize>) -> Out {
    let mut d = Dice(seed * 7919 + 13 + mode.bytes().map(u64::from).sum::<u64>() * 104729 + extras as u64 * 77);
    for _ in 0..5 { d.next(); }
    LAST.set(0); UP.set(false); TICK.set(0);
    let body = p.body();
    let last = p.rows - body;
    let mut hv = (shade != "none").then(|| Hover { x: p.side + 20 + d.to(p.w - p.side - 60), y: d.to(body), level: 5 + d.to(36) as i32, style: [0, 0, 1, 2][d.to(4)], page_y: None });
    if let Some(h) = &mut hv { if let Ok(v) = std::env::var("LEVEL") { h.level = v.parse().unwrap(); } if let Ok(v) = std::env::var("STYLE") { h.style = v.parse().unwrap(); } }
    let lag = shade == "lag";
    let mut j = Joiner::new(p.w, p.h, Limits::PRODUCT).unwrap();
    let mut o = Out { runs: 1, ..Out::default() };
    let mut store: Vec<u32> = Vec::new();
    let (mut top, mut deep) = (0usize, 0usize);
    let mut step = j.push(&p.view(0, hv, extras));
    let rowh = p.boxes.first().map_or(p.w.min(37), |b| b[3]);
    let notch = [100, 120, 90, 57][d.to(4)];
    let mut show = |top: usize, rest: bool, deep: &mut usize, step: &mut Step, o: &mut Out| -> bool {
        if lag && let Some(h) = &mut hv { if rest || h.page_y.is_none() { h.page_y = Some(h.y + top); } }
        let before = j.rows();
        let pic = p.view(top, hv, extras);
        let c = cpu();
        *step = j.push(&pic);
        o.times.push(cpu() - c);
        o.pictures += 1;
        if dump.is_some() { eprintln!("top {top} deep {deep} {step:?} place {}", j.place()); }
        let mut good = true;
        match *step {
            Step::Joined(n) => { if before + n != top + p.h { o.wrong = 1; good = false; o.notes.push(format!("JOIN deep {deep} top {top} joined {n} want {}", top as i64 - *deep as i64)); } *deep = top; }
            Step::Still | Step::Back if top > *deep => { o.words += 1; if o.notes.len() < 3 { o.notes.push(format!("{step:?} deep {deep} top {top}")); } }
            Step::Lost | Step::Unsure => o.trouble += 1,
            _ => {}
        }
        store.extend_from_slice(j.settled());
        j.took_settled();
        if dump == Some(top) || !good && dump.is_some() { let mut t = store.clone(); t.extend_from_slice(j.rest()); pgm("joined", p.w, &t); pgm("now", p.w, &pic); }
        good
    };
    for _ in 0..std::env::var("REST").map_or(0, |v| v.parse().unwrap()) { if !show(0, true, &mut deep, &mut step, &mut o) { return o; } }
    let (mut far, mut turns, mut fresh) = (0, 0, (0, 0));
    while (far < last || deep < last) && turns < 60 + 4 * last / 100 {
        turns += 1;
        if deep > fresh.0 { fresh = (deep, turns); }
        if turns > fresh.1 + 16 { break; }
        let trouble = matches!(step, Step::Lost | Step::Unsure);
        if trouble && o.up % 8 != 7 {
            o.up += 1;
            let to = top.saturating_sub(notch * (1 + d.to(2)));
            let (from, parts) = (top, if mode == "notch" { 1 } else { 4 });
            for k in 1..=parts { top = from - (from - to) * k / parts; if !show(top, k == parts, &mut deep, &mut step, &mut o) { return o; } }
            if !show(top, true, &mut deep, &mut step, &mut o) { return o; }
            continue;
        }
        if trouble { o.up += 1; }
        let (by, smooth) = match mode {
            "wheel" => (notch * (1 + d.to(3)), true),
            "auto" => (notch, d.to(2) == 0),
            "notch" => (if rowh < 80 && d.to(4) > 0 { rowh * 3 } else { notch }, false),
            "page" => (match d.to(3) { 0 => body * 9 / 10, 1 => (body / rowh).max(2) * rowh - rowh, _ => body - 40.min(body / 8) }, d.to(2) == 0),
            "jump" => match d.to(5) { 0 => (body + d.to(2 * body), false), 1 => (rowh * (1 + d.to(2 * body / rowh)), false), 2 => (body * 7 / 8, false), _ => (notch * (1 + d.to(3)), d.to(2) == 0) },
            _ => (body * (1 + d.to(150)) / 100, true),
        };
        let to = (top + by).min(last);
        far = far.max(to);
        let parts = if smooth { 3 + d.to(4) } else { 1 };
        let from = top;
        for k in 1..=parts {
            let e = k as f64 / parts as f64;
            let e = if mode == "drag" { e } else { 1.0 - (1.0 - e).powi(2 + (seed % 2) as i32) };
            let at = from + ((to - from) as f64 * e).round() as usize;
            if at == top && k < parts { continue; }
            top = at;
            if !show(top, k == parts && !smooth, &mut deep, &mut step, &mut o) { return o; }
        }
        for _ in 0..d.to(3) + usize::from(mode == "auto") + std::env::var("PAUSE").map_or(0, |v| v.parse().unwrap()) { if !show(top, true, &mut deep, &mut step, &mut o) { return o; } }
    }
    if deep < last && !matches!(step, Step::Lost | Step::Unsure) || deep < last && top > deep { let _ = show(top, true, &mut deep, &mut step, &mut o); }
    o.complete = usize::from(deep == last);
    if top > deep && !matches!(step, Step::Lost | Step::Unsure) { o.silent = 1; o.notes.push(format!("SILENT end {step:?} deep {deep} of {last}")); }
    store.extend_from_slice(j.rest());
    if shade == "none" && !extras && o.wrong == 0 {
        let bad = (p.head..j.rows() - p.foot).filter(|&y| (p.side..p.w).any(|x| store[y * p.w + x] as u8 != p.page[(y - p.head) * p.w + x])).count();
        if bad > 0 { o.rowsbad = 1; o.notes.push(format!("{bad} rows differ")); }
    }
    o
}
fn cpu() -> f64 { std::fs::read_to_string("/proc/thread-self/schedstat").unwrap().split(' ').next().unwrap().parse::<f64>().unwrap() / 1e6 }
fn pgm(name: &str, w: usize, v: &[u32]) { let mut o = format!("P5 {w} {} 255\n", v.len() / w).into_bytes(); o.extend(v.iter().map(|&p| p as u8)); std::fs::write(format!("{name}.pgm"), o).unwrap(); }
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let get = |k: &str| a.iter().position(|v| v == k).map(|i| a[i + 1].clone());
    let has = |k: &str| a.iter().any(|v| v == k);
    let list = |k: &str, d: &str| get(k).unwrap_or(d.into()).split(',').map(String::from).collect::<Vec<_>>();
    let (modes, shades) = (list("-m", "wheel,notch,auto,page,jump,drag"), list("-s", "none,hover"));
    let kinds = list("-k", "explorer,counting,thumbs,webtable,servers,settings,chat,code,diff,article,terminal,mail,feed,json,lessons,comments,todo,japanese,products,faq");
    let (from, to) = get("-r").map_or((0, 1000), |r| { let (a, b) = r.split_once('-').unwrap(); (a.parse().unwrap(), b.parse().unwrap()) });
    let work: Vec<(String, u64, String)> = (from..to).flat_map(|s| kinds.iter().map(move |k| (k.clone(), s))).map(|(k, s)| { let f = format!("{}/{k}-{s}.pg", a[1]); (k, s, f) }).filter(|w| std::path::Path::new(&w.2).exists()).collect();
    let next = AtomicUsize::new(0);
    let all: Mutex<BTreeMap<(String, String, String), Out>> = Mutex::default();
    std::thread::scope(|s| for _ in 0..get("-j").map_or(4, |j| j.parse().unwrap()) { s.spawn(|| while let Some((k, seed, f)) = work.get(next.fetch_add(1, Relaxed)) {
        let p = load(f);
        for shade in &shades { for mode in &modes {
            let r = std::panic::catch_unwind(|| run(&p, *seed, mode, shade, has("-x"), has("-v").then(|| get("-v").and_then(|v| v.parse().ok()).unwrap_or(usize::MAX))));
            let Ok(o) = r else { println!("PANIC {k}-{seed} {mode} {shade}"); continue };
            if has("-t") { let mut t = o.times.clone(); t.sort_by(f64::total_cmp); println!("{k}-{seed} {mode} {shade} {}x{}: median {:.1} p95 {:.1} worst {:.1} ms of {}, complete {}", p.w, p.h, t[t.len() / 2], t[t.len() * 95 / 100], t[t.len() - 1], t.len(), o.complete); }
            if has("-l") && (o.wrong + o.words + o.silent + o.rowsbad > 0 || has("-i") && o.complete == 0) { println!("{k}-{seed} {mode} {shade} {}x{} head {} side {} foot {} complete {} trouble {}/{}: {:?}", p.w, p.h, p.head, p.side, p.foot, o.complete, o.trouble, o.pictures, o.notes); }
            let mut all = all.lock().unwrap();
            let t = all.entry((shade.clone(), mode.clone(), k.clone())).or_default();
            t.runs += 1; t.wrong += o.wrong; t.silent += o.silent; t.words += usize::from(o.words > 0); t.complete += o.complete; t.rowsbad += o.rowsbad;
        } }
    }); });
    let all = all.into_inner().unwrap();
    println!("complete/runs, W wrong join, F runs with a false word, S silent end, R rows differ");
    let show = |o: &Out| { let mut s = format!("{}/{}", o.complete, o.runs); for (n, l) in [(o.wrong, 'W'), (o.words, 'F'), (o.silent, 'S'), (o.rowsbad, 'R')] { if n > 0 { s += &format!(" {l}{n}"); } } s };
    for shade in &shades {
        print!("{shade:10}"); for m in &modes { print!("{m:>15}"); } println!();
        let mut sums = vec![Out::default(); modes.len()];
        for k in &kinds { print!("{k:10}"); for (i, m) in modes.iter().enumerate() { let Some(o) = all.get(&(shade.clone(), m.clone(), k.clone())) else { continue }; print!("{:>15}", show(o)); let t = &mut sums[i]; t.runs += o.runs; t.wrong += o.wrong; t.silent += o.silent; t.words += o.words; t.complete += o.complete; t.rowsbad += o.rowsbad; } println!(); }
        print!("{:10}", "ALL"); for t in &sums { print!("{:>15}", show(t)); } println!();
    }
}
