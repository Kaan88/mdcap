use std::fs;

use mdcap_model::names::Fields;

use super::super::{Document, PreviewCache, composite, decode, encode};
use super::*;

/// A 3 by 2 pointer: opaque red, half white, clear, then three opaque blue pixels.
fn picture() -> Image {
    let rgba = [
        [200, 10, 20, 255],
        [255, 255, 255, 128],
        [9, 9, 9, 0],
        [1, 2, 250, 255],
        [1, 2, 250, 255],
        [1, 2, 250, 255],
    ]
    .concat();
    Image::new(3, 2, rgba).unwrap()
}

fn grey(width: u32, height: u32) -> Image {
    let pixels = [100, 100, 100, 255].repeat((width * height) as usize);
    Image::new(width, height, pixels).unwrap()
}

fn pixel(image: &Image, x: u32, y: u32) -> [u8; 4] {
    image.pixel(x, y).unwrap()
}

fn document(objects: Vec<Object>) -> Document {
    Document {
        crop: None,
        objects,
    }
}

#[test]
fn a_pointer_is_drawn_at_its_place_and_only_over_what_is_there() {
    let mut base = grey(8, 6);
    // What a freeform selection left out.
    base.rgba[(2 * 8 + 3) * 4 + 3] = 0;
    let cut = pixel(&base, 3, 2);
    let drawn = composite(
        base.clone(),
        &document(vec![object(&picture(), Pt::new(2, 1)).unwrap()]),
    )
    .unwrap();
    assert_eq!(pixel(&drawn, 2, 1), [200, 10, 20, 255]);
    assert_eq!(pixel(&drawn, 3, 1), [178, 178, 178, 255]);
    assert_eq!(pixel(&drawn, 4, 1), [100, 100, 100, 255]);
    assert_eq!(pixel(&drawn, 2, 2), [1, 2, 250, 255]);
    assert_eq!(pixel(&drawn, 3, 2), cut);
    assert_eq!(pixel(&drawn, 5, 2), [100, 100, 100, 255]);
    // Hanging over the edge it is cut there, and beside the picture it draws nothing.
    let over = document(vec![object(&picture(), Pt::new(-1, -1)).unwrap()]);
    let over = composite(grey(8, 6), &over).unwrap();
    assert_eq!(pixel(&over, 0, 0), [1, 2, 250, 255]);
    assert_eq!(pixel(&over, 2, 0), [100, 100, 100, 255]);
    let beside = document(vec![object(&picture(), Pt::new(-3, 0)).unwrap()]);
    assert_eq!(
        composite(grey(8, 6), &beside).unwrap().rgba,
        grey(8, 6).rgba
    );
}

#[test]
fn a_pointer_moves_and_is_hit_as_a_whole_but_has_only_one_size() {
    let mut pointer = object(&picture(), Pt::new(2, 1)).unwrap().shape;
    assert_eq!(pointer.bounds(), ([2., 1.], [5., 3.]));
    assert!(pointer.hit([4.5, 1.5], 0.));
    assert!(!pointer.hit([6., 1.5], 0.5));
    assert!(pointer.hit([6., 1.5], 1.));
    pointer.transform(|[x, y]| [x + 1.4, y - 2.]);
    assert_eq!(pointer.bounds(), ([3., -1.], [6., 1.]));
    assert_eq!(pointer.points(), [[3.4, -1.]]);
}

#[test]
fn moving_a_pointer_repaints_what_the_whole_picture_would_show() {
    let base = grey(40, 30);
    let mut document = document(vec![object(&picture(), Pt::new(4, 5)).unwrap()]);
    let mut cache = PreviewCache::default();
    cache.update(&base, &document).unwrap();
    document.objects[0]
        .shape
        .transform(|[x, y]| [x + 20.5, y + 9.]);
    let dirty = cache.update(&base, &document).unwrap().unwrap();
    assert!(dirty.w < 30 && dirty.h < 20, "{dirty:?}");
    assert_eq!(
        cache.image().unwrap().rgba,
        composite(base, &document).unwrap().rgba
    );
}

#[test]
fn an_object_file_carries_the_pointer_and_is_written_again_as_it_was() {
    let document = document(vec![object(&picture(), Pt::new(-2, 7)).unwrap()]);
    let bytes = encode(&document);
    let read = decode(&bytes).unwrap();
    assert_eq!(read, document);
    assert_eq!(encode(&read), bytes);
    document.validate_edit().unwrap();
}

#[test]
fn a_damaged_or_oversized_pointer_is_refused() {
    let good = String::from_utf8(encode(&document(vec![
        object(&picture(), Pt::new(0, 0)).unwrap(),
    ])))
    .unwrap();
    assert!(decode(good.as_bytes()).is_ok());
    let text = good.trim_end().rsplit('\t').next().unwrap();
    for bad in [
        String::new(),
        "zz".into(),
        text[..text.len() - 1].into(),
        text[..text.len() / 2].into(),
        text.replacen("89", "88", 1),
    ] {
        assert!(decode(good.replace(text, &bad).as_bytes()).is_err());
    }
    let wide = grey(MAX_SIDE + 1, 1);
    assert!(Sprite::new(&wide).is_err());
    let mut hex = String::new();
    for byte in image::encode_png(&wide) {
        let _ = write!(hex, "{byte:02x}");
    }
    assert!(Sprite::parse(&hex).is_none());
    assert!(Sprite::new(&grey(MAX_SIDE, MAX_SIDE)).is_ok());
}

struct Root(std::path::PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("mdcap-pointer-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A 20 by 10 screenshot at (-5, 3) with this selection and outcome, and the pointer's tip,
/// hotspot (1, 0), at (4, 6).
fn shot(root: &Root, outcome: &str, cursor: Option<&Image>) -> crate::Stored {
    let bounds = Rect::new(-5, 3, 20, 10);
    let stored = crate::store(
        &root.0,
        &crate::Shot {
            time_ms: 1_700_000_000_000,
            fields: Fields {
                year: 2026,
                month: 12,
                day: 23,
                ..Default::default()
            },
            bounds,
            pointer: None,
            displays: "",
            coverage: &[bounds],
            cursor: None,
        },
        &vec![0x0064_6464; 200],
    )
    .unwrap();
    crate::describe(
        &stored,
        "",
        "",
        Some((4, 6)),
        "pointer_hotspot=1,0\n",
        cursor,
    )
    .unwrap();
    crate::finish(
        &root.0,
        &stored,
        Some(Rect::new(0, 4, 12, 8)),
        "copied",
        None,
        "sdr",
        &[
            format!("outcome={outcome}"),
            "selection_rounding=none".into(),
        ],
    )
    .unwrap();
    stored
}

fn found(root: &Root) -> io::Result<Object> {
    let entry = crate::history(&root.0).unwrap().entries.remove(0);
    let (_, source) = crate::load_screenshot(&entry, &|| Ok(())).unwrap();
    stored(&source)
}

#[test]
fn the_stored_pointer_comes_back_at_its_place_in_the_selection() {
    let root = Root::new("place");
    let shot = shot(&root, "confirmed-key", Some(&picture()));
    // Tip less hotspot less the selection's corner.
    assert_eq!(
        found(&root).unwrap(),
        object(&picture(), Pt::new(3, 2)).unwrap()
    );
    // A damaged picture or place shows nothing and says so.
    let meta = shot.directory.join(crate::owned::META);
    let text = fs::read_to_string(&meta).unwrap();
    for bad in [
        "pointer_hotspot=1",
        "pointer_hotspot=x,0",
        "pointer_hotspot=1,999999999",
    ] {
        fs::write(&meta, text.replace("pointer_hotspot=1,0", bad)).unwrap();
        assert!(found(&root).unwrap_err().to_string().contains("damaged"));
    }
    fs::write(&meta, text).unwrap();
    fs::write(shot.directory.join(crate::owned::POINTER), b"not a picture").unwrap();
    assert!(found(&root).unwrap_err().to_string().contains("damaged"));
}

#[test]
fn a_screenshot_without_a_pointer_of_its_own_says_why() {
    let root = Root::new("hidden");
    shot(&root, "confirmed-key", None);
    let error = found(&root).unwrap_err().to_string();
    assert!(error.contains("No pointer"), "{error}");
    let root = Root::new("live");
    shot(&root, "confirmed-live", Some(&picture()));
    let error = found(&root).unwrap_err().to_string();
    assert!(error.contains("live screen"), "{error}");
}
