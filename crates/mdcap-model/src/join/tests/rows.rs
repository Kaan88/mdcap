//! Lists of rows that count, and rows that are shaded under the pointer. The digits are those of
//! a real font, so that one differs from another as little as it does on a screen.

use super::*;

/// The digits of DejaVu Sans at 13 pixels: eight pixels in a row, and for each how much of it
/// is ink, from 0 to 15.
const DIGITS: [[u32; 10]; 10] = [
    [
        0x008efa10, 0x07e21bb0, 0x0e6002f2, 0x1f3000f5, 0x2f2000e6, 0x1f3000f5, 0x0e6002f2,
        0x07e21bc0, 0x008efb10, 0x00000000,
    ],
    [
        0x09fff000, 0x0004f000, 0x0004f000, 0x0004f000, 0x0004f000, 0x0004f000, 0x0004f000,
        0x0004f000, 0x06fffff1, 0x00000000,
    ],
    [
        0x03bfe900, 0x0b402da0, 0x000006d0, 0x00000aa0, 0x00006e20, 0x0006e300, 0x007e2000,
        0x08e20000, 0x0ffffff0, 0x00000000,
    ],
    [
        0x02aeea10, 0x08511bc0, 0x000005f0, 0x00001ba0, 0x006ffd10, 0x000019e0, 0x000001f2,
        0x0a3019e0, 0x04cfea20, 0x00000000,
    ],
    [
        0x0000cf30, 0x0007bf30, 0x002d2f30, 0x00c51f30, 0x07a01f30, 0x2e101f30, 0x5ffffff8,
        0x00001f30, 0x00001f30, 0x00000000,
    ],
    [
        0x09ffff70, 0x09900000, 0x09900000, 0x09ffe900, 0x00003cb0, 0x000003f0, 0x000003f0,
        0x0a303cb0, 0x04cfe910, 0x00000000,
    ],
    [
        0x003cfd40, 0x03f61290, 0x0b900000, 0x0f7dfc30, 0x1fe307f1, 0x0f8000e5, 0x0d8000e5,
        0x06e307e1, 0x007efc30, 0x00000000,
    ],
    [
        0x0ffffff1, 0x000009c0, 0x00000f50, 0x00006e00, 0x0000c800, 0x0003f200, 0x0009b000,
        0x000f5000, 0x006e0000, 0x00000000,
    ],
    [
        0x01aefc30, 0x0ac109e0, 0x0d6002f1, 0x08c109c0, 0x00bffe20, 0x0ca107e1, 0x1f3000f5,
        0x0da106f2, 0x02befc40, 0x00000000,
    ],
    [
        0x01aefa00, 0x0cb11ba0, 0x1f3003f1, 0x1f3003f4, 0x0cb11bf5, 0x02bfe6f4, 0x000004f0,
        0x07404e70, 0x01bfd600, 0x00000000,
    ],
];

#[derive(Clone, Copy)]
struct Colours {
    paper: u32,
    ink: u32,
    dim: u32,
    line: u32,
}

const LIGHT: Colours = Colours {
    paper: 255,
    ink: 32,
    dim: 110,
    line: 222,
};
const DARK: Colours = Colours {
    paper: 24,
    ink: 235,
    dim: 150,
    line: 52,
};

const fn grey(v: u32) -> u32 {
    v * 0x0001_0101
}

/// A list that scrolls under a header and over a footer.
struct List {
    page: Page,
    colours: Colours,
    high: usize,
    header: usize,
    footer: usize,
    /// How wide the column of links is that stays at the left. The rows begin beside it.
    links: usize,
    row: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mark {
    None,
    /// A bar at the row's left end.
    Bar,
    /// A line around the row.
    Line,
}

/// The pointer rests over the region and shades the row that is under it.
#[derive(Clone, Copy, Debug)]
struct Pointer {
    y: usize,
    level: u32,
    mark: Mark,
}

impl List {
    fn blank((width, high): (usize, usize), row: usize, rows: usize, colours: Colours) -> Self {
        let mut page = Page::blank(width, row * rows);
        page.pixels.fill(grey(colours.paper));
        Self {
            page,
            colours,
            high,
            header: 0,
            footer: 0,
            links: 0,
            row,
        }
    }

    fn number(&mut self, mut n: usize, digits: usize, x: usize, y: usize) {
        for place in (0..digits).rev() {
            for (line, bits) in DIGITS[n % 10].iter().enumerate() {
                for column in 0..8 {
                    let share = bits >> (28 - 4 * column) & 15;
                    let (paper, ink) = (self.colours.paper, self.colours.ink);
                    let shade = (paper * (15 - share) + ink * share) / 15;
                    if share > 0 {
                        let (x, y) = (x + place * 8 + column, y + line);
                        self.page.fill(x, y, 1, 1, grey(shade));
                    }
                }
            }
            n /= 10;
        }
    }

    fn word(&mut self, seed: u64, letters: usize, x: usize, y: usize, colour: u32) {
        let mut dice = Dice(seed);
        for letter in 0..letters {
            // Upright and level strokes, as letters have.
            let (a, b) = (dice.below(4), dice.below(4));
            let x = x + letter * 9;
            self.page.fill(x + a, y, 2, 10, grey(colour));
            self.page.fill(x, y + b * 3, 7, 1, grey(colour));
        }
    }

    /// Files: the same icon before a name that counts, the same date and the same kind.
    fn files(
        size: (usize, usize),
        links: usize,
        row: usize,
        first: usize,
        colours: Colours,
    ) -> Self {
        let mut list = Self::blank(size, row, 90, colours);
        list.links = links;
        for n in 0..90 {
            let y = n * row;
            list.page
                .fill(links + 12, y + row / 2 - 8, 15, 15, grey(118));
            list.page
                .fill(links + 16, y + row / 2 - 4, 7, 7, grey(colours.paper));
            list.word(1, 4, links + 36, y + row / 2 - 5, colours.ink);
            list.number(first + n, 4, links + 74, y + row / 2 - 5);
            list.word(2, 11, (size.0 + links) / 2, y + row / 2 - 5, colours.dim);
        }
        list
    }

    /// Settings: a name of its own in every row, and a switch at its far end.
    fn settings(size: (usize, usize), row: usize, seed: u64, colours: Colours) -> Self {
        let mut list = Self::blank(size, row, 60, colours);
        let mut dice = Dice(seed);
        for n in 0..60 {
            let y = n * row;
            list.page.fill(8, y, size.0 - 40, 1, grey(colours.line));
            let letters = 5 + dice.below(12);
            list.word(dice.next(), letters, 20, y + 12, colours.ink);
            list.word(dice.next(), letters + 6, 20, y + 30, colours.dim);
            let switch = size.0 - 90;
            list.page.fill(switch, y + 16, 40, 20, grey(120));
            let on = dice.below(2) * 20;
            list.page
                .fill(switch + 2 + on, y + 18, 16, 16, grey(colours.paper));
        }
        list
    }

    fn sight(&self) -> usize {
        self.high - self.header - self.footer
    }

    fn view(&self, top: usize, pointer: Option<Pointer>) -> Vec<u32> {
        let width = self.page.width;
        let mut picture = Page {
            width,
            pixels: vec![grey(60); width * self.header],
        };
        picture.pixels.extend(self.page.view(top, self.sight()));
        picture
            .pixels
            .resize(width * self.high, grey(self.colours.line));
        for bar in 0..usize::from(self.header > 0) * 4 {
            picture.fill(16 + bar * 90, self.header / 2, 60, 9, grey(220));
        }
        if self.footer > 0 {
            picture.fill(
                16,
                self.high - self.footer / 2,
                70,
                7,
                grey(self.colours.ink),
            );
        }
        picture.fill(
            0,
            self.header,
            self.links,
            self.sight(),
            grey(self.colours.line),
        );
        for (n, y) in (self.header + 12..self.high - self.footer)
            .step_by(29)
            .enumerate()
            .filter(|_| self.links > 0)
        {
            let mut dice = Dice(n as u64);
            for letter in 0..5 + dice.below(8) {
                picture.fill(
                    18 + letter * 9 + dice.below(4),
                    y,
                    2,
                    9,
                    grey(self.colours.ink),
                );
            }
        }
        let Some(pointer) = pointer else {
            return picture.pixels;
        };
        let start = (top + pointer.y) / self.row * self.row;
        for y in start.max(top)..(start + self.row).min(top + self.sight()) {
            let edge = y == start || y + 1 == start + self.row;
            for x in 8..width - 32 {
                let pixel = &mut picture.pixels[(y - top + self.header) * width + x];
                let v = *pixel & 255;
                let marked = match pointer.mark {
                    Mark::None => false,
                    Mark::Bar => x < 11,
                    Mark::Line => edge || x == 8 || x == width - 33,
                };
                *pixel = grey(if marked {
                    112
                } else if self.colours.paper < 128 {
                    v + pointer.level * (255 - v) / 231
                } else {
                    v - pointer.level * v / 255
                });
            }
        }
        picture.pixels
    }
}

/// Every place that is said must be true. Answers how far the page was joined.
fn shows(list: &List, steps: &[usize], pointer: Option<Pointer>, what: &str) -> usize {
    let mut run = Run::new(list.page.width, list.high);
    run.push(&list.view(0, pointer));
    let mut deepest = 0;
    for &top in steps {
        let step = run.push(&list.view(top, pointer));
        match step {
            Step::Joined(rows) => {
                assert_eq!(deepest + rows, top, "{what}: from {deepest}");
                deepest = top;
            }
            Step::Still | Step::Back => {
                assert!(
                    top <= deepest,
                    "{what}: {step:?} at {top}, joined to {deepest}"
                );
            }
            _ => {}
        }
    }
    deepest
}

#[test]
fn files_whose_names_count_are_not_taken_for_each_other() {
    for (size, header, footer, links) in [
        ((526, 473), 60, 0, 0),
        ((450, 987), 48, 40, 0),
        ((960, 420), 0, 56, 220),
    ] {
        for (row, first) in [(32, 1002), (40, 995), (24, 1296)] {
            for colours in [LIGHT, DARK] {
                let mut list = List::files(size, links, row, first, colours);
                (list.header, list.footer) = (header, footer);
                let last = 90 * row - list.sight();
                // By the wheel, then by ten rows, by twenty and by any other number.
                for (rows, wheel) in [
                    (10, 0),
                    (10, 90),
                    (10, 3 * row),
                    (11, 90),
                    (20, 60),
                    (30, 0),
                ] {
                    let mut tops: Vec<usize> = (1..=3).map(|n| n * wheel).collect();
                    for _ in 0..3 {
                        tops.push((tops[tops.len() - 1] + rows * row).min(last));
                    }
                    let what = format!("{size:?}, rows of {row} from {first}, by {rows}");
                    shows(&list, &tops, None, &what);
                }
            }
        }
    }
}

#[test]
fn ten_rows_further_down_only_one_digit_is_another() {
    // The page is scrolled, and back, and then by rows that end in the same digits. Each of
    // these was once said to be in the page already, or to be the place that was left.
    for (size, row, first, footer, tops) in [
        ((586, 939), 32, 5881, 56, [104, 144, 104, 424]),
        ((715, 733), 32, 1002, 0, [80, 146, 434, 464]),
        ((692, 700), 40, 1004, 0, [60, 184, 60, 460]),
        ((706, 615), 28, 1000, 0, [95, 162, 95, 375]),
        ((561, 776), 24, 5871, 0, [176, 282, 498, 528]),
        ((652, 542), 28, 5880, 0, [161, 246, 161, 441]),
    ] {
        for links in [0, 220] {
            let mut list = List::files((size.0 + links, size.1), links, row, first, LIGHT);
            list.footer = footer;
            let what = format!("{size:?}, rows of {row} from {first}, links {links}");
            shows(&list, &tops, None, &what);
        }
    }
}

#[test]
fn a_list_is_joined_whole_under_a_pointer_that_shades_its_rows() {
    let mut dice = Dice(5);
    for n in 0..24 {
        let level = 5 + n % 8 * 5;
        let colours = [LIGHT, DARK][n as usize % 2];
        let mark = [Mark::None, Mark::None, Mark::Bar, Mark::Line][dice.below(4)];
        let size = (500 + dice.below(500), 380 + dice.below(400));
        let mut list = match n % 3 {
            0 => List::settings(size, 56, u64::from(n), colours),
            1 => List::files(size, 0, 32, 990 + dice.below(500), colours),
            _ => List::files(size, 0, 25, 100, colours),
        };
        list.header = [0, 64][dice.below(2)];
        let last = list.page.rows() - list.sight();
        let pointer = Pointer {
            y: dice.below(list.sight()),
            level,
            mark,
        };
        let mut top = 0;
        let mut tops = Vec::new();
        while top < last {
            top = (top + 20 + dice.below(100)).min(last);
            tops.push(top);
        }
        let what = format!("list {n} {size:?} {pointer:?}");
        assert_eq!(shows(&list, &tops, Some(pointer), &what), last, "{what}");
    }
}

#[test]
fn a_pointer_that_moves_over_a_resting_list_changes_nothing() {
    let list = List::settings((640, 480), 56, 3, LIGHT);
    let pointer = |y: usize| {
        Some(Pointer {
            y,
            level: 20,
            mark: Mark::None,
        })
    };
    let mut run = Run::new(640, 480);
    run.push(&list.view(0, pointer(30)));
    assert_eq!(run.push(&list.view(80, pointer(30))), Step::Joined(80));
    for y in [90, 200, 330] {
        assert_eq!(run.push(&list.view(80, pointer(y))), Step::Still, "{y}");
    }
    assert_eq!(run.push(&list.view(170, pointer(330))), Step::Joined(90));
}

#[test]
fn a_bar_is_no_part_of_the_page_that_is_shared() {
    // Of what lies between the bars less than half is on the page still. The rows below them
    // count from one, so what little is left could be other rows as well.
    let mut list = List::settings((532, 319), 56, 11, LIGHT);
    list.header = 128;
    for by in [100, 140, 168, 184, 224] {
        for back in [0, 40, 90] {
            let tops: Vec<usize> = (1..=8).flat_map(|n| [n * by, n * by - back]).collect();
            shows(&list, &tops, None, &format!("a header of 128, by {by}"));
        }
    }
}

/// Cards of plain pictures, each with a title and a price of its own.
fn cards(size: (usize, usize), high: usize) -> List {
    let mut list = List::blank(size, high, 14, LIGHT);
    let mut dice = Dice(9);
    for y in (0..14 * high).step_by(high) {
        for x in (12..size.0 - 220).step_by(260) {
            list.page.fill(x, y + 6, 240, 1, grey(222));
            list.page.fill(x + 8, y + 14, 224, high - 150, grey(223));
            list.word(dice.next(), 9, x + 10, y + high - 126, 32);
            list.word(3, 18, x + 10, y + high - 106, 110);
            list.number(100 + dice.below(900), 3, x + 10, y + high - 86);
            list.page.fill(x + 10, y + high - 60, 100, 28, grey(105));
        }
    }
    list
}

#[test]
fn another_row_of_cards_is_not_the_same_page() {
    for size in [(1942, 420), (560, 420), (420, 340)] {
        let list = cards(size, 300);
        for by in [290, 300, 310, 600] {
            let tops: Vec<usize> = (1..=6).map(|n| n * by).collect();
            shows(&list, &tops, None, &format!("cards in {size:?}, by {by}"));
        }
        let last = list.page.rows() - list.sight();
        let tops: Vec<usize> = (1..=last / 60).map(|n| n * 60).collect();
        assert_eq!(shows(&list, &tops, None, "cards"), last / 60 * 60);
    }
}
