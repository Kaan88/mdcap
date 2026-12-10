use super::*;
use mdcap_model::recording::{Phase, Recorder, SessionToken};
use std::{fs, path::PathBuf};

type Frame = (Phase, i32, mdcap_draw::Sprite);
static CAPTURE: Mutex<Option<mpsc::Sender<Frame>>> = Mutex::new(None);

pub(super) fn capture(phase: Phase, dpi: i32, sprite: mdcap_draw::Sprite) {
    if let Some(channel) = CAPTURE.lock().unwrap().as_ref() {
        let _ = channel.send((phase, dpi, sprite));
    }
}

fn straight(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        return 0;
    }
    ((u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha)).min(255) as u8
}

#[test]
#[ignore = "R19c bar and pill screenshots on an interactive desktop at its current native scaling"]
fn screenshots() {
    let output = PathBuf::from(std::env::var_os("MDCAP_R26_OUT").unwrap());
    let display = mdcap_capture::displays()
        .unwrap()
        .into_iter()
        .find(|d| d.id != 0 && d.rect.x == 0 && d.rect.y == 0)
        .expect("primary display with a stable ID");
    let (sender, frames) = mpsc::channel();
    *CAPTURE.lock().unwrap() = Some(sender);
    let region = Target::Region {
        display: display.id,
        rect: Rect::new(20, 90, (display.rect.w - 40).min(1000), 540),
    };
    for (label, target) in [("bar", region), ("pill", Target::Display(display.id))] {
        let mut state = Recorder::new(SessionToken(11)).status().clone();
        state.phase = Phase::Running;
        state.elapsed_100ns = 23_450_000;
        state.sound_level = Some(25);
        let (send, actions) = mpsc::channel();
        let controls = Controls::start(target, state.clone(), true, move |action| {
            let _ = send.send(action);
        })
        .unwrap();
        for (name, phase) in [("Running", Phase::Running), ("Paused", Phase::Paused)] {
            state.phase = phase;
            controls.update(state.clone());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let (displayed, dpi, sprite) = frames
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect("the live control did not present");
                if displayed != phase {
                    continue;
                }
                let rgba: Vec<_> = sprite
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|p| {
                        [
                            straight(p[2], p[3]),
                            straight(p[1], p[3]),
                            straight(p[0], p[3]),
                            p[3],
                        ]
                    })
                    .collect();
                let pixels =
                    mdcap_clip::Pixels::new(sprite.rect.w as u32, sprite.rect.h as u32, &rgba)
                        .unwrap();
                let percent = (dpi * 100 + 48) / 96;
                fs::write(
                    output.join(format!("{label}-{name}-{percent}pct.png")),
                    mdcap_clip::png(&pixels),
                )
                .unwrap();
                println!("{label} {name}: {dpi} DPI, dimensions {:?}", sprite.rect);
                break;
            }
        }
        drop(controls);
        assert!(
            !actions
                .try_iter()
                .any(|action| action == Action::Unavailable)
        );
        for _ in frames.try_iter() {}
    }
    *CAPTURE.lock().unwrap() = None;
}
