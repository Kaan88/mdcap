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
        ctl.pause_at_output(b);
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
#[should_panic(expected = "resume precedes the pause boundary")]
fn resume_rejects_a_tick_before_the_block_boundary() {
    let mut ctl = DriftController::new(RATE, RATE, TICKS, TICKS);
    let mut r = Resampler::new(1, 1.0);
    ctl.pause_at_output(BLOCK);
    ctl.resume(ctl.due_qpc(BLOCK) - 1, &mut r);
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
        ctl.pause_at_output(b);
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
    feed(
        &mut ctl,
        &mut r,
        stamp(0, TICKS, 960),
        &[0.6; 960],
        &mut out,
        BLOCK,
    );
    ctl.pause_at_output(BLOCK);
    let paused = feed(
        &mut ctl,
        &mut r,
        stamp(960, TICKS + 200_000, 480),
        &[0.6; 480],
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
    assert!(out[BLOCK as usize - 1] > 0.25);

    let resume = 2 * TICKS;
    ctl.resume(resume, &mut r);
    assert_eq!(ctl.due_qpc(BLOCK), resume);
    assert_eq!(ctl.fed(), BLOCK);
    assert_eq!(
        ctl.push(stamp(0, TICKS, 480), r.position(), BLOCK),
        Feed::Drop
    );
    let mut pcm = [-0.6; 480];
    pcm[..96].fill(0.6);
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
    assert!(out[BLOCK as usize..].iter().all(|&sample| sample < -0.25));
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
