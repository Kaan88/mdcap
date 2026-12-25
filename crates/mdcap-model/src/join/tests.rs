use super::*;

mod rows;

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
    // A strip gets a copy of the rows it shows, and the place in those.
    let part = mini.part(60, 500..500 + H as i64, false);
    assert_eq!((part.width, part.place), (80, (6, 48)));
    assert_eq!(part.pixels, mini.pixels()[94 * 80..154 * 80]);
    let part = mini.part(60, 500..500 + H as i64, true);
    assert_eq!(part.pixels, mini.pixels()[(228 - 60) * 80..]);
    assert_eq!(part.place, (100 - 168, 48));
    assert_eq!(mini.part(1000, -50..190, false).place, (-10, 48));
    assert_eq!(mini.part(1000, 0..240, false).pixels, mini.pixels());
    assert_eq!(Mini::new(80, W).part(60, 0..240, false).pixels, []);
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
        // Neither may be said of a part that is not in the page.
        let known = match outcome {
            Step::Still => top == deepest,
            Step::Back => top <= deepest,
            _ => true,
        };
        assert!(
            known,
            "seed {seed}: {outcome:?} at {top}, joined to {deepest}"
        );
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

/// A page as programs show it: under a header, and beside a list of links, that stay.
struct Site {
    page: Page,
    high: usize,
    header: usize,
    links: usize,
    what: String,
}

/// The kinds of rows a [`Site`] may have.
const KINDS: usize = 6;

impl Site {
    fn new(kind: usize, seed: u64) -> Self {
        let mut dice = Dice(seed * 7919 + kind as u64);
        let (width, high) = [(1200, 500), (1500, 700), (1800, 600), (800, 600)][dice.below(4)];
        let header = [0, 56, 56][dice.below(3)];
        let links = if header > 0 && dice.below(2) == 0 {
            235
        } else {
            0
        };
        let left = links + 24;
        let mut page = Page::blank(width, 5 * high);
        let words = |page: &mut Page, seed: u64, letters: usize, x: usize, y: usize| {
            page.word(&mut Dice(seed), x, y, letters);
        };
        let number = |page: &mut Page, n: usize, digits: u32, x: usize, y: usize| {
            for i in 0..digits {
                let digit = n / 10usize.pow(digits - 1 - i) % 10;
                page.letter(Dice(900 + digit as u64).next(), x + i as usize * 9, y);
            }
        };
        let rows = page.rows();
        let columns = (width - left) / 150;
        match kind {
            0 => {
                // Files: the same icon, a name, a date and one of three types.
                for y in (0..rows).step_by(24) {
                    page.fill(left, y + 4, 16, 14, 0x00f0_c040);
                    let letters = 5 + dice.below(20);
                    page.word(&mut dice, left + 26, y + 6, letters);
                    number(&mut page, 20_261_200 + dice.below(28), 8, left + 320, y + 6);
                    words(&mut page, 7 + dice.below(3) as u64, 8, left + 430, y + 6);
                }
            }
            1 => {
                // Large icons, each with the same lines under it but for its number.
                let start = dice.below(500);
                for (n, y) in (0..rows).step_by(150).enumerate() {
                    for column in 0..columns {
                        let x = left + column * 150;
                        page.fill(x + 20, y + 8, 80, 70, 0x0040_80c0);
                        page.fill(x + 36, y + 24, 48, 38, 0x00f0_f0f0);
                        for line in 0..2 {
                            words(&mut page, 40 + line as u64, 11, x + 8, y + 86 + line * 16);
                        }
                        number(&mut page, start + n * columns + column, 4, x + 30, y + 120);
                    }
                }
            }
            2 => {
                // A table: a number, and cells of which every other is one of three.
                let step = 32 + dice.below(16);
                let start = dice.below(900);
                for (n, y) in (0..rows).step_by(step).enumerate() {
                    page.fill(left, y, width - left - 20, 1, 0x00dd_dddd);
                    number(&mut page, start + n, 4, left, y + 10);
                    for column in 1..columns {
                        let cell = if column % 2 == 0 { dice.below(3) } else { 0 };
                        words(
                            &mut page,
                            (100 + column * 7 + cell) as u64,
                            9,
                            left + column * 140,
                            y + 10,
                        );
                    }
                }
            }
            3 => {
                // A log as wide as the region, of one message and a running number.
                let start = dice.below(5000);
                let step = 16 + dice.below(10);
                for (n, y) in (3..rows - 12).step_by(step).enumerate() {
                    number(&mut page, start + n, 5, left, y);
                    words(&mut page, 5, (width - left - 100) / 9, left + 60, y);
                }
            }
            4 => {
                // Cards: a picture and a title of their own over the same lines and button.
                let step = 220 + dice.below(80);
                for y in (0..rows).step_by(step) {
                    for column in 0..(width - left) / 250 {
                        let x = left + column * 250;
                        page.fill(x, y + 4, 234, 1, 0x00c8_c8c8);
                        page.fill(x, y + 4, 1, step - 10, 0x00c8_c8c8);
                        for spot in 0..240 {
                            let v = dice.below(200) as u32;
                            page.fill(
                                x + 7 + spot % 24 * 9,
                                y + 12 + spot / 24 * 9,
                                9,
                                9,
                                v << 16 | 0x4000 | v,
                            );
                        }
                        page.word(&mut dice, x + 10, y + 112, 14);
                        for line in 0..3 {
                            words(
                                &mut page,
                                300 + line as u64,
                                18,
                                x + 10,
                                y + 134 + line * 18,
                            );
                        }
                        page.fill(x + 10, y + step - 34, 80, 20, 0x0020_60c0);
                    }
                }
            }
            _ => {
                // Settings: a name, and a switch at the far side that is on or off.
                let step = 48 + dice.below(16);
                for y in (0..rows).step_by(step) {
                    let letters = 6 + dice.below(14);
                    page.word(&mut dice, left, y + 14, letters);
                    page.fill(width - 90, y + 12, 40, 20, 0x0020_60c0);
                    page.fill(width - 88 + 20 * dice.below(2), y + 14, 16, 16, 0x00ff_ffff);
                    page.fill(left, y, width - left - 20, 1, 0x00e0_e0e0);
                }
            }
        }
        Self {
            what: format!(
                "kind {kind} seed {seed}, {width} x {high}, header {header}, links {links}"
            ),
            page,
            high,
            header,
            links,
        }
    }

    fn view(&self, top: usize) -> Vec<u32> {
        let mut picture = Page::blank(self.page.width, self.header);
        picture.fill(0, 0, self.page.width, self.header, 0x0024_303c);
        for i in 0..5 * usize::from(self.header > 0) {
            picture.fill(20 + i * 120, 20 + i, 60 + i * 5, 12, 0x00ff_ffff);
        }
        picture
            .pixels
            .extend(self.page.view(top, self.high - self.header));
        picture.fill(0, self.header, self.links, self.high, 0x00f0_f0f0);
        for (i, y) in (self.header + 16..self.high - 12).step_by(32).enumerate() {
            let mut dice = Dice(4000 + i as u64);
            let letters = 6 + dice.below(14);
            if self.links > 0 {
                picture.word(&mut dice, 20, y, letters);
            }
        }
        picture.pixels
    }

    /// Scrolls by the wheel, by Page Down and by more than the region, and back up a little
    /// where the bar says to. Every outcome must be true: a stretch that is not in the page is
    /// never said to be, or passed over. Answers how many rows are in the page of those that
    /// were passed.
    fn scroll(&self, seed: u64, jumps: bool) -> (usize, usize) {
        let mut dice = Dice(seed);
        let sight = self.high - self.header;
        let mut run = Run::new(self.page.width, self.high);
        run.push(&self.view(0));
        let (mut top, mut deepest, mut far, mut trouble) = (0usize, 0, 0, false);
        for turn in 0..24 {
            let step = match dice.below(if jumps { 5 } else { 3 }) {
                3 => sight * 7 / 8,
                4 => sight + dice.below(2 * sight),
                _ => 100 * (1 + dice.below(2)),
            };
            top = if trouble && dice.below(3) > 0 {
                top.saturating_sub(100 * (1 + dice.below(3)))
            } else {
                (top + step).min(self.page.rows() - sight)
            };
            far = far.max(top);
            // It rests there, as it does between two turns of a wheel.
            for _ in 0..2 {
                let step = run.push(&self.view(top));
                let at = || format!("{}: turn {turn} from {deepest} to {top}", self.what);
                match step {
                    Step::Joined(rows) => {
                        assert_eq!(deepest + rows, top, "{}", at());
                        deepest = top;
                    }
                    Step::Still => assert_eq!(top, deepest, "still? {}", at()),
                    Step::Back => assert!(top <= deepest, "back? {}", at()),
                    _ => {}
                }
                trouble = matches!(step, Step::Lost | Step::Unsure);
            }
        }
        let joined = run.finish();
        assert_eq!(joined.rows(), deepest + self.high, "{}", self.what);
        let left = self.links + 16;
        for y in self.header..joined.rows() {
            let own = &joined.pixels[y * joined.width..][left..joined.width];
            let page = &self.page.pixels[(y - self.header) * joined.width..][left..joined.width];
            assert!(own == page, "{}: row {y} differs", self.what);
        }
        (deepest, far)
    }
}

#[test]
fn no_stretch_goes_missing_without_a_word() {
    for kind in 0..KINDS {
        for seed in 0..3 {
            Site::new(kind, seed).scroll(seed, true);
        }
    }
}

#[test]
fn a_wide_page_under_a_header_is_joined_whole_by_the_wheel() {
    // The large icons and the log are not among them: rows that differ in a number and nothing
    // else are said to look alike now and then, and that is as it should be.
    for kind in [0, 2, 5] {
        for seed in 0..3 {
            let site = Site::new(kind, seed);
            let (joined, passed) = site.scroll(seed, false);
            assert_eq!(joined, passed, "{}", site.what);
        }
    }
}

#[test]
fn other_rows_under_the_same_icons_are_not_the_same_place() {
    // A jump by whole rows leaves the icons, the lines between the rows and the header where
    // they were, which is more than a third of what is shown. Only the names are others.
    let (width, high, header, row) = (1200, 500, 60, 40);
    let mut dice = Dice(61);
    let mut page = Page::blank(width, 4000);
    for y in (0..4000).step_by(row) {
        page.fill(20, y, width - 40, 1, 0x00d8_d8d8);
        page.fill(24, y + 8, 24, 32, 0x0040_80c0);
        page.fill(30, y + 14, 12, 12, 0x00f0_f0f0);
        page.word(&mut dice, 70, y + 8, 12);
    }
    let view = |top: usize| {
        let mut picture = page.view(top, high);
        picture[..header * width].fill(0x0024_303c);
        for x in (20..700).step_by(9) {
            picture[20 * width + x..20 * width + x + 5].fill(0x00ff_ffff);
        }
        picture
    };
    let mut run = Run::new(width, high);
    run.push(&view(0));
    // Again and again, as a key that is held down does.
    for top in [440, 880, 1320, 1760, 2200, 2640] {
        let step = run.push(&view(top));
        assert!(matches!(step, Step::Unsure | Step::Lost), "{top}: {step:?}");
        assert_eq!(run.push(&view(top)), step);
    }
    // Nothing was learned from them that makes one row look like another.
    assert_eq!(run.push(&view(100)), Step::Joined(100));
    assert_eq!(run.push(&view(250)), Step::Joined(150));
    let step = run.push(&view(250 + 11 * row));
    assert!(matches!(step, Step::Unsure | Step::Lost), "{step:?}");
}

#[test]
fn a_number_in_a_wide_row_is_as_much_as_in_a_narrow_one() {
    // The wider the region, the less of it a number is. It tells the rows apart all the same.
    for width in [600, 1200, 1800] {
        let row = 20;
        let mut page = Page::blank(width, 3000);
        for (n, y) in (4..2980).step_by(row).enumerate() {
            for i in 0..4 {
                let digit = (3000 + n) / 10usize.pow(3 - i) % 10;
                page.letter(Dice(900 + digit as u64).next(), 10 + i as usize * 9, y);
            }
            page.word(&mut Dice(5), 60, y, (width - 120) / 9);
        }
        let high = 400;
        let mut run = Run::new(width, high);
        run.push(&page.view(0, high));
        let mut deepest = 0;
        for top in [107, 214, 214 + 31 * row, 214 + 47 * row, 1900, 160, 330] {
            let step = run.push(&page.view(top, high));
            if let Step::Joined(rows) = step {
                assert_eq!(deepest + rows, top, "{width} wide");
                deepest = top;
            }
            assert!(
                step != Step::Still && (step != Step::Back || top < deepest),
                "{top}: {step:?}"
            );
        }
        assert_eq!(deepest, 330, "{width} wide");
        same(&run.finish(), &page.view(0, 330 + high), "numbers");
    }
}

#[test]
fn a_digit_that_looks_like_another_is_another() {
    // The two digits differ in ten pixels, which part of a pixel's move would explain. The rows
    // did not move by part of a pixel, as everything else in them shows.
    let (width, high, row) = (1200, 400, 20);
    let digit = |n: usize| Dice(900 + n as u64).next();
    let mut page = Page::blank(width, 4000);
    for (n, y) in (4..3980).step_by(row).enumerate() {
        // Rows 0 to 99 are numbered from 600, the next hundred from 0.
        for (i, n) in [if n < 100 { 6 } else { 0 }, n / 10 % 10, n % 10]
            .into_iter()
            .enumerate()
        {
            page.letter(digit(n), 10 + i * 9, y);
        }
        page.word(&mut Dice(5), 60, y, (width - 120) / 9);
    }
    let mut run = Run::new(width, high);
    run.push(&page.view(0, high));
    assert_eq!(run.push(&page.view(130, high)), Step::Joined(130));
    // Each of them shows the rows a hundred further down than those that are in the page.
    for top in [2000, 2130, 2060, 2200] {
        let step = run.push(&page.view(top, high));
        assert!(matches!(step, Step::Unsure | Step::Lost), "{top}: {step:?}");
    }
    assert_eq!(run.push(&page.view(100, high)), Step::Back);
    assert_eq!(run.push(&page.view(230, high)), Step::Joined(100));
}

#[test]
fn a_moving_picture_is_learned_and_a_new_title_is_not() {
    let page = Page::article(&mut Dice(101), 800, 2000);
    let high = 480;
    // A banner as wide as the region moves by itself, and goes along with the page.
    let view = |top: usize, tick: u64| {
        let mut picture = Page {
            width: 800,
            pixels: page.view(top, high),
        };
        let mut dice = Dice(tick);
        for y in (200usize.saturating_sub(top)..290usize.saturating_sub(top)).step_by(10) {
            for x in (40..740).step_by(10) {
                let v = dice.next() as u32 & 0x00ff_ffff;
                picture.fill(x, y, 10, 10usize.min(290 - top.min(290) - y), v);
            }
        }
        picture.pixels
    };
    let mut run = Run::new(800, high);
    let steps: Vec<Step> = (0..8).map(|tick| run.push(&view(0, tick))).collect();
    assert_eq!(steps[1..4], [Step::Unsure; 3]);
    assert_eq!(steps[4..], [Step::Still; 4]);
    assert_eq!(run.push(&view(60, 9)), Step::Joined(60));
    assert_eq!(run.push(&view(150, 10)), Step::Joined(90));
    assert_eq!(run.push(&view(400, 11)), Step::Joined(250));

    // A row of cards after another: the title changes once each time, however often.
    let mut dice = Dice(102);
    let mut page = Page::blank(800, 6000);
    for y in (0..6000).step_by(240) {
        for x in [20, 420] {
            page.fill(x, y + 4, 360, 1, 0x00c0_c0c0);
            page.word(&mut dice, x + 10, y + 12, 24);
            for line in 0..11 {
                page.word(&mut Dice(5 + line), x + 10, y + 34 + line as usize * 18, 30);
            }
        }
    }
    let mut run = Run::new(800, high);
    run.push(&page.view(0, high));
    for top in (480..5000).step_by(480) {
        let step = run.push(&page.view(top, high));
        assert!(matches!(step, Step::Unsure | Step::Lost), "{top}: {step:?}");
    }
}

/// `cargo test --release -p mdcap-model join::tests::many_sites -- --ignored --nocapture`
#[test]
#[ignore = "takes minutes: the same check over thousands of pages"]
fn many_sites() {
    let seeds = std::env::var("SEEDS").map_or(500, |n| n.parse().unwrap());
    let mut wrong = 0;
    for kind in 0..KINDS {
        for jumps in [false, true] {
            let (mut joined, mut passed, mut failed) = (0, 0, Vec::new());
            for seed in 0..seeds {
                let run = || Site::new(kind, seed).scroll(seed, jumps);
                match std::panic::catch_unwind(run) {
                    Ok((a, b)) => (joined, passed) = (joined + a, passed + b),
                    Err(_) => failed.push(seed),
                }
            }
            wrong += failed.len();
            println!("kind {kind}, jumps {jumps}: {joined} of {passed} rows; wrong: {failed:?}");
        }
    }
    assert_eq!(wrong, 0);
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

#[test]
fn a_torn_picture_mid_scroll_does_not_poison_or_corrupt_the_page() {
    let (width, height) = (480, 300);
    let total = height + 1500;
    let mut seed = 0x2545_f491_u32;
    let mut next = |below: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % below
    };
    let mut rows = vec![0x00fa_fafa; width * total];
    for line in 0..total / 22 {
        let mut x = 16;
        let end = width - 16 - next(width as u32 / 3) as usize;
        while x < end {
            let letters = 2 + next(8) as usize;
            for letter in 0..letters {
                let shape = next(1 << 15);
                for y in 0..15 {
                    for dot in 0..5 {
                        let cell = y / 3 * 3 + dot / 2;
                        let at = x + letter * 7 + dot;
                        if shape >> cell & 1 == 1 && at < end {
                            rows[(line * 22 + 4 + y) * width + at] = 0x0028_2c34;
                        }
                    }
                }
            }
            x += letters * 7 + 8;
        }
    }
    let view = |top: usize| &rows[top * width..(top + height) * width];

    for (prev_top, step_top) in [(0, 60), (1140, 1200), (1440, 1500)] {
        for (dir, splits) in [("top_new", 1..height - 8), ("top_old", 296..height)] {
            for split in splits {
                let mut j = Joiner::new(width, height, Limits::PRODUCT).unwrap();
                let mut out = Vec::new();
                for top in (0..=prev_top).step_by(60) {
                    j.push(view(top));
                    out.extend_from_slice(j.settled());
                    j.took_settled();
                }
                let mut torn = Vec::with_capacity(width * height);
                if dir == "top_new" {
                    torn.extend_from_slice(&view(step_top)[..split * width]);
                    torn.extend_from_slice(&view(prev_top)[split * width..]);
                } else {
                    torn.extend_from_slice(&view(prev_top)[..split * width]);
                    torn.extend_from_slice(&view(step_top)[split * width..]);
                }
                j.push(&torn);
                out.extend_from_slice(j.settled());
                j.took_settled();
                for _ in 0..2 {
                    j.push(view(step_top));
                    out.extend_from_slice(j.settled());
                    j.took_settled();
                }
                assert_eq!(
                    j.rows(),
                    height + step_top,
                    "stuck at step {prev_top}->{step_top} dir={dir} split={split}"
                );
                for top in (step_top + 60..=1500).step_by(60) {
                    j.push(view(top));
                    out.extend_from_slice(j.settled());
                    j.took_settled();
                }
                out.extend_from_slice(j.rest());
                assert!(
                    out == rows,
                    "corrupted pixels at step {prev_top}->{step_top} dir={dir} split={split} (len {} vs {})",
                    out.len(),
                    rows.len()
                );
            }
        }
    }
}
