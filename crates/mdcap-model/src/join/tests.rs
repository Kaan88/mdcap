use super::*;

/// A small generator with a seed, so a failure can be run again.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

const PAPER: u32 = 0x00f8_f8f6;
const INK: u32 = 0x0020_2428;

/// A page: rows of XRGB words.
#[derive(Clone)]
struct Page {
    width: usize,
    pixels: Vec<u32>,
}

impl Page {
    fn blank(width: usize, rows: usize) -> Self {
        Self {
            width,
            pixels: vec![PAPER; width * rows],
        }
    }

    fn rows(&self) -> usize {
        self.pixels.len() / self.width
    }

    fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, colour: u32) {
        for row in y..(y + h).min(self.rows()) {
            for column in x..(x + w).min(self.width) {
                self.pixels[row * self.width + column] = colour;
            }
        }
    }

    /// One word: letters of seven by ten pixels, each its own pattern of strokes.
    fn word(&mut self, dice: &mut Dice, x: usize, y: usize, letters: usize) {
        for letter in 0..letters {
            let shape = dice.next();
            self.letter(shape, x + letter * 9, y);
        }
    }

    fn letter(&mut self, shape: u64, x: usize, y: usize) {
        for stroke in 0..4 {
            let bits = shape >> (stroke * 12);
            let (a, b) = ((bits & 7) as usize % 6, (bits >> 3 & 7) as usize);
            if bits >> 6 & 1 == 0 {
                self.fill(x + a, y, 2, 10, INK);
            } else {
                self.fill(x, y + b, 7, 2, INK);
            }
        }
    }

    /// Lines of text with ragged ends, headings, gaps and a picture here and there.
    fn article(dice: &mut Dice, width: usize, rows: usize) -> Self {
        let mut page = Self::blank(width, rows);
        let mut y = 12;
        while y + 20 < rows {
            match dice.below(12) {
                0 => y += 30,
                1 => {
                    let (w, h) = (width / 2, 40 + dice.below(60));
                    for row in (0..h).step_by(5) {
                        for column in (0..w).step_by(7) {
                            let v = dice.below(256) as u32;
                            page.fill(16 + column, y + row, 7, 5, v << 16 | v << 8 | 0x60);
                        }
                    }
                    y += h + 12;
                }
                _ => {
                    let mut x = 16;
                    while x < width - 90 {
                        let letters = 2 + dice.below(6);
                        page.word(dice, x, y, letters);
                        x += letters * 9 + 8;
                    }
                    y += 18;
                }
            }
        }
        page
    }

    /// What a region shows of the page from row `top`, with bars of its own that stay.
    fn view(&self, top: usize, height: usize) -> Vec<u32> {
        self.pixels[top * self.width..(top + height) * self.width].to_vec()
    }

    /// The same between two rows, as a page scrolled by part of a pixel is drawn.
    fn between(&self, top: usize, part: u32, height: usize) -> Vec<u32> {
        let (a, b) = (self.view(top, height), self.view(top + 1, height));
        a.iter()
            .zip(&b)
            .map(|(a, b)| {
                let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
                let mix = |i: usize| {
                    ((u32::from(a[i]) * (256 - part) + u32::from(b[i]) * part) / 256) as u8
                };
                u32::from_le_bytes([mix(0), mix(1), mix(2), 0])
            })
            .collect()
    }
}

/// Joins pictures and keeps every row it was handed, as the application does.
struct Run {
    joiner: Joiner,
    stored: Vec<u32>,
}

impl Run {
    fn new(width: usize, height: usize) -> Self {
        Self::within(width, height, Limits::PRODUCT)
    }

    fn within(width: usize, height: usize, limits: Limits) -> Self {
        Self {
            joiner: Joiner::new(width, height, limits).unwrap(),
            stored: Vec::new(),
        }
    }

    fn push(&mut self, picture: &[u32]) -> Step {
        let step = self.joiner.push(picture);
        self.stored.extend_from_slice(self.joiner.settled());
        self.joiner.took_settled();
        assert!(
            self.joiner.pixels.len() <= 4 * self.joiner.shape.height * self.joiner.width(),
            "holds more than a few pictures"
        );
        step
    }

    fn finish(self) -> Page {
        let mut pixels = self.stored;
        pixels.extend_from_slice(self.joiner.rest());
        let page = Page {
            width: self.joiner.width(),
            pixels,
        };
        assert_eq!(page.rows(), self.joiner.rows());
        page
    }
}

fn same(joined: &Page, expected: &[u32], what: &str) {
    let expected_rows = expected.len() / joined.width;
    if let Some(row) = (0..joined.rows().min(expected_rows)).find(|&y| {
        joined.pixels[y * joined.width..][..joined.width]
            != expected[y * joined.width..][..joined.width]
    }) {
        panic!("{what}: row {row} differs");
    }
    assert_eq!(joined.rows(), expected_rows, "{what}: rows");
}

const W: usize = 400;
const H: usize = 240;

#[test]
fn a_page_scrolled_at_any_speed_that_overlaps_comes_out_whole() {
    for seed in 0..24 {
        let mut dice = Dice(seed);
        let page = Page::article(&mut dice, W, 1400);
        let mut run = Run::new(W, H);
        let mut top = 0;
        assert_eq!(run.push(&page.view(0, H)), Step::Started);
        while top < page.rows() - H {
            let step = 1 + dice.below(H / 2);
            let next = (top + step).min(page.rows() - H);
            let outcome = run.push(&page.view(next, H));
            assert_eq!(outcome, Step::Joined(next - top), "seed {seed} at {top}");
            assert_eq!(run.joiner.place(), next as i64);
            top = next;
        }
        same(&run.finish(), &page.pixels, &format!("seed {seed}"));
    }
}

#[test]
fn wandering_up_and_down_adds_each_row_once() {
    for seed in 100..112 {
        let mut dice = Dice(seed);
        let page = Page::article(&mut dice, W, 1600);
        let mut run = Run::new(W, H);
        let start = 300;
        let (mut top, mut deepest) = (start, start);
        run.push(&page.view(start, H));
        for _ in 0..60 {
            let step = dice.below(H / 2);
            top = if dice.below(3) == 0 {
                top.saturating_sub(3 * step)
            } else {
                (top + step).min(page.rows() - H)
            };
            // A jump may be larger than the page's end allows for. Nothing wrong is joined.
            let outcome = run.push(&page.view(top, H));
            if let Step::Joined(rows) = outcome {
                assert_eq!(top - deepest, rows, "seed {seed}");
                deepest = top;
            }
            // High above the start there is too little left to say where.
            if outcome != Step::Lost && outcome != Step::Unsure {
                assert_eq!(run.joiner.place(), top as i64 - start as i64, "seed {seed}");
            }
        }
        same(
            &run.finish(),
            &page.pixels[start * W..(deepest + H) * W],
            &format!("seed {seed}"),
        );
    }
}

#[test]
fn a_header_and_a_footer_are_there_once() {
    let mut dice = Dice(7);
    let page = Page::article(&mut dice, W, 1500);
    let mut bars = Page::article(&mut Dice(8), W, 100);
    bars.fill(0, 0, W, 34, 0x0030_60a0);
    bars.word(&mut dice, 20, 10, 9);
    bars.fill(0, 60, W, 40, 0x00d0_d8e0);
    bars.word(&mut dice, 200, 75, 12);
    let (head, foot) = (34, 40);
    let view = |top: usize| {
        let mut picture = bars.view(0, head);
        picture.extend(page.view(top, H - head - foot));
        picture.extend(bars.view(60, foot));
        picture
    };
    let mut run = Run::new(W, H);
    let mut top = 0;
    run.push(&view(0));
    while top < 1200 {
        top += 10 + dice.below(75);
        let step = run.push(&view(top));
        assert!(matches!(step, Step::Joined(_)), "at {top}: {step:?}");
    }
    let mut expected = bars.view(0, head);
    expected.extend(page.view(0, top + H - head - foot));
    expected.extend(bars.view(60, foot));
    same(&run.finish(), &expected, "bars");
}

#[test]
fn a_footer_that_goes_away_leaves_nothing_behind() {
    let page = Page::article(&mut Dice(21), W, 1200);
    let view = |top: usize, banner: bool| {
        let mut picture = Page {
            width: W,
            pixels: page.view(top, H),
        };
        if banner {
            picture.fill(0, H - 60, W, 60, 0x0040_4040);
            picture.fill(40, H - 40, 200, 12, 0x00ff_ffff);
        }
        picture.pixels
    };
    let mut run = Run::new(W, H);
    run.push(&view(0, true));
    for top in [40, 90, 150] {
        assert!(
            matches!(run.push(&view(top, true)), Step::Joined(_)),
            "{top}"
        );
    }
    for top in [190, 260, 330, 400] {
        assert!(
            matches!(run.push(&view(top, false)), Step::Joined(_)),
            "{top}"
        );
    }
    same(&run.finish(), &page.pixels[..(400 + H) * W], "banner");
}

#[test]
fn a_caret_a_clock_and_a_scroll_bar_do_not_stop_it() {
    let page = Page::article(&mut Dice(31), W, 1500);
    let mut run = Run::new(W, H);
    let mut dice = Dice(32);
    let mut top = 0;
    let view = |top: usize, n: usize| {
        let mut picture = Page {
            width: W,
            pixels: page.view(top, H),
        };
        // The thumb moves the other way, slowly; a badge at the upper right keeps changing.
        picture.fill(W - 12, 0, 12, H, 0x00e0_e0e0);
        picture.fill(W - 10, top / 8, 8, 40, 0x0080_8080);
        picture.fill(320, 20, 40, 20, 0x0020_2020 + n as u32 * 0x0003_1008);
        picture.pixels
    };
    // Before the user begins, and whenever they rest, only those change.
    for n in 0..4 {
        run.push(&view(0, 90 + n));
    }
    for n in 1..30 {
        let step = 5 + dice.below(60);
        top = (top + step).min(1500 - H);
        let outcome = run.push(&view(top, n));
        assert!(
            matches!(outcome, Step::Joined(_) | Step::Still),
            "{n}: {outcome:?}"
        );
    }
    let joined = run.finish();
    assert_eq!(joined.rows(), top + H);
    // The page itself, left of what moves by itself.
    for y in 0..joined.rows() {
        assert_eq!(
            joined.pixels[y * W..][..300],
            page.pixels[y * W..][..300],
            "row {y}"
        );
    }
}

#[test]
fn a_floating_button_stays_only_where_the_page_ends() {
    let page = Page::article(&mut Dice(41), W, 1300);
    let mut run = Run::new(W, H);
    let view = |top: usize| {
        let mut picture = Page {
            width: W,
            pixels: page.view(top, H),
        };
        picture.fill(330, H - 50, 36, 36, 0x0020_a060);
        picture.pixels
    };
    for top in (0..=1000).step_by(50) {
        run.push(&view(top));
    }
    let joined = run.finish();
    let mut expected = Page {
        width: W,
        pixels: page.view(0, 1000 + H),
    };
    expected.fill(330, 1000 + H - 50, 36, 36, 0x0020_a060);
    same(&joined, &expected.pixels, "button");
}

#[test]
fn a_picture_that_loads_late_replaces_its_empty_frame() {
    let page = Page::article(&mut Dice(51), W, 1000);
    let mut finished = page.clone();
    let mut dice = Dice(52);
    for y in 300..440 {
        for x in 20..300 {
            finished.fill(x, y, 1, 1, dice.next() as u32 & 0x00ff_ffff);
        }
    }
    let mut empty = page.clone();
    empty.fill(20, 300, 280, 140, 0x00ee_eeee);
    let mut run = Run::new(W, H);
    run.push(&empty.view(0, H));
    for top in (30..=210).step_by(30) {
        assert_eq!(run.push(&empty.view(top, H)), Step::Joined(30));
    }
    // It loads while nothing moves, and the page goes on.
    assert_eq!(run.push(&finished.view(210, H)), Step::Still);
    for top in (240..=700).step_by(20) {
        let outcome = run.push(&finished.view(top, H));
        assert!(matches!(outcome, Step::Joined(_)), "{top}: {outcome:?}");
    }
    same(&run.finish(), &finished.pixels[..(700 + H) * W], "late");
}

#[test]
fn text_moved_by_part_of_a_pixel_still_joins() {
    for seed in 60..68 {
        let mut dice = Dice(seed);
        let page = Page::article(&mut dice, W, 1400);
        let mut run = Run::new(W, H);
        run.push(&page.view(0, H));
        let mut at = 0;
        let mut added = 0;
        while at < 1080 * 4 {
            // Quarters of a pixel, as at a display scale of 125 %.
            at += 20 + dice.below(300);
            let picture = page.between(at / 4, (at % 4) as u32 * 64, H);
            match run.push(&picture) {
                Step::Joined(rows) => added += rows,
                Step::Still => {}
                other => panic!("seed {seed} at {at}: {other:?}"),
            }
        }
        let off = (added * 4).abs_diff(at);
        assert!(off <= 16, "seed {seed}: {added} rows for {at} quarters");
    }
}

/// A table: every row alike but for one number.
fn table(rows: usize, high: usize, numbered: bool) -> Page {
    let mut page = Page::blank(W, rows * high);
    let mut dice = Dice(77);
    let word: Vec<u64> = (0..12).map(|_| dice.next()).collect();
    for row in 0..rows {
        page.fill(0, row * high, W, 1, 0x00d0_d0d0);
        for (i, &shape) in word.iter().enumerate() {
            page.letter(shape, 20 + i * 9 + i / 4 * 20, row * high + 6);
        }
        if numbered {
            page.word(&mut dice, 260, row * high + 6, 4);
        }
    }
    page
}

#[test]
fn rows_that_differ_in_one_cell_join_and_rows_that_do_not_are_left_out() {
    let page = table(60, 24, true);
    let mut run = Run::new(W, H);
    run.push(&page.view(0, H));
    let mut dice = Dice(78);
    let mut top = 0;
    while top < page.rows() - H {
        let next = (top + 1 + dice.below(H / 2)).min(page.rows() - H);
        assert_eq!(run.push(&page.view(next, H)), Step::Joined(next - top));
        top = next;
    }
    same(&run.finish(), &page.pixels, "numbered");

    let page = table(60, 24, false);
    let mut run = Run::new(W, H);
    run.push(&page.view(0, H));
    for top in [5, 30, 77, 100, 301] {
        assert_eq!(run.push(&page.view(top, H)), Step::Unsure, "{top}");
    }
    same(&run.finish(), &page.view(0, H), "alike");
}

#[test]
fn a_jump_within_look_alike_rows_joins_nothing_wrong() {
    // No row is shared, though the lines and the first words fall on the same places.
    let page = table(100, 24, true);
    let mut run = Run::new(W, H);
    run.push(&page.view(0, H));
    run.push(&page.view(48, H));
    let before = run.joiner.rows();
    for rows in [11, 12, 20, 40, 80] {
        let step = run.push(&page.view(48 + rows * 24, H));
        assert!(!matches!(step, Step::Joined(_)), "{rows} rows on: {step:?}");
        assert_eq!(run.joiner.rows(), before);
    }
    same(&run.finish(), &page.view(0, 48 + H), "table jump");
}

#[test]
fn cards_with_the_same_foot_are_not_joined_by_it() {
    // Each card ends with the same three lines. After a jump they line up by chance.
    let mut dice = Dice(91);
    let mut page = Page::blank(W, 12 * 200);
    for card in 0..12 {
        for line in 0..6 {
            page.word(&mut dice, 20, card * 200 + 10 + line * 18, 12);
        }
        let mut same = Dice(5);
        for line in 0..4 {
            page.word(&mut same, 20, card * 200 + 124 + line * 18, 14);
        }
    }
    let mut run = Run::new(W, H);
    // The page's end lies at the end of a card, the next picture begins inside another's foot.
    run.push(&page.view(156, H));
    let step = run.push(&page.view(156 + 3 * 200 + 170, H));
    assert!(!matches!(step, Step::Joined(_)), "{step:?}");
    same(&run.finish(), &page.view(156, H), "cards");
}

#[test]
fn after_a_jump_it_is_lost_until_the_place_comes_back() {
    let page = Page::article(&mut Dice(71), W, 3000);
    let mut run = Run::new(W, H);
    for top in [0, 60, 120] {
        run.push(&page.view(top, H));
    }
    let rows = run.joiner.rows();
    assert_eq!(run.push(&page.view(900, H)), Step::Lost);
    assert_eq!(run.push(&page.view(900, H)), Step::Lost);
    assert_eq!(run.push(&page.view(1000, H)), Step::Lost);
    assert_eq!(run.joiner.rows(), rows);
    // Back up over the place, and on.
    assert_eq!(run.push(&page.view(80, H)), Step::Back);
    assert_eq!(run.push(&page.view(200, H)), Step::Joined(80));
    same(&run.finish(), &page.view(0, 200 + H), "back");
}

#[test]
fn far_back_in_the_page_is_known_and_above_the_start_too() {
    let page = Page::article(&mut Dice(72), W, 4000);
    let mut run = Run::new(W, H);
    let start = 200;
    let mut top = start;
    run.push(&page.view(top, H));
    while top < 3000 {
        top += 100;
        run.push(&page.view(top, H));
    }
    let rows = run.joiner.rows();
    for back in [2500, 1200, 420, 200] {
        assert_eq!(run.push(&page.view(back, H)), Step::Back, "{back}");
        assert_eq!(run.joiner.place(), back as i64 - start as i64);
    }
    assert_eq!(run.push(&page.view(120, H)), Step::Back);
    assert_eq!(run.joiner.place(), -80);
    assert_eq!(run.joiner.rows(), rows);
    // It goes on where it was.
    assert_eq!(run.push(&page.view(top + 50, H)), Step::Joined(50));
}

#[test]
fn empty_paper_tells_nothing_and_joins_nothing() {
    let mut page = Page::article(&mut Dice(73), W, 2000);
    page.fill(0, 400, W, 700, PAPER);
    let mut run = Run::new(W, H);
    let mut top = 0;
    run.push(&page.view(0, H));
    while top < 350 {
        top += 25;
        run.push(&page.view(top, H));
    }
    let rows = run.joiner.rows();
    let end = top;
    assert_eq!(run.push(&page.view(500, H)), Step::Unsure);
    assert_eq!(run.push(&page.view(800, H)), Step::Unsure);
    assert_eq!(run.joiner.rows(), rows);
    same(&run.finish(), &page.view(0, end + H), "paper");
}

#[test]
fn the_page_ends_at_its_limit() {
    let page = Page::article(&mut Dice(74), W, 2000);
    for limits in [
        Limits {
            rows: 700,
            pixels: usize::MAX,
        },
        Limits {
            rows: 100_000,
            pixels: 700 * W + 5,
        },
    ] {
        let mut run = Run::within(W, H, limits);
        let mut last = Step::Started;
        for top in (0..1000).step_by(70) {
            last = run.push(&page.view(top, H));
        }
        assert_eq!(last, Step::Full);
        same(&run.finish(), &page.view(0, 700), "limit");
    }
    assert!(
        Joiner::new(
            W,
            701,
            Limits {
                rows: 700,
                pixels: usize::MAX
            }
        )
        .is_none()
    );
    assert!(Joiner::new(MIN_WIDTH - 1, H, Limits::PRODUCT).is_none());
    assert!(Joiner::new(W, MIN_HEIGHT - 1, Limits::PRODUCT).is_none());
    assert_eq!(Limits::PRODUCT.rows_at(3440), 14_534);
    assert_eq!(Limits::PRODUCT.rows_at(400), 32_000);
}

#[test]
fn while_nothing_moved_the_first_picture_is_kept_up_to_date() {
    let page = Page::article(&mut Dice(75), W, 900);
    let mut run = Run::new(W, H);
    run.push(&page.view(0, H));
    let mut lit = Page {
        width: W,
        pixels: page.view(0, H),
    };
    lit.fill(40, 60, 80, 16, 0x00c0_d8ff);
    assert_eq!(run.push(&lit.pixels), Step::Still);
    assert!(run.joiner.settled().is_empty());
    assert_eq!(run.joiner.changed(), 0..H);
    assert_eq!(run.push(&lit.pixels), Step::Still);
    assert_eq!(run.joiner.changed(), 0..0);
    same(&run.finish(), &lit.pixels, "still");
}

#[test]
fn a_small_region_and_a_page_of_few_words_join_too() {
    let mut dice = Dice(76);
    let mut page = Page::blank(160, 900);
    for y in (10..880).step_by(18) {
        let letters = 5 + dice.below(5);
        page.word(&mut dice, 10, y, letters);
    }
    let mut run = Run::new(160, 120);
    let mut top = 0;
    run.push(&page.view(0, 120));
    while top < 700 {
        let next = top + 1 + dice.below(50);
        assert_eq!(run.push(&page.view(next, 120)), Step::Joined(next - top));
        top = next;
    }
    same(&run.finish(), &page.view(0, top + 120), "small");
}

#[test]
fn the_small_picture_follows_the_page() {
    let page = Page::article(&mut Dice(81), W, 1200);
    let mut run = Run::new(W, H);
    let mut mini = Mini::new(80, W);
    for top in (0..=900).step_by(45) {
        run.push(&page.view(top, H));
        mini.update(&run.joiner);
        assert_eq!(mini.rows(), run.joiner.rows().div_ceil(W / 80));
    }
    // Drawn at once from the finished page it is the same picture.
    let mut whole = Joiner::new(W, 900 + H, Limits::PRODUCT).unwrap();
    whole.push(&page.view(0, 900 + H));
    let mut again = Mini::new(80, W);
    again.update(&whole);
    assert_eq!(mini.pixels(), again.pixels());
    assert_eq!((mini.width(), mini.at(500)), (80, 100));
    assert_eq!(Mini::new(900, 400).width(), 400);
}

/// Pages of the kinds that are easy to put together wrongly.
fn tricky(dice: &mut Dice, rows: usize) -> Page {
    let shapes: Vec<u64> = (0..40).map(|_| dice.next()).collect();
    let words = |page: &mut Page, from: usize, count: usize, x: usize, y: usize| {
        for i in 0..count {
            page.letter(shapes[(from + i) % shapes.len()], x + i * 9 + i / 5 * 9, y);
        }
    };
    match dice.below(5) {
        0 => Page::article(dice, W, rows),
        1 => {
            // A log: a running number, a few messages.
            let mut page = Page::blank(W, rows);
            let start = dice.below(5000);
            let high = 14 + dice.below(8);
            for (n, y) in (4..rows - 12).step_by(high).enumerate() {
                for (i, place) in [1000, 100, 10, 1].into_iter().enumerate() {
                    page.letter(shapes[(start + n) / place % 10], 10 + i * 9, y);
                }
                let message = dice.below(4);
                words(&mut page, 10 + message * 5, 8 + message * 4, 60, y);
            }
            page
        }
        2 => {
            // Cards that differ in two lines of five. More than one is in sight: of a card as
            // tall as the region nobody can say which it is, but for its title.
            let mut page = Page::blank(W, rows);
            let high = 112 + dice.below(30);
            for y in (0..rows).step_by(high) {
                page.fill(8, y + 4, W - 16, 1, 0x00c8_c8c8);
                page.word(dice, 20, y + 12, 16);
                page.word(dice, 20, y + 30, 10);
                for line in 0..3 {
                    words(&mut page, line * 9, 20, 20, y + 52 + line * 18);
                }
            }
            page
        }
        3 => {
            // Code: many short lines alike, some of their own.
            let mut page = Page::blank(W, rows);
            for y in (4..rows - 12).step_by(17) {
                let indent = 10 + dice.below(4) * 18;
                match dice.below(5) {
                    0 => {}
                    1 => words(&mut page, 0, 1, indent, y),
                    2 => words(&mut page, 5, 9, indent, y),
                    _ => {
                        let letters = 4 + dice.below(20);
                        page.word(dice, indent, y, letters);
                    }
                }
            }
            page
        }
        _ => {
            let high = 18 + dice.below(24);
            let mut page = table(rows / high + 1, high, true);
            page.pixels.truncate(rows * W);
            page
        }
    }
}

/// Scrolls about in tricky pages, with jumps of all sizes, and checks every row that was
/// joined and every place that was given.
fn wander(seed: u64) -> (usize, usize) {
    let mut dice = Dice(seed);
    let rows = 1500 + dice.below(1500);
    let page = tricky(&mut dice, rows);
    let start = dice.below(300);
    let mut run = Run::new(W, H);
    run.push(&page.view(start, H));
    let (mut top, mut deepest) = (start, start);
    let (mut joined, mut tried) = (0, 0);
    for _ in 0..50 {
        let step = match dice.below(10) {
            0 => dice.below(3 * H),
            _ => dice.below(H / 2),
        };
        top = if dice.below(4) == 0 {
            top.saturating_sub(step)
        } else {
            (top + step).min(rows - H)
        };
        let outcome = run.push(&page.view(top, H));
        if top > deepest && top < deepest + H / 2 {
            tried += 1;
        }
        if let Step::Joined(added) = outcome {
            assert_eq!(added, top - deepest, "seed {seed}: {outcome:?} at {top}");
            deepest = top;
            joined += 1;
        }
    }
    same(
        &run.finish(),
        &page.pixels[start * W..(deepest + H) * W],
        &format!("seed {seed}"),
    );
    (joined, tried)
}

#[test]
fn nothing_is_joined_in_the_wrong_place() {
    for seed in 1000..1025 {
        wander(seed);
    }
}

/// `cargo test --release -p mdcap-model join::tests::many -- --ignored --nocapture`
#[test]
#[ignore = "takes minutes: the same check over thousands of pages"]
fn many_pages() {
    let mut wrong: [Vec<u64>; 5] = Default::default();
    let mut counts = [(0, 0); 5];
    let seeds = std::env::var("SEEDS").map_or(5000, |n| n.parse().unwrap());
    for seed in 0..seeds {
        let kind = {
            let mut dice = Dice(seed);
            dice.next();
            (0..40).for_each(|_| _ = dice.next());
            dice.below(5)
        };
        match std::panic::catch_unwind(|| wander(seed)) {
            Ok((a, b)) => {
                counts[kind].0 += a;
                counts[kind].1 += b;
            }
            Err(_) => wrong[kind].push(seed),
        }
    }
    println!("joined of those near the end: {counts:?}; wrong: {wrong:?}");
    // A card that looks like another down to its last line cannot be told from it.
    assert!(wrong.iter().map(Vec::len).sum::<usize>() as u64 * 100 <= seeds);
}

/// `cargo test --release -p mdcap-model join::tests::speed -- --ignored --nocapture`
#[test]
#[ignore = "a measurement: prints the time for one picture of a full 3440 x 1440 display"]
fn speed() {
    let (w, h) = (3440, 1440);
    let page = Page::article(&mut Dice(1), w, 9000);
    let mut run = Run::new(w, h);
    let mut times = Vec::new();
    let mut dice = Dice(2);
    let mut top = 0;
    run.push(&page.view(0, h));
    while top < page.rows() - h {
        top = (top + 20 + dice.below(300)).min(page.rows() - h);
        let picture = page.view(top, h);
        let start = std::time::Instant::now();
        let step = run.push(&picture);
        let took = start.elapsed();
        assert!(matches!(step, Step::Joined(_)), "{step:?}");
        times.push(took);
    }
    times.sort();
    let far = page.view(100, h);
    let start = std::time::Instant::now();
    assert_eq!(run.push(&far), Step::Back);
    println!(
        "best {:?}, median {:?}, worst {:?}, far back {:?}",
        times[0],
        times[times.len() / 2],
        times[times.len() - 1],
        start.elapsed()
    );
}
