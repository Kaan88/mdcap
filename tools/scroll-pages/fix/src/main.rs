//! Scrolls the pages that pages.py drew and checks what the joiner says of every picture.
//! gen DIR [-m MODE] [-s SHADE] [-k KIND] [-r FROM-TO] [-j N] [-l] [-v]
//!   MODE wheel (smooth) | notch (instant, whole rows) | page | jump | drag; SHADE none | hover
//!   -l lists the runs with something wrong, -v follows every picture (use with one run)
use mdcap_model::join::{Joiner, Limits, Step};
use std::{collections::BTreeMap, io::BufRead, sync::{Mutex, atomic::{AtomicUsize, Ordering::Relaxed}}};
struct Dice(u64);
impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize { (self.next() % n.max(1) as u64) as usize }
}
struct Page { w: usize, h: usize, rows: usize, head: usize, side: usize, foot: usize, dark: bool, boxes: Vec<[usize; 4]>, page: Vec<u8>, bars: Vec<u8> }
fn load(path: &str) -> Page {
    let data = std::fs::read(path).unwrap();
    let mut r = &data[..];
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    let n: Vec<usize> = line.split_whitespace().map(|v| v.parse().unwrap()).collect();
    let boxes = (0..n[7]).map(|_| { line.clear(); r.read_line(&mut line).unwrap(); let v: Vec<usize> = line.split_whitespace().map(|v| v.parse().unwrap()).collect(); [v[0], v[1], v[2], v[3]] }).collect();
    Page { w: n[0], h: n[1], rows: n[2], head: n[3], side: n[4], foot: n[5], dark: n[6] == 1, boxes, page: r[..n[0] * n[2]].to_vec(), bars: r[n[0] * n[2]..].to_vec() }
}
#[derive(Clone, Copy)]
struct Hover { x: usize, y: usize, level: i32, style: usize }
impl Page {
    fn body(&self) -> usize { self.h - self.head - self.foot }
    fn view(&self, top: usize, hover: Option<Hover>) -> Vec<u32> {
        let mut v = self.bars.clone();
        for y in 0..self.body() {
            let (a, b) = ((y + self.head) * self.w, (y + top) * self.w);
            v[a + self.side..a + self.w].copy_from_slice(&self.page[b + self.side..b + self.w]);
        }
        if let Some(o) = hover {
            let py = o.y + top;
            if let Some(&[x, y, w, h]) = self.boxes.iter().find(|b| (b[0]..b[0] + b[2]).contains(&o.x) && (b[1]..b[1] + b[3]).contains(&py)) {
                for row in y.max(top)..(y + h).min(top + self.body()) {
                    for c in x..(x + w).min(self.w) {
                        let p = &mut v[(row - top + self.head) * self.w + c];
                        let q = i32::from(*p);
                        let edge = row == y || row + 1 == y + h || c == x || c + 1 == x + w;
                        *p = if o.style == 1 && c < x + 3 || o.style == 2 && edge { 110 }
                            else if self.dark { q + o.level * (255 - q) / 225 } else { q - o.level * q / 250 }.clamp(0, 255) as u8;
                    }
                }
            }
        }
        v.into_iter().map(|p| u32::from(p) * 0x010101).collect()
    }
}
#[derive(Default, Clone)]
struct Out { runs: usize, wrong: usize, silent: usize, words: usize, complete: usize, rowsbad: usize, up: usize, trouble: usize, pictures: usize, notes: Vec<String>, times: Vec<f64> }
const KINDS: [&str; 12] = ["table", "files", "settings", "chat", "code", "log", "article", "mail", "cards", "icons", "alike", "sheet"];
fn run(p: &Page, seed: u64, mode: &str, shade: bool, verbose: bool) -> Out {
    let mut d = Dice(seed * 31 + mode.len() as u64 * 7 + mode.as_bytes()[0] as u64);
    let body = p.body();
    let hover = shade.then(|| Hover { x: p.side + 20 + d.below(p.w - p.side - 60), y: d.below(body), level: 5 + d.below(36) as i32, style: [0, 0, 1, 2][d.below(4)] });
    let last = p.rows - body;
    let mut j = Joiner::new(p.w, p.h, Limits::PRODUCT).unwrap();
    let mut o = Out { runs: 1, ..Out::default() };
    let mut store = Vec::new();
    let (mut top, mut deep) = (0usize, 0usize);
    let mut step = j.push(&p.view(0, hover));
    let rowh = p.boxes.first().map_or(40, |b| b[3]);
    let notch = [100, 120][d.below(2)];
    // One picture. Answers false when the page is wrong and the run is over.
    let mut show = |top: usize, deep: &mut usize, step: &mut Step, o: &mut Out| -> bool {
        let before = j.rows();
        if verbose { unsafe { std::env::set_var("TRUTH", top.to_string()) } }
        let picture = p.view(top, hover);
        let clock = cpu();
        *step = j.push(&picture);
        o.times.push(cpu() - clock);
        o.pictures += 1;
        if verbose { eprintln!("top {top} deep {deep} {step:?} place {}", j.place()); }
        if verbose && std::env::var("AT").is_ok_and(|a| a.parse() == Ok(top)) {
            dump("now", p.w, &p.view(top, hover));
            let mut t = store.clone(); t.extend_from_slice(j.rest()); dump("joined", p.w, &t);
            eprintln!("hover {:?}", hover.map(|h| (h.x, h.y, h.level, h.style)));
        }
        let mut good = true;
        match *step {
            Step::Joined(n) => {
                if before + n != top + p.h { o.wrong = 1; good = false; o.notes.push(format!("JOIN deep {deep} top {top} joined {n} want {}", top as i64 - *deep as i64)); }
                *deep = top;
            }
            Step::Still | Step::Back if top > *deep => { o.words += 1; if o.notes.len() < 3 { o.notes.push(format!("{step:?} deep {deep} top {top}")); } }
            Step::Lost | Step::Unsure => o.trouble += 1,
            _ => {}
        }
        store.extend_from_slice(j.settled());
        j.took_settled();
        if !good && verbose {
            let mut t = store.clone(); t.extend_from_slice(j.rest());
            dump("joined", p.w, &t); dump("now", p.w, &p.view(top, hover));
        }
        good
    };
    let mut far = 0;
    let mut turns = 0;
    let most = 40 + 3 * last / 100;
    let mut fresh = (0, 0);
    while (far < last || deep < last) && turns < most {
        turns += 1;
        if deep > fresh.0 { fresh = (deep, turns); }
        // Stuck: a user would have given up.
        if turns > fresh.1 + 16 { break; }
        let trouble = matches!(step, Step::Lost | Step::Unsure);
        // The bar says to go back up a little. After a few tries the user goes on.
        if trouble && o.up % 8 != 7 {
            o.up += 1;
            let to = top.saturating_sub(notch * (1 + d.below(2)));
            let parts = if mode == "notch" { 1 } else { 4 };
            let from = top;
            for k in 1..=parts { top = from - (from - to) * k / parts; if !show(top, &mut deep, &mut step, &mut o) { return o; } }
            continue;
        }
        if trouble { o.up += 1; }
        let (by, smooth) = match mode {
            "wheel" => (notch * (1 + d.below(3)), true),
            "notch" => (if d.below(4) > 0 { rowh * (120 / rowh).clamp(1, 3) } else { notch }, false),
            "page" => { let k = match d.below(3) { 0 => body * 7 / 8, 1 => (body / rowh).max(2) * rowh - rowh, _ => body - 40.min(body / 8) }; (k, d.below(2) == 0) }
            "jump" => match d.below(5) { 0 => (body + d.below(2 * body), false), 1 => (rowh * (1 + d.below(2 * body / rowh)), false), 2 => (body * 7 / 8, false), _ => (notch * (1 + d.below(3)), d.below(2) == 0) },
            _ => (body * (1 + d.below(180)) / 100, true),
        };
        let to = (top + by).min(last);
        far = far.max(to);
        let parts = if smooth { 4 + d.below(3) } else { 1 };
        let from = top;
        for k in 1..=parts {
            // Fast at first, then slower.
            let e = if mode == "drag" { k as f64 / parts as f64 } else { 1.0 - (1.0 - k as f64 / parts as f64).powi(2) };
            let at = from + ((to - from) as f64 * e).round() as usize;
            if at == top && k < parts { continue; }
            top = at;
            if !show(top, &mut deep, &mut step, &mut o) { return o; }
        }
        for _ in 0..d.below(3) { if !show(top, &mut deep, &mut step, &mut o) { return o; } }
    }
    o.complete = usize::from(deep == last);
    if top > deep && !matches!(step, Step::Lost | Step::Unsure) { o.silent = 1; o.notes.push(format!("SILENT end {step:?} deep {deep} of {last}")); }
    store.extend_from_slice(j.rest());
    if !shade {
        let bad = (p.head..j.rows() - p.foot).filter(|&y| (p.side..p.w).any(|x| store[y * p.w + x] as u8 != p.page[(y - p.head) * p.w + x])).count();
        if bad > 0 { o.rowsbad = 1; o.notes.push(format!("{bad} rows differ")); }
    }
    o
}
fn cpu() -> f64 { let s = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap(); s.split(' ').next().unwrap().parse::<f64>().unwrap() / 1e6 }
fn dump(name: &str, w: usize, v: &[u32]) {
    let mut o = format!("P5 {w} {} 255\n", v.len() / w).into_bytes();
    o.extend(v.iter().map(|&p| p as u8));
    std::fs::write(format!("{name}.pgm"), o).unwrap();
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let get = |k: &str| a.iter().position(|v| v == k).map(|i| a[i + 1].clone());
    let has = |k: &str| a.iter().any(|v| v == k);
    let modes = get("-m").map_or(vec!["wheel".into(), "notch".into(), "page".into(), "jump".into(), "drag".into()], |m| m.split(',').map(String::from).collect::<Vec<_>>());
    let shades = match get("-s").as_deref() { Some("none") => vec![false], Some("hover") => vec![true], _ => vec![false, true] };
    let kinds = get("-k").map_or(KINDS.map(String::from).to_vec(), |k| k.split(',').map(String::from).collect());
    let (from, to) = get("-r").map_or((0, 1000), |r| { let (a, b) = r.split_once('-').unwrap(); (a.parse().unwrap(), b.parse().unwrap()) });
    let large = get("-b").map_or(u64::MAX, |v| v.parse::<u64>().unwrap() << 20);
    let work: Vec<(String, u64, String)> = kinds.iter().flat_map(|k| (from..to).map(move |s| (k.clone(), s))).map(|(k, s)| { let f = format!("{}/{k}-{s}.pg", a[1]); (k, s, f) }).filter(|w| std::fs::metadata(&w.2).is_ok_and(|m| m.len() <= large)).collect();
    let next = AtomicUsize::new(0);
    let all: Mutex<BTreeMap<(bool, String, String), Out>> = Mutex::default();
    let threads = get("-j").map_or(4, |j| j.parse().unwrap());
    std::thread::scope(|s| for _ in 0..threads { s.spawn(|| while let Some((k, seed, f)) = work.get(next.fetch_add(1, Relaxed)) {
        let p = load(f);
        for shade in &shades { for mode in &modes {
            let o = run(&p, *seed, mode, *shade, has("-v"));
            if has("-t") { let mut t = o.times.clone(); t.sort_by(f64::total_cmp); println!("{k}-{seed} {mode} {}x{}: {} pictures, median {:.1} p95 {:.1} worst {:.1} ms, complete {}", p.w, p.h, t.len(), t[t.len() / 2], t[t.len() * 95 / 100], t[t.len() - 1], o.complete); }
            let mut all = all.lock().unwrap();
            if has("-l") && (o.wrong + o.words + o.silent + o.rowsbad > 0 || has("-i") && o.complete == 0) {
                println!("{k}-{seed} {mode} {} {}x{} head {} side {} foot {} complete {} trouble {}/{}: {:?}", if *shade { "hover" } else { "none" }, p.w, p.h, p.head, p.side, p.foot, o.complete, o.trouble, o.pictures, o.notes);
            }
            let t = all.entry((*shade, mode.clone(), k.clone())).or_default();
            t.runs += o.runs; t.wrong += o.wrong; t.silent += o.silent; t.words += usize::from(o.words > 0); t.complete += o.complete; t.rowsbad += o.rowsbad; t.up += o.up; t.trouble += o.trouble; t.pictures += o.pictures;
        } }
    }); });
    println!("complete/runs, W wrong join, F runs with a false word, S silent end, R rows differ");
    let all = all.into_inner().unwrap();
    let show = |o: &Out| { let mut s = format!("{}/{}", o.complete, o.runs); for (n, l) in [(o.wrong, 'W'), (o.words, 'F'), (o.silent, 'S'), (o.rowsbad, 'R')] { if n > 0 { s += &format!(" {l}{n}"); } } s };
    let mut sums = BTreeMap::<(bool, bool), Out>::new();
    for shade in &shades {
        print!("{:10}", if *shade { "HOVER" } else { "PLAIN" });
        for m in &modes { print!("{m:>18}"); }
        println!();
        for k in &kinds {
            print!("{k:10}");
            for m in &modes {
                let Some(o) = all.get(&(*shade, m.clone(), k.clone())) else { continue };
                print!("{:>18}", show(o));
                let every = KINDS.iter().position(|n| n == k).unwrap() < 8;
                let t = sums.entry((every, m == "wheel" || m == "notch")).or_default();
                t.runs += o.runs; t.wrong += o.wrong; t.silent += o.silent; t.words += o.words; t.complete += o.complete; t.rowsbad += o.rowsbad;
            }
            println!();
        }
    }
    for ((every, wheel), o) in sums { println!("{} {}: {} ({:.1} %)", if every { "everyday" } else { "hard    " }, if wheel { "wheel" } else { "other" }, show(&o), o.complete as f64 * 100.0 / o.runs as f64); }
}
