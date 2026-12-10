//! Windowless standby devices and desktop duplications.

use crate::{
    Capture, Clock, LiveFrame, desktop,
    flip::{Flip, frozen_texture, pump},
    gpu::{
        Deadline, ImageStatus, d3d, image, image_once_as, map_staging, matches_display, readback,
        stage, white_levels,
    },
    hdr, rebuild,
};
use mdcap_model::geom::Rect;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
    },
    core::Interface,
};

struct Output {
    output: IDXGIOutput6,
    rect: Rect,
    float: bool,
    rotation: DXGI_MODE_ROTATION,
    duplication: Option<IDXGIOutputDuplication>,
    opened: u64,
    name: [u16; 32],
}

impl Output {
    fn open(&self, dev: &ID3D11Device) -> windows::core::Result<IDXGIOutputDuplication> {
        // SAFETY: Adapter, context and output belong to the standby thread.
        unsafe {
            if self.float {
                self.output.DuplicateOutput1(
                    dev,
                    0,
                    &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM],
                )
            } else {
                self.output.DuplicateOutput(dev)
            }
        }
    }
}

struct Adapter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    outputs: Vec<Output>,
}

/// Devices and optional duplications held while the capture child sleeps.
pub struct Warm {
    factory: IDXGIFactory1,
    adapters: Vec<Adapter>,
    hold_duplication: bool,
}

impl Warm {
    /// Classifies attached outputs without creating a D3D device or duplication.
    pub fn hdr_present() -> Result<bool, String> {
        Ok(!Self::hdr_outputs()?.is_empty())
    }

    /// Returns the physical bounds of attached HDR outputs without creating a D3D device.
    pub fn hdr_outputs() -> Result<Vec<Rect>, String> {
        // SAFETY: The factory and output interfaces are local to this thread.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| e.to_string())?;
            let mut attached = false;
            let mut hdr = Vec::new();
            for i in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(i) else {
                    break;
                };
                for j in 0.. {
                    let Ok(output) = adapter.EnumOutputs(j) else {
                        break;
                    };
                    let output: IDXGIOutput6 = output.cast().map_err(|e| e.to_string())?;
                    let desc = output.GetDesc1().map_err(|e| e.to_string())?;
                    if desc.AttachedToDesktop.as_bool() {
                        attached = true;
                        if desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
                            hdr.push(desktop::physical(desc.DesktopCoordinates));
                        }
                    }
                }
            }
            if attached {
                Ok(hdr)
            } else {
                Err("No attached output".into())
            }
        }
    }

    /// Opens devices for the attached outputs without creating a window.
    pub fn new(hold_duplication: bool) -> Result<Self, String> {
        Self::new_unless(hold_duplication, &AtomicBool::new(false))
    }

    /// Like [`Warm::new`], but stops before opening a duplication once `abandoned` is set, so a
    /// build nobody will use never holds an output another duplication in this process needs.
    pub fn new_unless(hold_duplication: bool, abandoned: &AtomicBool) -> Result<Self, String> {
        Self::build(hold_duplication, abandoned, false)?.ok_or_else(|| "No attached output".into())
    }

    /// Classifies all attached outputs before creating any device or duplication.
    pub fn hdr_only_unless(abandoned: &AtomicBool) -> Result<Option<Self>, String> {
        Self::build(true, abandoned, true)
    }

    fn build(
        hold_duplication: bool,
        abandoned: &AtomicBool,
        hdr_only: bool,
    ) -> Result<Option<Self>, String> {
        // SAFETY: Per-monitor awareness applies to this thread. DXGI owns the queried interfaces.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| e.to_string())?;
            let mut topology = Vec::new();
            for index in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(index) else {
                    break;
                };
                let mut outputs = Vec::new();
                for index in 0.. {
                    let Ok(output) = adapter.EnumOutputs(index) else {
                        break;
                    };
                    let output: IDXGIOutput6 = output.cast().map_err(|e| e.to_string())?;
                    let desc = output.GetDesc1().map_err(|e| e.to_string())?;
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let rect = desktop::physical(desc.DesktopCoordinates);
                    outputs.push(Output {
                        output,
                        rect,
                        name: desc.DeviceName,
                        float: desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
                        rotation: desc.Rotation,
                        duplication: None,
                        opened: 0,
                    });
                }
                if outputs.is_empty() {
                    continue;
                }
                topology.push((adapter, outputs));
            }
            if topology.is_empty() {
                return Err("No attached output".into());
            }
            if hdr_only
                && !topology
                    .iter()
                    .any(|(_, outputs)| outputs.iter().any(|output| output.float))
            {
                return Ok(None);
            }
            let mut adapters = Vec::new();
            let clock = Clock::new().map_err(|e| e.to_string())?;
            for (adapter, mut outputs) in topology {
                if abandoned.load(Ordering::Acquire) {
                    return Err("Standby GPU build abandoned".into());
                }
                let (device, context) = d3d(&adapter)?;
                if hold_duplication {
                    for output in &mut outputs {
                        if abandoned.load(Ordering::Acquire) {
                            return Err("Standby GPU build abandoned".into());
                        }
                        output.duplication = Some(output.open(&device).map_err(|e| e.to_string())?);
                        output.opened = clock.now();
                    }
                }
                adapters.push(Adapter {
                    device,
                    context,
                    outputs,
                });
            }
            if adapters.is_empty() {
                return Err("No attached output".into());
            }
            Ok(Some(Self {
                factory,
                adapters,
                hold_duplication,
            }))
        }
    }

    /// Whether any held output is in HDR. SDR shots keep the GDI picture.
    pub fn has_hdr(&self) -> bool {
        self.adapters
            .iter()
            .any(|adapter| adapter.outputs.iter().any(|output| output.float))
    }

    /// Takes the desktop image already available at the key, without waiting for a new one.
    /// Each image is copied into its own staging texture and its frame and duplication are
    /// released before this returns, so a later duplication of the same output can open while
    /// the copy is read. The one-shot standby is consumed. Set `cancel` to stop between outputs.
    pub fn freeze(
        self,
        clock: Clock,
        key: u64,
        cancel: &AtomicBool,
    ) -> Result<KeyFrame, KeyFrameError> {
        // SAFETY: Output coordinates are compared in physical pixels on this (helper) thread.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        desktop::check_input_desktop().map_err(KeyFrameError::from_native)?;
        // SAFETY: The factory is live and used synchronously on this thread.
        if !unsafe { self.factory.IsCurrent() }.as_bool() {
            return Err(KeyFrameError::LostDetail(
                "DXGI factory is no longer current",
            ));
        }
        let mut outputs = Vec::new();
        for adapter in self.adapters {
            for output in adapter.outputs {
                if cancel.load(Ordering::Acquire) {
                    return Err(KeyFrameError::Failed("held frame acquire cancelled".into()));
                }
                let rect = output.rect;
                let rotation = output.rotation;
                let hdr_name = output.float.then_some(output.name);
                let staged = (|| {
                    let duplication = output
                        .duplication
                        .ok_or(KeyFrameError::LostDetail("duplication missing"))?;
                    // SAFETY: The queried output is live and owned by this worker.
                    let desc =
                        unsafe { output.output.GetDesc1() }.map_err(KeyFrameError::from_native)?;
                    if !desc.AttachedToDesktop.as_bool()
                        || desktop::physical(desc.DesktopCoordinates) != rect
                        || desc.Rotation != rotation
                        || (desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
                            != output.float
                    {
                        return Err(KeyFrameError::LostDetail("output description changed"));
                    }
                    let status =
                        image_once_as(&duplication, 0, true).map_err(KeyFrameError::from_native)?;
                    let image = match status {
                        ImageStatus::Image(frame, presented) => Some((frame, presented)),
                        ImageStatus::Empty | ImageStatus::PointerOnly => None,
                    };
                    let frame = at_key(image, key, output.opened)?;
                    let format = if output.float {
                        DXGI_FORMAT_R16G16B16A16_FLOAT
                    } else {
                        DXGI_FORMAT_B8G8R8A8_UNORM
                    };
                    matches_display(&frame.texture, rect, rotation, format)
                        .map_err(KeyFrameError::Failed)?;
                    let staging = stage(&adapter.device, &adapter.context, &frame.texture)
                        .map_err(KeyFrameError::from_native)?;
                    frame.release().map_err(KeyFrameError::from_native)?;
                    drop(duplication);
                    Ok(staging)
                })();
                let (staging, error) = match staged {
                    Ok(staging) => (Some(staging), None),
                    Err(error) => (None, Some(error)),
                };
                outputs.push(KeyOutput {
                    staging,
                    error,
                    context: adapter.context.clone(),
                    rect,
                    rotation,
                    hdr_name,
                });
            }
        }
        Ok(KeyFrame {
            outputs,
            acquired: clock.now(),
        })
    }

    /// Copies the acquired GPU texture and shows it directly through a flip chain.
    pub fn capture(&mut self, clock: Clock, key: u64) -> Result<(u32, u32), String> {
        let cancel = AtomicBool::new(false);
        let time = Deadline {
            start: Instant::now(),
            cancel: &cancel,
        };
        let mut frozen = Vec::new();
        for adapter in &mut self.adapters {
            for output in &mut adapter.outputs {
                if output.rotation != DXGI_MODE_ROTATION_IDENTITY {
                    return Err("The flip experiment requires unrotated outputs".into());
                }
                let duplication = match &output.duplication {
                    Some(held) => held.clone(),
                    None => output.open(&adapter.device).map_err(|e| e.to_string())?,
                };
                let mut pointer_frames = 0;
                let frame = match image(&duplication, &time, &mut pointer_frames) {
                    Ok(frame) => frame,
                    Err(error) => {
                        output.duplication = None;
                        return Err(error);
                    }
                };
                let (texture, desc) =
                    frozen_texture(&adapter.device, &adapter.context, &frame.texture)
                        .map_err(|e| e.to_string())?;
                drop(frame);
                if self.hold_duplication {
                    output.duplication = Some(duplication);
                }
                frozen.push((
                    output.rect,
                    desc.Format,
                    texture,
                    &adapter.device,
                    &adapter.context,
                ));
            }
        }
        let pixels = clock.ms(key, clock.now());
        let mut windows = Vec::new();
        for (rect, format, texture, device, context) in frozen {
            let window =
                Flip::new(&self.factory, device, rect, format, true).map_err(|e| e.to_string())?;
            window.copy(context, &texture).map_err(|e| e.to_string())?;
            window.show().map_err(|e| e.to_string())?;
            windows.push(window);
        }
        let visible = clock.ms(key, clock.now());
        let hold = Instant::now();
        while hold.elapsed() < Duration::from_millis(70) {
            pump();
            thread::sleep(Duration::from_millis(5));
        }
        Ok((pixels, visible))
    }
}

/// A complete desktop image acquired from the sleeping child's duplications at the hotkey.
pub struct KeyFrame {
    outputs: Vec<KeyOutput>,
    /// Performance counter when the last output was acquired.
    pub acquired: u64,
}

struct KeyOutput {
    staging: Option<ID3D11Texture2D>,
    error: Option<KeyFrameError>,
    context: ID3D11DeviceContext,
    rect: Rect,
    rotation: DXGI_MODE_ROTATION,
    hdr_name: Option<[u16; 32]>,
}

/// A held duplication could not supply the key image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyFrameError {
    /// No desktop image was available at the key.
    NoFrame,
    /// The device, duplication or display topology changed.
    Lost,
    /// A more specific topology or duplication loss.
    LostDetail(&'static str),
    /// Another acquisition failure.
    Failed(String),
}

impl KeyFrameError {
    fn from_native(error: windows::core::Error) -> Self {
        match error.code() {
            DXGI_ERROR_ACCESS_LOST => Self::LostDetail("DXGI access lost"),
            DXGI_ERROR_DEVICE_REMOVED => Self::LostDetail("DXGI device removed"),
            DXGI_ERROR_DEVICE_RESET => Self::LostDetail("DXGI device reset"),
            DXGI_ERROR_SESSION_DISCONNECTED => Self::LostDetail("DXGI session disconnected"),
            _ => Self::Failed(error.to_string()),
        }
    }
}

impl std::fmt::Display for KeyFrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoFrame => f.write_str("no desktop image available at the key"),
            Self::Lost => f.write_str("held duplication or display topology changed"),
            Self::LostDetail(reason) => f.write_str(reason),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

fn at_key<T>(image: Option<(T, u64)>, key: u64, opened: u64) -> Result<T, KeyFrameError> {
    match image {
        Some((frame, presented))
            if (presented != 0 && presented <= key)
                || (presented == 0 && opened != 0 && opened <= key) =>
        {
            Ok(frame)
        }
        _ => Err(KeyFrameError::NoFrame),
    }
}

impl KeyFrame {
    /// Display bounds represented by this staged frame.
    pub fn bounds(&self) -> Vec<Rect> {
        self.outputs.iter().map(|output| output.rect).collect()
    }

    /// Per-output failures retained for selection-time decisions.
    pub fn failures(&self) -> Vec<(Rect, bool, KeyFrameError)> {
        self.outputs
            .iter()
            .filter_map(|output| {
                output
                    .error
                    .clone()
                    .map(|error| (output.rect, output.hdr_name.is_some(), error))
            })
            .collect()
    }

    /// Rejects a partial or obsolete desktop before opening the captured picture.
    pub fn matches(&self, displays: &[Rect]) -> bool {
        self.outputs.len() == displays.len()
            && displays
                .iter()
                .all(|rect| self.outputs.iter().any(|output| output.rect == *rect))
    }

    /// Reads the staged images without sampling the desktop again. No duplication is held.
    /// Call after the recovery copy is durable, on a thread that may outlive its caller: `cancel`
    /// stops it at the next deadline checkpoint. The caller transfers exclusive use of the
    /// immediate contexts here.
    pub fn read(self, cancel: &AtomicBool) -> Result<Vec<LiveFrame>, String> {
        let displays = self.bounds();
        self.read_selected(&displays, cancel)
    }

    /// Reads only requested displays while retaining the staged frame for later selections.
    pub fn read_selected(
        &self,
        displays: &[Rect],
        cancel: &AtomicBool,
    ) -> Result<Vec<LiveFrame>, String> {
        let time = Deadline {
            start: Instant::now(),
            cancel,
        };
        let whites = self
            .outputs
            .iter()
            .any(|output| {
                displays.contains(&output.rect)
                    && output.hdr_name.is_some()
                    && output.staging.is_some()
            })
            .then(white_levels)
            .unwrap_or_default();
        let mut frames = Vec::with_capacity(self.outputs.len());
        for output in &self.outputs {
            if !displays.contains(&output.rect) {
                continue;
            }
            let KeyOutput {
                staging,
                context,
                rect,
                rotation,
                hdr_name,
                error: _,
            } = output;
            if hdr_name.is_none() {
                frames.push(LiveFrame {
                    bounds: *rect,
                    bgra: Vec::new(),
                    rgba: Vec::new(),
                    white: 1.0,
                    hdr: false,
                });
                continue;
            }
            let Some(staging) = staging else {
                frames.push(LiveFrame {
                    bounds: *rect,
                    bgra: Vec::new(),
                    rgba: Vec::new(),
                    white: 1.0,
                    hdr: hdr_name.is_some(),
                });
                continue;
            };
            if let Some(name) = hdr_name {
                let white = whites
                    .iter()
                    .find(|(display, _)| *display == *name)
                    .map(|(_, white)| *white)
                    .ok_or("DisplayConfig did not supply the SDR white level")?;
                let rgba = map_staging(context, staging, *rotation, &time)?;
                frames.push(LiveFrame::from_float(*rect, rgba, white, true));
            } else {
                let bgra = map_staging(context, staging, *rotation, &time)?;
                frames.push(LiveFrame {
                    hdr: false,
                    bounds: *rect,
                    bgra,
                    rgba: Vec::new(),
                    white: 1.0,
                });
            }
        }
        Ok(frames)
    }
}

/// Measures the native GDI versus FP16 response and a changing patch at known colours.
pub fn fp16_fixture() -> Result<String, String> {
    let warm = Warm::new(false)?;
    let (adapter, output) = warm
        .adapters
        .iter()
        .find_map(|a| {
            a.outputs
                .iter()
                .find(|o| o.float && o.rotation == DXGI_MODE_ROTATION_IDENTITY)
                .map(|o| (a, o))
        })
        .ok_or("No unrotated HDR output")?;
    let white = white_levels()
        .into_iter()
        .find(|(name, _)| *name == output.name)
        .map(|(_, white)| white)
        .ok_or("SDR white level unavailable")?;
    let rect = Rect::new(output.rect.x + 24, output.rect.bottom() - 160, 256, 96);
    let clock = Clock::new().map_err(|e| e.to_string())?;
    let card = [[51, 51, 51], [65, 81, 99], [120, 72, 117], [235, 235, 235]];
    let ordinary = Rect::new(168, 62, 32, 32);
    let ordinary_desktop = ordinary.translate(rect.x, rect.y);
    let still_page = |x: i32, y: i32| (200..248).contains(&x) && (12..32).contains(&y);
    let expected = |x: i32, y: i32, blink: bool| {
        if ordinary.contains(mdcap_model::geom::Pt::new(x, y)) {
            [45, 225, 45]
        } else if still_page(x, y) {
            if x < 216 {
                [224; 3]
            } else if x < 232 {
                [0, 102, 204]
            } else {
                [255; 3]
            }
        } else if (24..40).contains(&x) && (20..64).contains(&y) {
            if blink { card[0] } else { card[2] }
        } else if (128..144).contains(&x) && (20..64).contains(&y) {
            if blink { card[1] } else { [255; 3] }
        } else if x > 215 {
            [252; 3]
        } else {
            card[(x / 64) as usize]
        }
    };
    let frame = |blink| {
        (0..rect.h)
            .flat_map(|y| {
                (0..rect.w).flat_map(move |x| {
                    let [r, g, b] =
                        expected(x, y, blink).map(|c| hdr::to_half(hdr::linear(c) * white));
                    [r, g, b, 0x3c00]
                })
            })
            .collect::<Vec<_>>()
    };
    let flip = Flip::new(
        &warm.factory,
        &adapter.device,
        rect,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        false,
    )
    .map_err(|e| e.to_string())?;
    flip.pixels(&adapter.context, rect.w as u32, &frame(false))
        .map_err(|e| e.to_string())?;
    flip.show().map_err(|e| e.to_string())?;
    let sdr = crate::Witness::new(ordinary_desktop).map_err(|e| e.to_string())?;
    crate::flip::pump();
    // SAFETY: Wait for the fixture and ordinary SDR swatch to be composed.
    unsafe {
        windows::Win32::Graphics::Dwm::DwmFlush().map_err(|e| e.to_string())?;
    }
    let a = Capture::take_rect(clock, rect).map_err(|e| e.to_string())?;
    a.flush(clock).map_err(|e| e.to_string())?;
    let dup = output.open(&adapter.device).map_err(|e| e.to_string())?;
    // Drive the late sample by presenting a new colour before acquiring.
    let cancel = AtomicBool::new(false);
    let time = Deadline {
        start: Instant::now(),
        cancel: &cancel,
    };
    let mut pointers = 0;
    flip.pixels(&adapter.context, rect.w as u32, &frame(true))
        .map_err(|e| e.to_string())?;
    flip.show().map_err(|e| e.to_string())?;
    let acquired = image(&dup, &time, &mut pointers)?;
    let b = Capture::take_rect(clock, rect).map_err(|e| e.to_string())?;
    b.flush(clock).map_err(|e| e.to_string())?;
    let pixels = readback(
        &adapter.device,
        &adapter.context,
        &acquired.texture,
        output.rect,
        DXGI_MODE_ROTATION_IDENTITY,
        &time,
    )?;
    drop(acquired);
    drop(sdr);
    drop(flip);
    let table = hdr::srgb_table(white);
    let mut gpu = Vec::new();
    let mut late_wrong = 0;
    for y in 0..rect.h {
        let start =
            (((rect.y - output.rect.y + y) * output.rect.w + rect.x - output.rect.x) * 4) as usize;
        for (x, p) in pixels[start..start + rect.w as usize * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
        {
            let c = [
                table[p[0] as usize],
                table[p[1] as usize],
                table[p[2] as usize],
            ];
            late_wrong += usize::from(c != expected(x as i32, y, true));
            gpu.push(rebuild::pack(c));
        }
    }
    let rebuilt = rebuild::rebuild(
        rect,
        a.pixels(),
        b.pixels(),
        &gpu,
        &[ordinary_desktop, rect],
        white,
        || true,
    )
    .ok_or("Fixture reconstruction failed")?;
    let mut incorrect = 0;
    let mut unclipped_errors = 0;
    let mut max_unclipped_error = 0;
    let mut ordinary_delta = 0_u8;
    let mut still_page_mismatches = 0;
    for (i, &p) in rebuilt.rgb.iter().enumerate() {
        let target = expected(i as i32 % rect.w, i as i32 / rect.w, false);
        let actual = rebuild::rgb(p);
        incorrect += usize::from(target != actual);
        if rebuilt.clipped[i] == 0 && target != actual {
            unclipped_errors += 1;
            for (a, b) in actual.into_iter().zip(target) {
                max_unclipped_error = max_unclipped_error.max(a.abs_diff(b));
            }
        }
        let pt = mdcap_model::geom::Pt::new(i as i32 % rect.w, i as i32 / rect.w);
        if still_page(pt.x, pt.y) {
            still_page_mismatches += usize::from(target != actual);
        }
        if ordinary.contains(pt) {
            for (c, key) in actual.into_iter().zip(rebuild::rgb(a.pixels()[i])) {
                ordinary_delta = ordinary_delta.max(c.abs_diff(key));
            }
        }
    }
    let counts = rebuilt.counts();
    let samples = [8, 72, 136, 200].map(|i| rebuild::rgb(a.pixels()[i]));
    let recomposited = Clock::new().map_err(|e| e.to_string())?;
    let mut bitmap = Vec::with_capacity(rebuilt.rgb.len() * 4);
    for &colour in &rebuilt.rgb {
        bitmap.extend_from_slice(&(colour | 0xff00_0000).to_le_bytes());
    }
    let overlay = crate::Overlay::open(&a, &[rect], clock, crate::EarlyKeys::register(false))
        .map_err(|e| e.to_string())?;
    let paint = recomposited.now();
    overlay
        .repaint(rect, &[rect], &bitmap)
        .map_err(|e| e.to_string())?;
    let repaint = recomposited.us(paint, recomposited.now());
    let key_to_repaint = clock.ms(a.held, clock.now());
    drop(overlay);
    let information = format!(
        "white_ratio={white} known={card:?} gdi={samples:?} converted_mismatches={late_wrong} rebuilt_mismatches={incorrect} still_page_mismatches={still_page_mismatches} unclipped_errors={unclipped_errors} max_unclipped_error={max_unclipped_error} ordinary_delta={ordinary_delta} fixture_repaint_us={repaint} fixture_capture_to_repaint_ms={key_to_repaint} counts={counts:?} profiles={:?}",
        rebuilt.profiles
    );
    if late_wrong != 0 || still_page_mismatches != 0 || max_unclipped_error > 1 {
        return Err(information);
    }
    Ok(information)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live: after the first held acquire, every duplication is released so the rebuild path
    /// can open the outputs again, including when the frame's timestamp is unproven.
    #[test]
    fn first_held_acquire_on_a_static_desktop_then_release_lets_the_rebuild_duplicate() {
        if let Some((idle, Some(limit))) = crate::gpu::display_idle_ms()
            && idle >= limit
        {
            // DWM composes nothing for a sleeping display, so there is no first frame to take.
            eprintln!("SKIP: display idle timeout passed ({idle} ms idle, limit {limit} ms)");
            return;
        }
        let warm = match Warm::new(true) {
            Ok(warm) => warm,
            Err(error) => {
                eprintln!("SKIP: no duplicable desktop output ({error})");
                return;
            }
        };
        let outputs: Vec<_> = warm
            .adapters
            .iter()
            .flat_map(|adapter| {
                adapter
                    .outputs
                    .iter()
                    .map(|output| Output {
                        output: output.output.clone(),
                        rect: output.rect,
                        float: output.float,
                        rotation: output.rotation,
                        duplication: None,
                        opened: output.opened,
                        name: output.name,
                    })
                    .zip(std::iter::repeat(adapter.device.clone()))
            })
            .collect();
        // While held, this process cannot open a second duplication of the same output.
        let (output, device) = &outputs[0];
        assert!(output.open(device).is_err());
        // A sleeping child: the duplications stay unacquired for a while before the key.
        thread::sleep(Duration::from_millis(150));
        let clock = Clock::new().unwrap();
        // The key is not limiting here: the test is whether the first acquire carries an image.
        let frame = match warm.freeze(clock, u64::MAX, &AtomicBool::new(false)) {
            Ok(frame) => frame,
            Err(KeyFrameError::NoFrame) => {
                for (output, device) in &outputs {
                    assert!(output.open(device).is_ok());
                }
                return;
            }
            Err(error) => panic!("first held acquire: {error}"),
        };
        assert_eq!(frame.outputs.len(), outputs.len());
        let reopened: Vec<_> = outputs
            .iter()
            .map(|(output, device)| {
                output
                    .open(device)
                    .unwrap_or_else(|error| panic!("rebuild duplication after release: {error}"))
            })
            .collect();
        let frames = frame.read(&AtomicBool::new(false)).unwrap();
        drop(reopened);
        for (frame, (output, _)) in frames.iter().zip(&outputs) {
            assert_eq!(frame.bounds, output.rect);
            if frame.bgra.is_empty() {
                continue;
            }
            assert_eq!(
                frame.bgra.len(),
                (output.rect.w * output.rect.h * 4) as usize
            );
            assert_eq!(frame.rgba.is_empty(), !output.float);
            assert!(
                frame
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[..3] != [0, 0, 0])
            );
        }
    }

    #[test]
    fn a_cancelled_freeze_stops_and_releases_the_duplications() {
        let Ok(warm) = Warm::new(true) else {
            eprintln!("SKIP: no duplicable desktop output");
            return;
        };
        let adapter = &warm.adapters[0];
        let output = Output {
            duplication: None,
            output: adapter.outputs[0].output.clone(),
            ..adapter.outputs[0]
        };
        let device = adapter.device.clone();
        let clock = Clock::new().unwrap();
        let result = warm.freeze(clock, u64::MAX, &AtomicBool::new(true));
        assert!(matches!(result, Err(KeyFrameError::Failed(_))));
        assert!(output.open(&device).is_ok());
    }

    #[test]
    fn only_an_image_presented_at_or_before_the_key_can_be_used() {
        assert_eq!(
            at_key(Some(("already composed", 100)), 100, 90),
            Ok("already composed")
        );
        assert_eq!(
            at_key(Some(((), 101)), 100, 90),
            Err(KeyFrameError::NoFrame)
        );
        assert_eq!(at_key(Some(((), 0)), 100, 101), Err(KeyFrameError::NoFrame));
        assert_eq!(at_key(Some(((), 0)), 100, 100), Ok(()));
        assert_eq!(at_key(Some(((), 0)), 100, 0), Err(KeyFrameError::NoFrame));
        assert_eq!(at_key::<()>(None, 100, 90), Err(KeyFrameError::NoFrame));
    }

    #[test]
    fn invalidated_duplication_and_device_errors_are_reported_as_loss() {
        for code in [
            DXGI_ERROR_ACCESS_LOST,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_SESSION_DISCONNECTED,
        ] {
            assert!(matches!(
                KeyFrameError::from_native(windows::core::Error::from_hresult(code)),
                KeyFrameError::LostDetail(_)
            ));
        }
        assert!(matches!(
            KeyFrameError::from_native(windows::core::Error::from_hresult(DXGI_ERROR_INVALID_CALL)),
            KeyFrameError::Failed(_)
        ));
    }
}
