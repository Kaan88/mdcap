//! The capture modes through the program itself, on a desktop that a screenshot can be taken
//! of. The overlay's input is a script, no key is registered and the clipboard is not used.
#![cfg(windows)]

use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use mdcap_library::{
    HistoryEntry, Output,
    annotations::{self, Geometry},
};
use mdshared_text::image::Image;

const TIMEOUT: Duration = Duration::from_secs(60);

/// A library, an export folder and a script of this test's own.
struct Run(PathBuf);

impl Run {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("mdcap-modes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    /// Takes one screenshot and returns its entry and how long the program ran.
    fn shot(&self, arguments: &[&str], script: Option<&str>) -> (HistoryEntry, Duration) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mdcap-app"));
        command
            .args(["shot", "--no-clipboard", "--no-gpu", "--library"])
            .arg(self.0.join("library"))
            .arg("--folder")
            .arg(self.0.join("exports"))
            .args(arguments)
            .stdin(Stdio::null());
        if let Some(script) = script {
            let path = self.0.join("script.txt");
            fs::write(&path, script).unwrap();
            command.arg("--script").arg(path);
        }
        let started = Instant::now();
        let status = finish(command.spawn().unwrap());
        let took = started.elapsed();
        assert!(status, "the program failed");
        let mut entries = mdcap_library::history(&self.0.join("library"))
            .unwrap()
            .entries;
        assert_eq!(entries.len(), 1);
        (entries.remove(0), took)
    }

    /// The picture that went to the folder.
    fn exported(&self) -> Image {
        let files: Vec<_> = fs::read_dir(self.0.join("exports"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let [file] = files.as_slice() else {
            panic!("one export was expected, not {files:?}");
        };
        let limits = mdshared_text::image::Limits::DEFAULT;
        mdshared_text::image::decode(&fs::read(file).unwrap(), limits).unwrap()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn finish(mut child: Child) -> bool {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.success();
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("the program did not end");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn base(entry: &HistoryEntry) -> Image {
    let (image, source) = mdcap_library::load_screenshot(entry, &|| Ok(())).unwrap();
    assert_eq!(source.output(), Output::Allowed);
    image
}

#[test]
#[ignore = "takes a screenshot of the desktop"]
fn a_delayed_capture_is_taken_when_the_delay_ends() {
    let run = Run::new("delay");
    let (entry, took) = run.shot(&["--headless", "--mode", "delay:2"], None);
    assert!(took >= Duration::from_secs(2), "{took:?}");
    let (w, h) = (entry.capture.width, entry.capture.height);
    assert!(w > 0 && h > 0);
    let exported = run.exported();
    assert_eq!((exported.width, exported.height), (w, h));
}

#[test]
#[ignore = "shows the overlay on the desktop"]
fn a_preset_is_placed_by_its_digit_and_a_click() {
    let run = Run::new("preset");
    let script = "0 move 300 200\n20 key 2\n60 down 320 240\n80 up 320 240\n120 key save\n";
    let (entry, _) = run.shot(
        &["--mode", "select", "--presets", "Wide 16:9; Icon 64x48"],
        Some(script),
    );
    let picture = base(&entry);
    assert_eq!((picture.width, picture.height), (64, 48));
    assert_eq!(run.exported().rgba, picture.rgba);
    // A key row's preset is in hand as soon as the overlay shows.
    let run = Run::new("named-preset");
    let script = "0 move 300 200\n60 down 320 240\n80 up 320 240\n120 key save\n";
    let (entry, _) = run.shot(
        &["--mode", "preset:Icon", "--presets", "Icon 64x48"],
        Some(script),
    );
    assert_eq!((base(&entry).width, base(&entry).height), (64, 48));
}

#[test]
#[ignore = "shows the overlay on the desktop"]
fn a_freeform_outline_cuts_the_picture_and_the_file() {
    let run = Run::new("freeform");
    // A triangle with its right angle at the upper left.
    let script = "0 move 100 100\n20 key o\n40 down 100 100\n60 drag 200 100\n80 drag 100 200\n\
                  100 up 100 200\n140 key save\n";
    let (entry, _) = run.shot(&["--mode", "select"], Some(script));
    let picture = base(&entry);
    assert_eq!((picture.width, picture.height), (101, 101));
    let alpha = |image: &Image, x, y| image.pixel(x, y).unwrap()[3];
    let exported = run.exported();
    for image in [&picture, &exported] {
        assert_eq!(alpha(image, 10, 10), 255);
        assert_eq!(alpha(image, 90, 90), 0);
    }
    assert_eq!(exported.rgba, picture.rgba);
}

#[test]
#[ignore = "shows the overlay on the desktop"]
fn the_pointer_is_left_out_until_p_shows_it() {
    let run = Run::new("pointer");
    let script = "0 key f\n60 key p\n120 key save\n";
    let (entry, _) = run.shot(&["--mode", "select"], Some(script));
    let source = mdcap_library::screenshot_source(&entry).unwrap();
    let objects = annotations::load(&entry).unwrap().objects;
    match annotations::pointer::stored(&source) {
        Ok(stored) => {
            // The overlay put it where the library says it was, and nowhere in the original.
            assert_eq!(objects, [stored]);
            assert!(matches!(objects[0].shape, Geometry::Pointer { .. }));
            assert_ne!(run.exported().rgba, base(&entry).rgba);
        }
        // This desktop shows no pointer, so the key had none to show and said so.
        Err(error) => {
            assert!(error.to_string().contains("No pointer"), "{error}");
            assert!(objects.is_empty());
            println!("the desktop has no pointer: only its absence was checked");
        }
    }
    let run = Run::new("no-pointer");
    let (entry, _) = run.shot(&["--mode", "select"], Some("0 key f\n60 key save\n"));
    assert!(!entry.capture.annotated);
}
