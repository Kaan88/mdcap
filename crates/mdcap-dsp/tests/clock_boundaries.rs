use mdcap_dsp::{BreakReason, ClockInput, DriftController, Feed, PacketStamp, Resampler};

const RATE: f64 = 48_000.0;
const TICKS: i64 = 10_000_000;
const BLOCK: u64 = 1024;

fn stamp(device_frame: u64, qpc: i64, frames: u32) -> ClockInput {
    ClockInput::Packet(PacketStamp {
        device_frame,
        qpc: Some(qpc),
        frames,
    })
}

fn feed(
    ctl: &mut DriftController,
    r: &mut Resampler,
    input: ClockInput,
    pcm: &[f32],
    out: &mut Vec<f32>,
    end: u64,
) -> Feed {
    let plan = ctl.push(input, r.position(), out.len() as u64);
    if let Feed::Frames {
        silence,
        skip,
        trim,
        ..
    } = plan
    {
        plan.prepare_resampler(r);
        for zeros in (0..silence).step_by(480).map(|n| (silence - n).min(480)) {
            let remaining = end - out.len() as u64;
            r.process_up_to(&[0.0; 480][..zeros as usize], remaining, out);
        }
        let remaining = end - out.len() as u64;
        r.process_up_to(
            &pcm[skip as usize..pcm.len() - trim as usize],
            remaining,
            out,
        );
    }
    plan
}

fn pad_to_block(ctl: &mut DriftController, r: &mut Resampler, out: &mut Vec<f32>, b: u64) {
    let next = out.len() as u64;
    let pad = ctl.pad_for_output(b, r, next);
    r.process_up_to(&vec![0.0; pad as usize], b - next, out);
    assert_eq!(out.len() as u64, b);
    assert_eq!(ctl.pad_for_output(b, r, b), 0);
}

#[test]
fn downstream_code_can_send_breaks_through_the_public_api() {
    let mut ctl = DriftController::new(RATE, RATE, TICKS, TICKS);
    assert_eq!(ctl.nominal_step(), 1.0);
    ctl.push(stamp(500, TICKS, 480), 0.0, 0);
    assert_eq!(ctl.segments(), 1);
    assert_eq!(
        ctl.push(ClockInput::SegmentBreak(BreakReason::DeviceReset), 0.0, 0),
        Feed::Drop
    );
    assert_eq!(ctl.input_due(0), None);
    ctl.push(stamp(0, TICKS + 100_000, 480), 0.0, 0);
    assert_eq!(ctl.segments(), 2);
}

#[test]
fn idle_and_initial_pauses_reach_the_block_end_without_a_fit() {
    for idle in [false, true] {
        let mut ctl = DriftController::new(RATE, RATE, TICKS, TICKS);
        let mut r = Resampler::new(1, 1.0);
        let mut out = Vec::new();
        if idle {
            feed(
                &mut ctl,
                &mut r,
                stamp(0, TICKS, 480),
                &[0.0; 480],
                &mut out,
                u64::MAX,
            );
            let until = 2 * TICKS + 100_000;
            loop {
                let pad = ctl.silence_until(until, r.position(), out.len() as u64);
                if pad == 0 {
                    break;
                }
                r.process(&vec![0.0; pad as usize], &mut out);
            }
            assert!(out.len() as f64 >= RATE);
        }
        let b = (out.len() as u64 / BLOCK + 1) * BLOCK;
        ctl.pause_at_output(b, &mut r, out.len() as u64);
        assert!(ctl.is_paused());
        assert_eq!(ctl.input_due(b), None);
        pad_to_block(&mut ctl, &mut r, &mut out, b);
        let resume = ctl.due_qpc(b) + TICKS;
        ctl.resume(resume, &mut r);
        assert!(!ctl.is_paused());
        assert_eq!(ctl.due_qpc(b), resume);
    }
}

#[test]
fn resume_clamps_a_tick_before_the_block_boundary() {
    let mut ctl = DriftController::new(RATE, RATE, TICKS, TICKS);
    let mut r = Resampler::new(1, 1.0);
    let mut out = Vec::new();
    ctl.pause_at_output(BLOCK, &mut r, 0);
    let boundary = ctl.due_qpc(BLOCK);
    pad_to_block(&mut ctl, &mut r, &mut out, BLOCK);
    ctl.resume(boundary - TICKS / 100, &mut r);
    assert!(!ctl.is_paused());
    assert_eq!(ctl.due_qpc(BLOCK), boundary);
}

#[test]
fn queued_packet_obeys_both_cutoffs_during_rapid_repause() {
    let mut ctl = DriftController::new(RATE, RATE, TICKS, TICKS);
    let mut r = Resampler::new(1, 1.0);
    let mut out = Vec::new();
    ctl.pause_at_output(BLOCK, &mut r, 0);
    pad_to_block(&mut ctl, &mut r, &mut out, BLOCK);
    let resume = 2 * TICKS;
    ctl.resume(resume, &mut r);
    ctl.pause_at_output(2 * BLOCK, &mut r, BLOCK);
    assert_eq!(
        ctl.push(stamp(100, resume - 100_000, 48), r.position(), BLOCK),
        Feed::Drop
    );
    let plan = ctl.push(stamp(1000, resume - 4_900, 1080), r.position(), BLOCK);
    assert!(
        matches!(
            plan,
            Feed::Frames {
                skip: 24,
                trim: 32,
                ..
            }
        ),
        "{plan:?}"
    );
}

#[test]
fn real_resampler_caps_the_block_with_either_phase_error_and_an_active_ramp() {
    let in_rate = 44_100.0;
    for phase_sign in [-1.0, 1.0] {
        let mut ctl = DriftController::new(in_rate, RATE, TICKS, TICKS);
        let mut r = Resampler::new(1, in_rate / RATE);
        r.set_step(ctl.nominal_step() * (1.0 + phase_sign * 0.005), 0)
            .unwrap();
        let mut out = Vec::new();
        feed(
            &mut ctl,
            &mut r,
            stamp(0, TICKS, 8000),
            &[0.25; 8000],
            &mut out,
            u64::MAX,
        );
        let next = out.len() as u64;
        let error = ctl.phase_error(r.position(), next).unwrap();
        assert!(error * phase_sign > 20.0, "phase error {error} frames");
        r.set_step(ctl.nominal_step() * (1.0 - phase_sign * 0.005), 97)
            .unwrap();
        let b = (next / BLOCK + 1) * BLOCK;
        ctl.pause_at_output(b, &mut r, next);
        pad_to_block(&mut ctl, &mut r, &mut out, b);

        // Even if the input buffer could produce more output, the cap freezes the cursor at B.
        let at_b = r.position();
        r.process_up_to(&[], 0, &mut out);
        assert_eq!(r.position(), at_b);
    }

    let mut r = Resampler::new(1, in_rate / RATE);
    let mut out = Vec::new();
    r.process_up_to(&[0.3; 1500], BLOCK, &mut out);
    assert_eq!(out.len() as u64, BLOCK);
    r.process(&[], &mut out);
    assert!(out.len() as u64 > BLOCK);
}

#[test]
fn pause_and_resume_split_straddlers_and_resume_with_fresh_pcm() {
    let mut ctl = DriftController::new(RATE, RATE, TICKS, TICKS);
    let mut r = Resampler::new(1, 1.0);
    let mut out = Vec::new();
    let b = BLOCK as usize;
    let radians = std::f64::consts::TAU * 440.0 / RATE;
    let before: Vec<_> = (0..1440)
        .map(|i| 0.5 * ((i as f64 - (b - 1) as f64) * radians).cos() as f32)
        .collect();
    feed(
        &mut ctl,
        &mut r,
        stamp(0, TICKS, 960),
        &before[..960],
        &mut out,
        BLOCK,
    );
    ctl.pause_at_output(BLOCK, &mut r, out.len() as u64);
    let paused = feed(
        &mut ctl,
        &mut r,
        stamp(960, TICKS + 200_000, 480),
        &before[960..],
        &mut out,
        BLOCK,
    );
    assert!(matches!(
        paused,
        Feed::Frames {
            skip: 0,
            trim: 416,
            ..
        }
    ));
    pad_to_block(&mut ctl, &mut r, &mut out, BLOCK);
    assert!(out[b - 24].abs() <= 0.5 * 24.0 / 96.0);

    let resume = 2 * TICKS;
    ctl.resume(resume, &mut r);
    assert_eq!(ctl.due_qpc(BLOCK), resume);
    assert_eq!(ctl.fed(), BLOCK);
    assert_eq!(
        ctl.push(stamp(0, TICKS, 480), r.position(), BLOCK),
        Feed::Drop
    );
    let mut pcm = [0.5; 480];
    for (i, sample) in pcm[96..].iter_mut().enumerate() {
        *sample = -0.5 * (i as f64 * radians).cos() as f32;
    }
    let resumed = feed(
        &mut ctl,
        &mut r,
        stamp(47_904, resume - 20_000, 480),
        &pcm,
        &mut out,
        u64::MAX,
    );
    assert!(matches!(
        resumed,
        Feed::Frames {
            silence: 0,
            skip: 96,
            trim: 0,
            ..
        }
    ));
    let seam = (out[b] - out[b - 1]).abs();
    let max_jump = out[b - 4..b + 5]
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f32::max);
    eprintln!("440 Hz pause seam jump {seam:.8}, maximum within four samples of B {max_jump:.8}");
    assert!(max_jump <= 1.25 * 0.5 / 96.0, "jump {max_jump}");
    assert!(out.len() > b + 128);
    for (i, &sample) in out[b + 128..].iter().enumerate() {
        assert!((sample - pcm[96 + 128 + i]).abs() < 0.001);
    }
}

#[test]
fn idle_padding_counts_replaced_frames_and_fades_in_the_recovered_pcm() {
    let mut ctl = DriftController::new(RATE, RATE, TICKS, TICKS);
    let mut r = Resampler::new(1, 1.0);
    let mut out = Vec::new();
    feed(
        &mut ctl,
        &mut r,
        stamp(0, TICKS, 4800),
        &[0.5; 4800],
        &mut out,
        u64::MAX,
    );
    let pad = ctl.silence_until(TICKS + TICKS / 8, r.position(), out.len() as u64);
    assert!(pad > 960 && pad < 1440);
    r.process(&vec![0.0; pad as usize], &mut out);
    assert_eq!(ctl.idle_replaced_frames(), 0);

    for i in 0..4 {
        let plan = feed(
            &mut ctl,
            &mut r,
            stamp(4800 + i * 480, TICKS + 1_000_000 + i as i64 * 100_000, 480),
            &[0.5; 480],
            &mut out,
            u64::MAX,
        );
        let before = pad.saturating_sub(i * 480);
        assert_eq!(
            plan,
            Feed::Frames {
                silence: 0,
                skip: before.min(480),
                trim: 0,
                fade_frames: if (1..480).contains(&before) { 96 } else { 0 },
            }
        );
        assert_eq!(ctl.idle_replaced_frames(), pad.min((i + 1) * 480));
    }
    let resumed = 4800 + pad as usize;
    assert!(
        out[resumed - 1..resumed + 98]
            .windows(2)
            .all(|w| (w[1] - w[0]).abs() < 0.006)
    );
    assert!(*out.last().unwrap() > 0.49);
    assert_eq!(ctl.segments(), 1);
}

#[test]
fn explicit_phase_breaks_preserve_nearby_pcm_and_fade_unavoidable_splices() {
    for offset in [20_000, 500_000, -500_000] {
        let mut ctl = DriftController::new(RATE, RATE, TICKS, TICKS);
        let mut r = Resampler::new(1, 1.0);
        let mut out = Vec::new();
        feed(
            &mut ctl,
            &mut r,
            stamp(0, TICKS, 4800),
            &[0.6; 4800],
            &mut out,
            u64::MAX,
        );
        let splice = out.len() - 1;
        ctl.push(
            ClockInput::SegmentBreak(BreakReason::PhaseStep),
            r.position(),
            out.len() as u64,
        );
        let feed = feed(
            &mut ctl,
            &mut r,
            stamp(4800, TICKS + 1_000_000 + offset, 4800),
            &[0.6; 4800],
            &mut out,
            u64::MAX,
        );
        let Feed::Frames {
            silence,
            skip,
            fade_frames,
            ..
        } = feed
        else {
            panic!("{feed:?}")
        };
        assert_eq!(ctl.segments(), 2);
        assert!(out[splice..].windows(2).all(|w| (w[1] - w[0]).abs() < 0.1));
        if offset == 20_000 {
            assert_eq!((silence, skip, fade_frames), (0, 0, 0));
            assert!(out[splice..].iter().all(|&sample| sample > 0.59));
        } else {
            let placement = if offset > 0 { (2400, 0) } else { (0, 2400) };
            assert_eq!((silence, skip), placement);
            assert!(fade_frames > 0);
            assert!(out[splice..].iter().any(|sample| sample.abs() < 0.01));
            assert!(*out.last().unwrap() > 0.59);
        }
    }
}
