//! Chooses the published picture after the hotkey original is durable.

use mdcap_capture::{FrameDecision, GpuJob, encode_jxr};
use mdcap_library::Stored;
use mdcap_model::geom::Rect;
use mdshared_text::image::Image;
use std::time::{Duration, Instant};

const CONFIRM_WAIT: Duration = Duration::from_millis(300);

pub(super) fn choose(
    stored: &Stored,
    gpu: Option<GpuJob>,
    confirmed: Instant,
    rect: Rect,
    pixels: &[u32],
    bounds: Rect,
    coverage: &[Rect],
) -> (Option<(Image, Vec<u8>)>, String) {
    let Some(gpu) = gpu else {
        return fallback("GPU step disabled or bypassed");
    };
    let late = match gpu.until(confirmed + CONFIRM_WAIT) {
        Ok(late) => late,
        Err(error) => return fallback(&error),
    };
    let diagnostic = format!(
        "worker_ms={} pointer_only={} sampled_before_confirm={}",
        late.elapsed_ms,
        late.pointer_frames,
        late.sampled_at <= confirmed
    );
    let exact = match late.decide(pixels, bounds, rect, coverage) {
        FrameDecision::Exact(exact) => exact,
        FrameDecision::Changed(count) => {
            return (
                None,
                format!("screen changed, GDI copy used: changed_pixels={count} {diagnostic}"),
            );
        }
        FrameDecision::Sdr => return fallback("selection is on SDR displays"),
        FrameDecision::Incomplete => return fallback("late display geometry did not match"),
    };
    let Some(image) = Image::new(rect.w as u32, rect.h as u32, exact.rgba) else {
        return fallback("float conversion returned invalid dimensions");
    };
    let png = match mdcap_library::png(&image).and_then(|png| {
        mdcap_library::publish_exact(stored, &png)?;
        Ok(png)
    }) {
        Ok(png) => png,
        Err(error) => return fallback(&format!("Could not publish exact.png: {error}")),
    };
    let hdr = match exact.hdr {
        None => "none: no channel above SDR white".into(),
        Some(words) => match encode_jxr(image.width, image.height, &words)
            .map_err(|error| error.to_string())
            .and_then(|jxr| {
                mdcap_library::publish_hdr(stored, &jxr).map_err(|error| error.to_string())
            }) {
            Ok(()) => "original.jxr".into(),
            Err(error) => format!("JPEG XR publication failed: {error}"),
        },
    };
    let detail = format!(
        "GPU frame used: differing_pixels={} compared_pixels={} above_white={} max_scrgb={:.4} hdr={hdr} {diagnostic}",
        exact.different, exact.compared, exact.above_white, exact.max_scrgb
    );
    (Some((image, png)), detail)
}

fn fallback(reason: &str) -> (Option<(Image, Vec<u8>)>, String) {
    (None, format!("GDI copy used: {reason}"))
}
