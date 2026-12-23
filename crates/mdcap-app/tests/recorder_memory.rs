#![cfg(windows)]

use mdcap_draw::{Draw, running::Running, scene::Screen};
use mdcap_model::geom::Rect;
use mdcap_mux::fragment::{Codec, Cutting, FragmentWriter, VideoFormat, VideoSample};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Counting;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);

// SAFETY: The layout and pointers are passed through unchanged to System.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE_BYTES.fetch_add(layout.size(), Relaxed);
            ALLOCATED_BYTES.fetch_add(layout.size(), Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let new = unsafe { System.realloc(ptr, layout, size) };
        if !new.is_null() {
            LIVE_BYTES.fetch_add(size, Relaxed);
            LIVE_BYTES.fetch_sub(layout.size(), Relaxed);
            ALLOCATED_BYTES.fetch_add(size, Relaxed);
        }
        new
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn silent_mux() -> FragmentWriter {
    FragmentWriter::new(
        VideoFormat {
            codec: Codec::H264,
            colour: Default::default(),
        },
        None,
        Cutting::Caller,
    )
    .unwrap()
    .with_index_tail()
}

fn paint_status(draw: &mut Draw, second: usize, bytes: usize) {
    let clock = |s| format!("{}:{:02}", s / 60, s % 60);
    let elapsed = clock(second);
    let safe = clock(second.saturating_sub(1));
    let megabytes = bytes as f64 / 1048576.0;
    let screen = Screen {
        rect: Rect::new(0, 0, 1920, 1080),
        work: Rect::new(0, 0, 1920, 1040),
        dpi: 96,
    };
    let view = Running {
        time: elapsed,
        facts: format!("1280 × 720 · {megabytes:.1} MB · Safe up to {safe}"),
        pause: true,
        ..Default::default()
    };
    let bar = view
        .layout(900., |face, size, words| {
            draw.measure(96, face, size, words)
        })
        .at(100., 100., false);
    let rect = screen.device(bar.rect().inset(-1.));
    let state = Default::default();
    assert!(draw.running(&screen, &bar, &state, rect).is_some());
}

// This binary runs only this test, so the allocator samples exclude other test workloads.
#[test]
fn silent_recording_fragment_memory() {
    let mut writer = silent_mux();
    let mut reference = silent_mux();
    let mut draw = Draw::new(false);
    let key = [
        include_bytes!("../../mdcap-mux/tests/fixtures/h264-720.header").as_slice(),
        include_bytes!("../../mdcap-mux/tests/fixtures/h264-720-idr.annexb").as_slice(),
    ]
    .concat();
    let mut frame = [0x55; 8192];
    frame[..4].copy_from_slice(&[0, 0, 1, 0x41]);
    let mut bytes = 0;
    let mut at_warmup = 0;
    let mut retained_peak = 0;
    let mut seed = 19u32;
    for i in 0..180_000 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let start = i % 100 == 0;
        let data = if start {
            &key
        } else {
            &frame[..(2048 + (seed as usize >> 16) % 4096)]
        };
        let sample = VideoSample {
            data,
            time: i as i64 * 100_000,
            decode_time: None,
            key: start,
            cut_here: start,
        };
        let fragment = writer.push_video(sample).unwrap();
        let baseline = reference.push_video(sample).unwrap();
        assert!(fragment == baseline, "fragment changed at frame {i}");
        bytes += fragment.len();
        drop(fragment);
        drop(baseline);
        if start {
            paint_status(&mut draw, i / 100, bytes);
            let retained = LIVE_BYTES.load(Relaxed);
            if i == 12_000 {
                at_warmup = retained;
            }
            if i >= 12_000 {
                retained_peak = retained_peak.max(retained);
            }
            if i % 12_000 == 0 {
                let private = mdcap_capture::process_usage(std::process::id()).unwrap().0;
                eprintln!(
                    "frame={i} private={private} live={retained} allocated={} media={bytes}",
                    ALLOCATED_BYTES.load(Relaxed)
                );
            }
        }
    }
    let tail = writer.finish(None);
    assert!(tail == reference.finish(None));
    bytes += tail.len();
    assert_eq!(writer.bytes_written(), bytes as u64);
    drop(tail);
    let retained = LIVE_BYTES.load(Relaxed);
    drop(draw);
    eprintln!(
        "live after warmup: {at_warmup}; peak: {retained_peak}; after 1800 fragments: {retained}; \
         after dropping the control renderer: {}",
        LIVE_BYTES.load(Relaxed)
    );
    assert!(
        retained_peak.saturating_sub(at_warmup) < 1024 * 1024,
        "memory retained between fragments grew by more than 1 MiB after warmup"
    );
}
