//! The reading worker as the editor and the overlay use it: the real executable, its pipes and
//! its section.
#![cfg(windows)]

use std::{io::Write, path::Path, process::Stdio, time::Duration};

use mdcap_codec::{Cancellation, Errand, Error as HelperError};
use mdcap_recognize::{Error, GrayImage, Recognition, wire};
use mdshared_text::image::Image;
use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};

const HELPER: &str = env!("CARGO_BIN_EXE_mdcap-app");

fn read(
    image: &GrayImage,
    language: Option<&str>,
) -> Result<Result<Recognition, Error>, HelperError> {
    let size = image.dimensions();
    Errand {
        helper: Path::new(HELPER),
        args: &["codec", "--recognise"],
        input: image.pixels(),
        wall: Duration::from_secs(50),
        cpu: Duration::from_secs(60),
    }
    .run(
        &Cancellation::default(),
        |stdin, section| {
            wire::Ask {
                width: size.0,
                height: size.1,
                timeout: Duration::from_secs(40),
                language: language.map(Into::into),
                section,
            }
            .write(stdin)
        },
        |reader| wire::read_reply(reader, size),
    )
}

/// "https://example.test/a?b=1" as a QR code, without its quiet zone.
const QR: [&str; 25] = [
    "#######.#....####.#######",
    "#.....#.#..###....#.....#",
    "#.###.#.##..#.##..#.###.#",
    "#.###.#.###.####..#.###.#",
    "#.###.#..##.##.##.#.###.#",
    "#.....#.###...#...#.....#",
    "#######.#.#.#.#.#.#######",
    "..........##..#..........",
    "##..###...#.#..#...#.####",
    ".....#.......#.#.#..##.#.",
    "##..#.##.##...##.###.##..",
    "..###....#..#..#.#.#..##.",
    "#########..##.#..###.####",
    "####.#.####.#.###...#..#.",
    "...##.#..#########.####..",
    ".......##.##..##...##.##.",
    "###...#.#......########..",
    "........##.####.#...#....",
    "#######..####...#.#.#....",
    "#.....#.#.###.#.#...#####",
    "#.###.#.####..#.#######..",
    "#.###.#..####....###..###",
    "#.###.#..###.######..#.#.",
    "#.....#.#.#...#...######.",
    "#######.#.#.#..#.##...###",
];

/// A white page with the code at (40, 40), five pixels a module.
fn page(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = vec![255; (width * height) as usize];
    for (row, line) in QR.iter().enumerate() {
        for (column, _) in line.bytes().enumerate().filter(|(_, b)| *b == b'#') {
            for y in 0..5 {
                let at = (40 + row * 5 + y) * width as usize + 40 + column * 5;
                pixels[at..at + 5].fill(0);
            }
        }
    }
    pixels
}

#[test]
fn the_worker_reads_a_code_and_says_what_became_of_the_text() {
    let image = GrayImage::new(420, 220, page(420, 220)).unwrap();
    let found = read(&image, None).unwrap().unwrap();
    let codes = found.codes.unwrap();
    assert_eq!(codes.len(), 1);
    assert_eq!(codes[0].text, "https://example.test/a?b=1");
    assert_eq!(
        codes[0].link.as_ref().unwrap().host.as_deref(),
        Some("example.test")
    );
    let quad = codes[0].quad.unwrap();
    assert!((30. ..=60.).contains(&quad[0].x) && (150. ..=175.).contains(&quad[2].y));
    // Whatever Windows can read on this machine, the text stage gives its own answer.
    match found.text {
        Ok(_) => assert!(found.sensitive.is_ok()),
        Err(error) => {
            // No language, or a Windows without the engine.
            assert!(
                matches!(error, Error::NoOcrLanguage | Error::Backend(_)),
                "{error}"
            );
            assert!(found.sensitive.is_err());
        }
    }
}

/// The parent never waits for a worker that was given nonsense, and the worker maps nothing.
#[test]
fn the_worker_refuses_a_bad_request_and_a_section_it_was_not_given() {
    let run = |bytes: &[u8]| {
        let mut child = std::process::Command::new(HELPER)
            .args(["codec", "--recognise"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(bytes).unwrap();
        let output = child.wait_with_output().unwrap();
        (output.status.code(), output.stdout)
    };
    assert_eq!(run(b"").0, Some(2));
    assert_eq!(run(&[0; 64]).0, Some(2));
    let mut ask = Vec::new();
    wire::Ask {
        width: 100,
        height: 100,
        timeout: Duration::from_secs(5),
        language: None,
        section: 0x7ffc,
    }
    .write(&mut ask)
    .unwrap();
    let (status, reply) = run(&ask);
    assert_eq!(status, Some(0));
    assert_eq!(
        wire::read_reply(&reply[..], (100, 100)).unwrap().err(),
        Some(Error::InvalidImage)
    );
    let status = std::process::Command::new(HELPER)
        .args(["codec", "--recognise", "more"])
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

/// The whole path on a machine whose Windows has English text recognition: text drawn as an
/// interface draws it, read, placed and checked. Run with `--ignored` where that is so.
#[test]
#[ignore = "needs an English Windows OCR language"]
fn live_windows_reads_interface_text_and_finds_what_is_sensitive() {
    let (width, height) = (900u32, 260u32);
    let mut bitmap = mdshared_text::Bitmap::new(width, height);
    bitmap.clear([255; 3]);
    let mut gfx = Gfx::new();
    let mut painter = Painter::new(&mut bitmap, &mut gfx, 2.);
    for (row, text) in [
        "Quiet morning at the lake",
        "Write to mail@example.com",
        "Clear skies",
    ]
    .iter()
    .enumerate()
    {
        painter.text(
            Face::Ui,
            16.,
            20.,
            30. + 34. * row as f32,
            text,
            [20; 3],
            400.,
        );
    }
    painter.fill(Rect::new(440., 0., 2., 2.), [0; 3]);
    let mut rgba = bitmap.pixels;
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    let image = Image::new(width, height, rgba).unwrap();
    let (gray, _) = mdcap_recognize::gray(width, height, &image.rgba).unwrap();
    let found = read(&gray, Some("en-US")).unwrap().unwrap();
    let text = found.text.unwrap();
    assert_eq!(
        text.copy_all(),
        "Quiet morning at the lake\nWrite to mail@example.com\nClear skies"
    );
    let first = text.lines()[0].words()[0].bounds;
    assert!(first.left > 30. && first.left < 60. && first.top > 30. && first.bottom < 90.);
    let report = found.sensitive.unwrap();
    assert!(report.is_complete());
    assert_eq!(report.regions.len(), 1);
    // The box covers the address and not the words before it.
    let address = report.regions[0].bounds;
    assert!(address.left > 130. && address.right > 380. && address.right < 560.);
}

/// The commonest selection: a box drawn round one line of text, 20 to 30 pixels high. Windows
/// gets it with a border, and the boxes come back in the selection's own pixels.
#[test]
#[ignore = "needs an English Windows OCR language"]
fn live_windows_reads_a_selection_one_text_line_high() {
    for height in [20u32, 24, 30] {
        let width = 420u32;
        let mut bitmap = mdshared_text::Bitmap::new(width, height);
        bitmap.clear([255; 3]);
        let mut gfx = Gfx::new();
        let mut painter = Painter::new(&mut bitmap, &mut gfx, 1.);
        let middle = height as f32 / 2.;
        let text = "Quiet morning at the lake, mail@example.com";
        painter.text(Face::Ui, 16., 40., middle, text, [20; 3], 370.);
        let end = 40. + painter.measure(Face::Ui, 16., text);
        let start = 40. + painter.measure(Face::Ui, 16., "Quiet morning at the lake, ");
        let mut rgba = bitmap.pixels;
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        let (gray, _) = mdcap_recognize::gray(width, height, &rgba).unwrap();
        let found = read(&gray, Some("en-US")).unwrap().unwrap();
        let text = found.text.unwrap();
        assert!(
            text.copy_all().starts_with("Quiet morning at the lake"),
            "{height}: {:?}",
            text.copy_all()
        );
        assert_eq!(text.lines().len(), 1, "{height}");
        let first = text.lines()[0].words()[0].bounds;
        assert!(
            (first.left - 40.).abs() < 5. && first.top >= 0. && first.bottom <= height as f32,
            "{height}: {first:?}"
        );
        // Not at the border's offset: the box holds the middle of the line.
        assert!(first.top < middle && middle < first.bottom, "{first:?}");
        let report = found.sensitive.unwrap();
        assert!(report.is_complete(), "{height}: {report:?}");
        assert_eq!(report.regions.len(), 1, "{height}: {:?}", text.copy_all());
        let address = report.regions[0].bounds;
        assert!(
            address.left <= start + 4. && address.right >= end - 4.,
            "{height}: {address:?} for {start} to {end}"
        );
    }
}
