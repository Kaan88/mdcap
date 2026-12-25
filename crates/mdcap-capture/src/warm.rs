//! Windowless standby devices and desktop duplications.

use crate::{
    Capture, Clock, LiveFrame, desktop,
    flip::{Flip, frozen_texture, pump},
    gpu::{
        Deadline, ImageStatus, d3d, image, image_once, image_once_phased, map_staging,
        matches_display, readback, stage, white_levels,
    },
    hdr, rebuild,
    rebuild::{TileHashes, tile_hashes},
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
    /// The standby start's copy and the GDI tile hashes it was taken between, with its
    /// present time.
    primed: Option<((ID3D11Texture2D, TileHashes), u64)>,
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

/// The longest the standby start may wait, over all HDR outputs, for an image to copy.
const PRIME_LIMIT: Duration = Duration::from_millis(100);
/// Set (to anything) in the standby child's environment to prime without copying.
const PRIME_ACQUIRE_ONLY: &str = "MDCAP_PRIME_ACQUIRE_ONLY";
/// The longest single wait inside [`PRIME_LIMIT`], so an abandoned build stops soon.
const PRIME_SLICE: u32 = 20;

/// Takes one desktop image at standby start, off the hotkey path: acquire, release a
/// pointer-only frame, acquire again with a timeout, until a real image arrives or `limit`
/// passes. `keep` copies the image while it is acquired; it is released before this returns.
/// Nothing runs afterwards: no timer, no thread, no idle acquisition.
fn prime<F, C>(
    limit: Duration,
    elapsed: impl Fn() -> Duration,
    abandoned: &AtomicBool,
    phase: &mut dyn FnMut(&str),
    mut acquire: impl FnMut(u32, &mut dyn FnMut(&str)) -> Option<ImageStatus<F>>,
    keep: impl FnOnce(&F) -> Option<C>,
    release: impl FnOnce(F) -> bool,
) -> Option<(C, u64)> {
    let mut first = true;
    loop {
        if abandoned.load(Ordering::Acquire) {
            return None;
        }
        let left = limit.saturating_sub(elapsed());
        // The first call takes what is already queued (on this PC a pointer-only frame).
        let wait = if first {
            0
        } else {
            left.as_millis().min(u128::from(PRIME_SLICE)) as u32
        };
        if left.is_zero() || (!first && wait == 0) {
            return None;
        }
        first = false;
        match acquire(wait, phase)? {
            ImageStatus::Empty | ImageStatus::PointerOnly | ImageStatus::Unclear => {}
            ImageStatus::Image(frame, presented) => {
                phase("read");
                let copy = keep(&frame);
                phase("release");
                let released = release(frame);
                return copy.filter(|_| released).map(|copy| (copy, presented));
            }
        }
    }
}

/// Hashes the tiles of `rect` in a GDI copy of the screen taken now.
fn screen_tiles(clock: Clock, rect: Rect) -> Option<TileHashes> {
    let copy = Capture::take_rect(clock, rect).ok()?;
    copy.flush(clock).ok()?;
    tile_hashes(rect, rect, copy.pixels())
}

/// Keeps a startup copy only when the GDI picture was the same in every tile just before the
/// acquisition and just after the copy: then the copy shows that picture, and the key's GDI
/// original must match these hashes for the copy to stand for the key. Both are GDI, so the
/// comparison is exact and independent of how HDR composition differs from GDI composition.
fn settle<T>(
    before: Option<TileHashes>,
    copy: Option<(T, u64)>,
    after: Option<TileHashes>,
) -> Option<((T, TileHashes), u64)> {
    let (copy, presented) = copy?;
    let (before, after) = (before?, after?);
    (before.differing(&after)?.0 == 0).then_some(((copy, before), presented))
}

/// What vouches for a staged key image: a frame acquired at the key, or the startup copy's
/// tile hashes, which the GDI original at the key must match.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Proof<T> {
    Fresh,
    Tiles(T),
}

/// Stages the picked image. Only a frame presented by the key is [`Proof::Fresh`]; a staged
/// copy carries its tile hashes, so the caller checks every image not taken at the key.
fn stage_pick<F, C, T, S, E>(
    pick: KeyPick<F, (C, T)>,
    fresh: impl FnOnce(F) -> Result<S, E>,
    copy: impl FnOnce(C) -> Result<S, E>,
    none: E,
) -> Result<(S, Proof<T>), E> {
    match pick {
        KeyPick::Fresh(frame) => Ok((fresh(frame)?, Proof::Fresh)),
        KeyPick::Copy((image, tiles)) => Ok((copy(image)?, Proof::Tiles(tiles))),
        KeyPick::AfterKey | KeyPick::Unclear | KeyPick::CopyAfterKey | KeyPick::NoCopy => Err(none),
    }
}

/// Builds every adapter (its device and duplications) before priming any, so creating a later
/// adapter's device never spends the prime's shared bound. A build error stops before any prime.
fn build_then_prime<T, B, C: ?Sized>(
    topology: Vec<T>,
    context: &mut C,
    mut build: impl FnMut(&mut C, T) -> Result<B, String>,
    mut prime: impl FnMut(&mut C, &mut B),
) -> Result<Vec<B>, String> {
    let mut built = Vec::with_capacity(topology.len());
    for item in topology {
        built.push(build(context, item)?);
    }
    for item in &mut built {
        prime(context, item);
    }
    Ok(built)
}

/// Copies an acquired FP16 desktop image into a texture of our own.
fn copy_image(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    image: &ID3D11Texture2D,
    rect: Rect,
    rotation: DXGI_MODE_ROTATION,
) -> Option<ID3D11Texture2D> {
    matches_display(image, rect, rotation, DXGI_FORMAT_R16G16B16A16_FLOAT).ok()?;
    // SAFETY: The image stays acquired until after Flush; both resources belong to `device`.
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        image.GetDesc(&mut desc);
        let desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: 0,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            ..desc
        };
        let mut copy = None;
        device.CreateTexture2D(&desc, None, Some(&mut copy)).ok()?;
        let copy = copy?;
        context.CopyResource(&copy, image);
        context.Flush();
        Some(copy)
    }
}

/// Process private bytes and this process's local (dedicated) and non-local (shared) GPU
/// memory use, for the profile line.
fn memory_use(adapter: &IDXGIAdapter1) -> Option<[i64; 3]> {
    // SAFETY: The adapter is live; QueryVideoMemoryInfo writes the local structures.
    unsafe {
        let adapter: IDXGIAdapter3 = adapter.cast().ok()?;
        let mut gpu = [0; 2];
        for (used, group) in gpu.iter_mut().zip([
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
            DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
        ]) {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            adapter.QueryVideoMemoryInfo(0, group, &mut info).ok()?;
            *used = info.CurrentUsage as i64;
        }
        let (private, _) = desktop::process_usage(std::process::id()).ok()?;
        Some([private as i64, gpu[0], gpu[1]])
    }
}

type Memory = Option<([i64; 3], [i64; 3])>;

/// Adds the change between two [`memory_use`] samples to a running total.
fn add(total: Option<[i64; 3]>, change: Memory) -> Option<[i64; 3]> {
    let (before, after) = change?;
    let mut total = total.unwrap_or_default();
    for ((sum, b), a) in total.iter_mut().zip(before).zip(after) {
        *sum += a - b;
    }
    Some(total)
}

/// What the standby start's image copy cost, reported with the key-time decision.
#[derive(Clone, Copy, Debug, Default)]
struct PrimeCost {
    /// Wall time of every prime, waits and GDI copies included, of the copies alone and of
    /// the GDI copies around them.
    us: u64,
    copy_us: u64,
    gdi_us: u64,
    /// HDR outputs with a startup copy kept, and HDR outputs tried.
    copied: u32,
    tried: u32,
    /// Copies dropped because the GDI picture changed around them (or could not be taken).
    unsettled: u32,
    /// The prime only acquired and released (measurement switch), with no copy kept.
    acquire_only: bool,
    /// Process private bytes, local and non-local GPU bytes added over the whole prime and by
    /// the copies alone (MDCAP_PROFILE only).
    memory: Option<[i64; 3]>,
    copy_memory: Option<[i64; 3]>,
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
    prime: PrimeCost,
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

    /// Returns the physical bounds of the attached outputs that are certainly SDR, without
    /// creating a D3D device. Any failure returns nothing, so no output counts as SDR.
    pub(crate) fn sdr_outputs(keep_going: impl Fn() -> bool) -> Option<Vec<Rect>> {
        // SAFETY: The factory and output interfaces are local to this thread.
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut sdr = Vec::new();
            for i in 0..64 {
                let Ok(adapter) = factory.EnumAdapters1(i) else {
                    break;
                };
                for j in 0..64 {
                    if !keep_going() {
                        return None;
                    }
                    let Ok(output) = adapter.EnumOutputs(j) else {
                        break;
                    };
                    let output: IDXGIOutput6 = output.cast().ok()?;
                    let desc = output.GetDesc1().ok()?;
                    if desc.AttachedToDesktop.as_bool()
                        && desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
                    {
                        sdr.push(desktop::physical(desc.DesktopCoordinates));
                    }
                }
            }
            Some(sdr)
        }
    }

    /// Opens devices for the attached outputs without creating a window.
    pub fn new(hold_duplication: bool) -> Result<Self, String> {
        Self::new_unless(hold_duplication, &AtomicBool::new(false))
    }

    /// Like [`Warm::new`], but stops before opening a duplication once `abandoned` is set, so a
    /// build nobody will use never holds an output another duplication in this process needs.
    pub fn new_unless(hold_duplication: bool, abandoned: &AtomicBool) -> Result<Self, String> {
        Self::build(hold_duplication, abandoned, false, &mut |_| {})?
            .ok_or_else(|| "No attached output".into())
    }

    /// The sleeping standby: classifies all attached outputs before creating any device or
    /// duplication, then copies one current image of each HDR output (see [`Warm::freeze`]).
    /// `phase` names each native step for the crash marker before it runs.
    pub fn hdr_only_unless(
        abandoned: &AtomicBool,
        phase: &mut dyn FnMut(&str),
    ) -> Result<Option<Self>, String> {
        Self::build(true, abandoned, true, phase)
    }

    fn build(
        hold_duplication: bool,
        abandoned: &AtomicBool,
        hdr_only: bool,
        phase: &mut dyn FnMut(&str),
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
                        primed: None,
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
            let profile = std::env::var_os("MDCAP_PROFILE").is_some();
            let mut cost = PrimeCost::default();
            let clock = Clock::new().map_err(|e| e.to_string())?;
            // Measurement only (docs/gpu-standby-held-measure.ps1 -AcquireOnly): prime by
            // acquire and release, with no texture and no GDI copies, to compare its fresh rate
            // and memory with the copy's. Unset, the standby copies as described.
            let acquire_only = std::env::var_os(PRIME_ACQUIRE_ONLY).is_some();
            cost.acquire_only = acquire_only;
            // The bound covers the time spent waiting in `prime`, not the GDI copies around it.
            let mut spent = Duration::ZERO;
            let built = build_then_prime(
                topology,
                phase,
                |phase, (adapter, mut outputs)| {
                    if abandoned.load(Ordering::Acquire) {
                        return Err("Standby GPU build abandoned".into());
                    }
                    let (device, context) = d3d(&adapter)?;
                    if hold_duplication {
                        for output in &mut outputs {
                            if abandoned.load(Ordering::Acquire) {
                                return Err("Standby GPU build abandoned".into());
                            }
                            phase("build");
                            output.duplication =
                                Some(output.open(&device).map_err(|e| e.to_string())?);
                        }
                    }
                    Ok((
                        Adapter {
                            device,
                            context,
                            outputs,
                        },
                        adapter,
                    ))
                },
                |phase, (built, adapter)| {
                    if !hdr_only {
                        return;
                    }
                    let Adapter {
                        device,
                        context,
                        outputs,
                    } = built;
                    for output in outputs.iter_mut().filter(|output| output.float) {
                        let Some(duplication) = output.duplication.clone() else {
                            continue;
                        };
                        if abandoned.load(Ordering::Acquire) {
                            return;
                        }
                        let begun = Instant::now();
                        let measure = || profile.then(|| memory_use(adapter)).flatten();
                        let (rect, rotation) = (output.rect, output.rotation);
                        let before = measure();
                        // The screen the copy must show: GDI just before the acquisition.
                        let gdi = Instant::now();
                        let screen = (!acquire_only).then(|| screen_tiles(clock, rect)).flatten();
                        let mut gdi_time = gdi.elapsed();
                        let (waited, waiting) = (spent, Instant::now());
                        let mut copy_cost = None;
                        let copy = prime(
                            PRIME_LIMIT,
                            || waited + waiting.elapsed(),
                            abandoned,
                            phase,
                            |wait, phase| image_once_phased(&duplication, wait, phase).ok(),
                            |frame| {
                                if acquire_only {
                                    return None;
                                }
                                let before = measure();
                                let begun = Instant::now();
                                let copy =
                                    copy_image(device, context, &frame.texture, rect, rotation);
                                copy_cost = Some((begun.elapsed(), before.zip(measure())));
                                copy
                            },
                            |frame| frame.release().is_ok(),
                        );
                        spent += waiting.elapsed();
                        phase("build");
                        // ...and again just after the copy.
                        let after = (copy.is_some()
                            && screen.is_some()
                            && !abandoned.load(Ordering::Acquire))
                        .then(|| {
                            let gdi = Instant::now();
                            let after = screen_tiles(clock, rect);
                            gdi_time += gdi.elapsed();
                            after
                        });
                        let copied = copy.is_some();
                        output.primed = settle(screen, copy, after.flatten());
                        cost.us += begun.elapsed().as_micros() as u64;
                        cost.gdi_us += gdi_time.as_micros() as u64;
                        cost.tried += 1;
                        cost.copied += u32::from(output.primed.is_some());
                        cost.unsettled += u32::from(copied && output.primed.is_none());
                        if let Some((time, memory)) = copy_cost {
                            cost.copy_us += time.as_micros() as u64;
                            cost.copy_memory = add(cost.copy_memory, memory);
                        }
                        cost.memory = add(cost.memory, before.zip(measure()));
                    }
                },
            )?;
            if abandoned.load(Ordering::Acquire) {
                return Err("Standby GPU build abandoned".into());
            }
            let adapters: Vec<_> = built.into_iter().map(|(adapter, _)| adapter).collect();
            if adapters.is_empty() {
                return Err("No attached output".into());
            }
            Ok(Some(Self {
                factory,
                adapters,
                hold_duplication,
                prime: cost,
            }))
        }
    }

    /// Whether any held output is in HDR. SDR shots keep the GDI picture.
    pub fn has_hdr(&self) -> bool {
        self.adapters
            .iter()
            .any(|adapter| adapter.outputs.iter().any(|output| output.float))
    }

    /// Takes the desktop image at the key, without waiting for a new one. One zero-timeout
    /// acquisition per output decides (see [`at_key`]): nothing new since the standby start's copy
    /// means that copy is the screen at the key; a frame presented no later than the key is used
    /// instead; a frame presented after the key leaves that output without a key-time image.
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
        let mut sources = Vec::new();
        for adapter in self.adapters {
            for output in adapter.outputs {
                if cancel.load(Ordering::Acquire) {
                    return Err(KeyFrameError::Failed("held frame acquire cancelled".into()));
                }
                let rect = output.rect;
                let rotation = output.rotation;
                let hdr_name = output.float.then_some(output.name);
                let mut source = "none";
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
                    let status = image_once(&duplication, 0).map_err(KeyFrameError::from_native)?;
                    let pick = at_key(status, output.primed, key);
                    source = pick.label();
                    let format = if output.float {
                        DXGI_FORMAT_R16G16B16A16_FLOAT
                    } else {
                        DXGI_FORMAT_B8G8R8A8_UNORM
                    };
                    let staged = stage_pick(
                        pick,
                        |frame| {
                            matches_display(&frame.texture, rect, rotation, format)
                                .map_err(KeyFrameError::Failed)?;
                            let staging = stage(&adapter.device, &adapter.context, &frame.texture)
                                .map_err(KeyFrameError::from_native)?;
                            frame.release().map_err(KeyFrameError::from_native)?;
                            Ok(staging)
                        },
                        |copy| {
                            matches_display(&copy, rect, rotation, format)
                                .map_err(KeyFrameError::Failed)?;
                            stage(&adapter.device, &adapter.context, &copy)
                                .map_err(KeyFrameError::from_native)
                        },
                        KeyFrameError::NoFrame,
                    )?;
                    drop(duplication);
                    Ok(staged)
                })();
                if output.float {
                    sources.push(format!(
                        "{}:{}",
                        display_name(&output.name),
                        source_label(&staged, source)
                    ));
                }
                let (staging, proof, error) = match staged {
                    Ok((staging, proof)) => (Some(staging), Some(proof), None),
                    Err(error) => (None, None, Some(error)),
                };
                outputs.push(KeyOutput {
                    proof,
                    staging,
                    error,
                    context: adapter.context.clone(),
                    rect,
                    rotation,
                    hdr_name,
                });
            }
        }
        let acquired = clock.now();
        let curve = if outputs
            .iter()
            .any(|o| o.hdr_name.is_some() && o.staging.is_some())
        {
            crate::curve::Curve::current()
        } else {
            crate::curve::Curve::Srgb
        };
        Ok(KeyFrame {
            outputs,
            acquired,
            curve,
            sources,
            prime: self.prime,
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
                let mut skipped = Default::default();
                let frame = match image(&duplication, &time, &mut skipped) {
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
    curve: crate::curve::Curve,
    /// Performance counter when the last output was acquired.
    pub acquired: u64,
    /// Where each HDR output's key-time image came from, as `DISPLAY1:copy`, in output order.
    sources: Vec<String>,
    prime: PrimeCost,
}

struct KeyOutput {
    staging: Option<ID3D11Texture2D>,
    /// What vouches for the staged image; `None` when nothing was staged.
    proof: Option<Proof<TileHashes>>,
    error: Option<KeyFrameError>,
    context: ID3D11DeviceContext,
    rect: Rect,
    rotation: DXGI_MODE_ROTATION,
    hdr_name: Option<[u16; 32]>,
}

/// An HDR output whose key image is the standby start's copy rather than a frame acquired at
/// the key (see [`KeyFrame::unproven`]).
#[derive(Clone, Debug)]
pub struct Unproven {
    pub display: Rect,
    /// The display's device name without the `\\.\` prefix.
    pub name: String,
    /// The GDI tile hashes the copy was taken between.
    pub tiles: Option<TileHashes>,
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

/// One output's key-time image, decided by the zero-timeout acquisition at the key.
#[derive(Debug, PartialEq)]
enum KeyPick<F, C> {
    /// A frame presented after the standby start and no later than the key.
    Fresh(F),
    /// Nothing was presented since the standby start's copy, so the copy is the screen.
    Copy(C),
    /// The screen changed after the key: no key-time image for this output.
    AfterKey,
    /// A frame without an image whose metadata does not show that nothing was presented: the
    /// copy may be stale, so this output has no key-time image.
    Unclear,
    /// Nothing new, but the copy was presented after the key, so it is not the key's screen.
    CopyAfterKey,
    /// Nothing new, but the standby start got no copy: as before the copy existed.
    NoCopy,
}

impl<F, C> KeyPick<F, C> {
    fn label(&self) -> &'static str {
        match self {
            Self::Fresh(_) => "fresh",
            Self::Copy(_) => "copy",
            Self::AfterKey => "after-key",
            Self::Unclear => "unclear",
            Self::CopyAfterKey => "copy-after-key",
            Self::NoCopy => "no-copy",
        }
    }
}

/// `arrived` is what the zero-timeout acquisition at the key returned. `copy` is the image taken
/// when the standby started, with its present time. DXGI accumulates every present since the last
/// acquisition into the next image, so an image presented no later than the key is the screen at
/// the key. Only a timeout or a true pointer-only frame (no present time and no accumulated
/// frames) means nothing was presented since the copy; a frame with mixed metadata proves
/// neither, so it falls back like a present after the key. The cold path (`gpu::image`, the
/// prime) still never takes any frame without an image as the screen.
fn at_key<F, C>(arrived: ImageStatus<F>, copy: Option<(C, u64)>, key: u64) -> KeyPick<F, C> {
    match (arrived, copy) {
        (ImageStatus::Image(frame, presented), _) if presented != 0 && presented <= key => {
            KeyPick::Fresh(frame)
        }
        (ImageStatus::Image(..), _) => KeyPick::AfterKey,
        (ImageStatus::Unclear, _) => KeyPick::Unclear,
        (ImageStatus::Empty | ImageStatus::PointerOnly, Some((copy, presented)))
            if presented != 0 && presented <= key =>
        {
            KeyPick::Copy(copy)
        }
        (ImageStatus::Empty | ImageStatus::PointerOnly, Some(_)) => KeyPick::CopyAfterKey,
        (ImageStatus::Empty | ImageStatus::PointerOnly, None) => KeyPick::NoCopy,
    }
}

/// A DXGI output's device name without the `\\.\` prefix, for the picture log.
fn display_name(name: &[u16; 32]) -> String {
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    let name = String::from_utf16_lossy(&name[..end]);
    name.strip_prefix(r"\\.\")
        .map_or_else(|| name.clone(), str::to_owned)
}

/// The source label of one staged output, or why it has none.
fn source_label<T>(staged: &Result<T, KeyFrameError>, decided: &'static str) -> &'static str {
    match staged {
        Ok(_) => decided,
        Err(KeyFrameError::NoFrame) => decided,
        Err(KeyFrameError::Lost | KeyFrameError::LostDetail(_)) => "lost",
        Err(KeyFrameError::Failed(_)) => "failed",
    }
}

impl KeyFrame {
    /// The held frame's sources and the standby start's copy cost, as `key=value` words.
    pub fn describe(&self) -> String {
        let cost = &self.prime;
        let mut words = format!(
            "held_source={} prime_mode={} prime_us={} prime_copy_us={} prime_gdi_us={} primed={}/{} prime_unsettled={}",
            if self.sources.is_empty() {
                "-".to_owned()
            } else {
                // Not a comma: the measurement script writes this word into one CSV column.
                self.sources.join(";")
            },
            if cost.acquire_only {
                "acquire-only"
            } else {
                "copy"
            },
            cost.us,
            cost.copy_us,
            cost.gdi_us,
            cost.copied,
            cost.tried,
            cost.unsettled
        );
        for (name, memory) in [("prime", cost.memory), ("prime_copy", cost.copy_memory)] {
            if let Some([private, local, shared]) = memory {
                words += &format!(
                    " {name}_private_bytes={private} {name}_gpu_local_bytes={local} {name}_gpu_nonlocal_bytes={shared}"
                );
            }
        }
        words
    }

    /// Every staged HDR output whose image is not a frame acquired at the key, with the tile
    /// hashes its startup copy was taken between (`None` if there are none: never usable). The
    /// caller may use such an output only if the key's GDI original matches every tile.
    pub fn unproven(&self) -> Vec<Unproven> {
        self.outputs
            .iter()
            .filter(|output| output.staging.is_some() && output.proof != Some(Proof::Fresh))
            .filter_map(|output| {
                Some(Unproven {
                    display: output.rect,
                    name: display_name(&output.hdr_name?),
                    tiles: match &output.proof {
                        Some(Proof::Tiles(tiles)) => Some(tiles.clone()),
                        _ => None,
                    },
                })
            })
            .collect()
    }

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
                proof: _,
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
                frames.push(LiveFrame::from_float(*rect, rgba, white, true, self.curve));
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
    let mut pointers = Default::default();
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
    let mut overlay = crate::Overlay::open(&a, &[rect], clock, crate::EarlyKeys::register(false))
        .map_err(|e| e.to_string())?;
    let paint = recomposited.now();
    overlay
        .present(vec![(rect, std::rc::Rc::new(bitmap))])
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

    /// One duplication of an output per process: live tests take turns.
    static NATIVE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    #[ignore = "compares real per-output and virtual desktop BitBlts on an unchanged HDR desktop"]
    fn per_output_bitblt_matches_the_virtual_desktop_crop() {
        let _native = NATIVE.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            !Warm::hdr_outputs().unwrap().is_empty(),
            "enable HDR before the BitBlt check"
        );
        let outputs = crate::displays().unwrap();
        assert!(!outputs.is_empty());
        let expected = outputs.len() * 5;
        let clock = Clock::new().unwrap();
        let different = |a: u32, b: u32| (a ^ b) & 0x00ff_ffff != 0;
        let mut matches_checked = 0;
        let mut crop_misses = 0;
        for display in outputs {
            let rect = display.rect;
            for sample in 1..=5 {
                let first = Capture::take_rect(clock, rect).unwrap();
                first.flush(clock).unwrap();
                let whole = Capture::take(clock).unwrap();
                whole.flush(clock).unwrap();
                let second = Capture::take_rect(clock, rect).unwrap();
                second.flush(clock).unwrap();
                assert_eq!(rect.intersect(whole.rect), Some(rect));
                let width = rect.w as usize;
                let stride = whole.rect.w as usize;
                let x = (rect.x - whole.rect.x) as usize;
                let y = (rect.y - whole.rect.y) as usize;
                let mut per_output_misses = 0;
                let mut virtual_crop_misses = 0;
                for (row, (before, after)) in first
                    .pixels()
                    .chunks_exact(width)
                    .zip(second.pixels().chunks_exact(width))
                    .enumerate()
                {
                    let offset = (y + row) * stride + x;
                    let crop = &whole.pixels()[offset..offset + width];
                    per_output_misses += before
                        .iter()
                        .zip(after)
                        .filter(|&(&a, &b)| different(a, b))
                        .count();
                    virtual_crop_misses += before
                        .iter()
                        .zip(crop)
                        .filter(|&(&a, &b)| different(a, b))
                        .count();
                }
                println!(
                    "sample={sample} output={rect:?} dpi={} per_output_diff={per_output_misses} virtual_crop_diff={virtual_crop_misses} first_blit_us={} virtual_blit_us={} last_blit_us={}",
                    display.dpi,
                    clock.us(first.blit_started, first.held),
                    clock.us(whole.blit_started, whole.held),
                    clock.us(second.blit_started, second.held)
                );
                if per_output_misses == 0 {
                    matches_checked += 1;
                    crop_misses += virtual_crop_misses;
                }
            }
        }
        assert_eq!(
            crop_misses, 0,
            "stable per-output BitBlts disagreed with the virtual-desktop crop"
        );
        if matches_checked != expected {
            println!(
                "R26_RESULT=REVIEW {matches_checked}/{expected} per-output pairs were stable; inspect changed samples"
            );
        }
    }

    /// Live: after the first held acquire, every duplication is released so the rebuild path
    /// can open the outputs again, including when the frame's timestamp is unproven.
    #[test]
    #[ignore = "requires a desktop: duplicates the live display outputs"]
    fn first_held_acquire_on_a_static_desktop_then_release_lets_the_rebuild_duplicate() {
        let _native = NATIVE.lock().unwrap_or_else(|e| e.into_inner());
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
                        primed: None,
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

    /// Live: the standby start's copy holds the desktop, not a black or pointer-only surface.
    #[test]
    #[ignore = "requires an HDR desktop: duplicates and copies the live display outputs"]
    fn the_standby_start_copies_a_real_image_of_each_hdr_output() {
        let _native = NATIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((idle, Some(limit))) = crate::gpu::display_idle_ms()
            && idle >= limit
        {
            eprintln!("SKIP: display idle timeout passed ({idle} ms idle, limit {limit} ms)");
            return;
        }
        let mut phases = Vec::new();
        let warm = match Warm::hdr_only_unless(&AtomicBool::new(false), &mut |phase| {
            phases.push(phase.to_owned())
        }) {
            Ok(Some(warm)) => warm,
            Ok(None) => {
                eprintln!("SKIP: no HDR output");
                return;
            }
            Err(error) => {
                eprintln!("SKIP: no duplicable desktop output ({error})");
                return;
            }
        };
        let hdr = warm
            .adapters
            .iter()
            .flat_map(|adapter| &adapter.outputs)
            .filter(|output| output.float)
            .count() as u32;
        assert_eq!(warm.prime.tried, hdr);
        assert!(phases.iter().any(|phase| phase == "acquire"), "{phases:?}");
        assert_eq!(phases.last().map(String::as_str), Some("build"));
        let cancel = AtomicBool::new(false);
        let time = Deadline {
            start: Instant::now(),
            cancel: &cancel,
        };
        for adapter in &warm.adapters {
            for output in adapter.outputs.iter().filter(|output| output.float) {
                // S2: a composing desktop gives its first image 1.2 to 21 ms after the open.
                let ((copy, _), presented) = output.primed.as_ref().expect("startup copy");
                assert!(*presented != 0 && *presented <= Clock::new().unwrap().now());
                let staging = stage(&adapter.device, &adapter.context, copy).unwrap();
                let pixels: Vec<u16> =
                    map_staging(&adapter.context, &staging, output.rotation, &time).unwrap();
                assert_eq!(pixels.len(), (output.rect.w * output.rect.h * 4) as usize);
                assert!(
                    pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|p| p[..3] != [0, 0, 0]),
                    "the startup copy is black"
                );
            }
        }
    }

    #[test]
    #[ignore = "requires a desktop: duplicates the live display outputs"]
    fn a_cancelled_freeze_stops_and_releases_the_duplications() {
        let _native = NATIVE.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(warm) = Warm::new(true) else {
            eprintln!("SKIP: no duplicable desktop output");
            return;
        };
        let adapter = &warm.adapters[0];
        let output = Output {
            duplication: None,
            primed: None,
            output: adapter.outputs[0].output.clone(),
            ..adapter.outputs[0]
        };
        let device = adapter.device.clone();
        let clock = Clock::new().unwrap();
        let result = warm.freeze(clock, u64::MAX, &AtomicBool::new(true));
        assert!(matches!(result, Err(KeyFrameError::Failed(_))));
        assert!(output.open(&device).is_ok());
    }

    const KEY: u64 = 1_000;
    const COPY: Option<(&str, u64)> = Some(("startup copy", 400));

    /// What `image_once_phased` returns for an acquisition's metadata; `None` is a timeout.
    fn acquired(metadata: Option<(i64, u32)>) -> ImageStatus<&'static str> {
        match metadata {
            None => ImageStatus::Empty,
            Some((present, frames)) if crate::gpu::carries_image(present, frames) => {
                ImageStatus::Image("new", present as u64)
            }
            Some((present, frames)) => crate::gpu::without_image(present, frames),
        }
    }

    #[test]
    fn only_a_timeout_or_a_true_pointer_only_frame_uses_the_startup_copy() {
        let late = KEY as i64 + 1;
        // (acquisition at the key, decision) with a copy presented before the key.
        let table = [
            (None, "copy"),
            (Some((0, 0)), "copy"),
            // Mixed metadata proves neither an image nor that nothing changed: fall back.
            (Some((900, 0)), "unclear"),
            (Some((late, 0)), "unclear"),
            (Some((0, 1)), "unclear"),
            (Some((0, 3)), "unclear"),
            (Some((900, 1)), "fresh"),
            (Some((KEY as i64, 2)), "fresh"),
            (Some((late, 1)), "after-key"),
        ];
        for (metadata, expected) in table {
            let pick = at_key(acquired(metadata), COPY, KEY);
            assert_eq!(pick.label(), expected, "{metadata:?}");
            // Only the copy decision hands out the copy, and only a fresh one a frame.
            assert_eq!(matches!(pick, KeyPick::Copy(_)), expected == "copy");
            assert_eq!(matches!(pick, KeyPick::Fresh(_)), expected == "fresh");
        }
        // Without a copy nothing new is `no-copy`, and the mixed pairs still fall back.
        for (metadata, expected) in [
            (None, "no-copy"),
            (Some((0, 0)), "no-copy"),
            (Some((900, 0)), "unclear"),
            (Some((0, 1)), "unclear"),
        ] {
            assert_eq!(
                at_key(acquired(metadata), None::<(&str, u64)>, KEY).label(),
                expected
            );
        }
    }

    #[test]
    fn nothing_new_at_the_key_uses_the_startup_copy() {
        for nothing in [ImageStatus::Empty, ImageStatus::PointerOnly] {
            assert_eq!(
                at_key::<(), _>(nothing, COPY, KEY),
                KeyPick::Copy("startup copy")
            );
        }
        // A copy is never newer than the key; if it were, it could not be the key's screen.
        assert_eq!(
            at_key::<(), _>(ImageStatus::Empty, Some(("copy", KEY + 1)), KEY),
            KeyPick::CopyAfterKey
        );
        assert_eq!(KeyPick::<(), ()>::CopyAfterKey.label(), "copy-after-key");
    }

    #[test]
    fn a_frame_presented_by_the_key_replaces_the_startup_copy() {
        assert_eq!(
            at_key(ImageStatus::Image("new", 900), COPY, KEY),
            KeyPick::Fresh("new")
        );
        assert_eq!(
            at_key(ImageStatus::Image("new", KEY), COPY, KEY),
            KeyPick::Fresh("new")
        );
    }

    #[test]
    fn a_frame_presented_after_the_key_or_with_unclear_metadata_falls_back_even_with_a_copy() {
        assert_eq!(
            at_key(ImageStatus::Image("late", KEY + 1), COPY, KEY),
            KeyPick::AfterKey
        );
        // An image without a present time is never taken as the key's screen.
        assert_eq!(
            at_key(ImageStatus::Image("unstamped", 0), COPY, KEY),
            KeyPick::AfterKey
        );
        assert_eq!(
            at_key::<(), _>(ImageStatus::Unclear, COPY, KEY),
            KeyPick::Unclear
        );
        assert_eq!(KeyPick::<(), ()>::AfterKey.label(), "after-key");
    }

    #[test]
    fn without_a_startup_copy_the_key_behaves_as_before() {
        assert_eq!(
            at_key::<(), &str>(ImageStatus::Empty, None, KEY),
            KeyPick::NoCopy
        );
        assert_eq!(
            at_key(ImageStatus::Image("new", 900), None::<((), u64)>, KEY),
            KeyPick::Fresh("new")
        );
        assert_eq!(
            at_key(ImageStatus::Image((), KEY + 1), None::<((), u64)>, KEY),
            KeyPick::AfterKey
        );
    }

    #[test]
    fn the_picture_log_names_each_hdr_display_with_its_source() {
        let mut name = [0u16; 32];
        for (slot, unit) in name.iter_mut().zip(r"\\.\DISPLAY12".encode_utf16()) {
            *slot = unit;
        }
        assert_eq!(display_name(&name), "DISPLAY12");
        let frame = KeyFrame {
            outputs: Vec::new(),
            acquired: 0,
            curve: crate::curve::Curve::Srgb,
            sources: vec!["DISPLAY1:copy".into(), "DISPLAY12:after-key".into()],
            prime: PrimeCost::default(),
        };
        assert!(
            frame.describe().starts_with(
                "held_source=DISPLAY1:copy;DISPLAY12:after-key prime_mode=copy prime_us=0"
            ),
            "{}",
            frame.describe()
        );
        let measuring = KeyFrame {
            prime: PrimeCost {
                acquire_only: true,
                ..PrimeCost::default()
            },
            ..frame
        };
        assert!(measuring.describe().contains(" prime_mode=acquire-only "));
    }

    #[test]
    fn each_output_is_decided_on_its_own() {
        // The selected output still has its copy while an unselected one changed after the key;
        // which outputs matter is decided later from the selection (shot.rs).
        let outputs = [
            (ImageStatus::Empty, COPY),
            (
                ImageStatus::Image("late", KEY + 5),
                Some(("other copy", 400)),
            ),
        ];
        let picks: Vec<_> = outputs
            .into_iter()
            .map(|(arrived, copy)| at_key(arrived, copy, KEY))
            .collect();
        assert_eq!(picks, [KeyPick::Copy("startup copy"), KeyPick::AfterKey]);
        assert_eq!(
            source_label(&Err::<(), _>(KeyFrameError::NoFrame), picks[1].label()),
            "after-key"
        );
        assert_eq!(source_label(&Ok(()), picks[0].label()), "copy");
    }

    /// A simulated duplication for [`prime`]: a virtual clock that each wait advances.
    struct Fake {
        now: std::cell::Cell<Duration>,
        waits: std::cell::RefCell<Vec<u32>>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                now: Default::default(),
                waits: Default::default(),
            }
        }
        fn run(
            &self,
            abandoned: &AtomicBool,
            mut answer: impl FnMut(usize, u32) -> ImageStatus<&'static str>,
        ) -> (Option<(String, u64)>, Vec<String>) {
            let mut phases = Vec::new();
            let result = prime(
                PRIME_LIMIT,
                || self.now.get(),
                abandoned,
                &mut |phase| phases.push(phase.to_owned()),
                |wait, phase| {
                    phase("acquire");
                    // No single wait may reach past the shared bound.
                    assert!(self.now.get() + Duration::from_millis(u64::from(wait)) <= PRIME_LIMIT);
                    let mut waits = self.waits.borrow_mut();
                    waits.push(wait);
                    let status = answer(waits.len() - 1, wait);
                    // A timeout uses the whole wait; anything else returns about a millisecond in.
                    let spent = match status {
                        ImageStatus::Empty => wait.max(1),
                        _ => 1,
                    };
                    self.now
                        .set(self.now.get() + Duration::from_millis(u64::from(spent)));
                    if matches!(status, ImageStatus::PointerOnly) {
                        phase("release");
                    }
                    Some(status)
                },
                |frame| Some(format!("copy of {frame}")),
                |_| true,
            );
            (result, phases)
        }
    }

    #[test]
    fn startup_copy_skips_the_pointer_only_frame_and_copies_the_next_image() {
        let fake = Fake::new();
        let (copy, phases) = fake.run(&AtomicBool::new(false), |call, _| match call {
            0 => ImageStatus::PointerOnly,
            _ => ImageStatus::Image("desktop", 77),
        });
        assert_eq!(copy, Some(("copy of desktop".into(), 77)));
        let waits = fake.waits.borrow();
        assert_eq!(waits[0], 0, "the first acquisition takes what is queued");
        assert!(waits[1] > 0 && waits[1] <= PRIME_SLICE);
        // Every native step is named for the crash marker before it runs.
        assert_eq!(phases, ["acquire", "release", "acquire", "read", "release"]);
    }

    #[test]
    fn startup_copy_gives_up_within_its_bound_when_no_image_arrives() {
        // A display composing nothing times out; a moving pointer gives pointer-only frames.
        for pointer in [false, true] {
            let fake = Fake::new();
            let (copy, _) = fake.run(&AtomicBool::new(false), |_, _| {
                if pointer {
                    ImageStatus::PointerOnly
                } else {
                    ImageStatus::Empty
                }
            });
            assert_eq!(copy, None);
            let waits = fake.waits.borrow();
            assert!(fake.now.get() <= PRIME_LIMIT, "{:?}", fake.now.get());
            assert!(waits.iter().all(|&wait| wait <= PRIME_SLICE), "{waits:?}");
            // It keeps trying until the bound, not just once.
            assert!(
                fake.now.get() >= PRIME_LIMIT - Duration::from_millis(1),
                "{pointer}"
            );
        }
    }

    #[test]
    fn startup_copy_shares_one_bound_over_all_outputs_and_stops_when_abandoned() {
        let fake = Fake::new();
        fake.now.set(PRIME_LIMIT);
        let (copy, phases) = fake.run(&AtomicBool::new(false), |_, _| {
            ImageStatus::Image("too late", 1)
        });
        assert_eq!(copy, None);
        assert!(
            phases.is_empty(),
            "no acquisition once the bound has passed"
        );
        let fake = Fake::new();
        let (copy, phases) = fake.run(&AtomicBool::new(true), |_, _| {
            ImageStatus::Image("abandoned", 1)
        });
        assert_eq!(copy, None);
        assert!(phases.is_empty());
    }

    #[test]
    fn every_adapter_is_built_before_the_first_prime_so_a_slow_device_does_not_spend_the_bound() {
        struct Run {
            now: Duration,
            started: Option<Duration>,
            events: Vec<String>,
        }
        let mut run = Run {
            now: Duration::ZERO,
            started: None,
            events: Vec::new(),
        };
        // Creating each adapter's device takes 150 ms, more than the whole prime bound.
        let built = build_then_prime(
            vec!["first", "second"],
            &mut run,
            |run, name| {
                run.now += Duration::from_millis(150);
                run.events.push(format!("build {name}"));
                Ok((name, None))
            },
            |run, (name, copy)| {
                let started = *run.started.get_or_insert(run.now);
                let now = run.now;
                *copy = prime(
                    PRIME_LIMIT,
                    || now - started,
                    &AtomicBool::new(false),
                    &mut |_| {},
                    |_, _| Some(ImageStatus::Image("desktop", 1)),
                    |frame| Some(*frame),
                    |_| true,
                );
                run.now += Duration::from_millis(1);
                run.events.push(format!("prime {name}"));
            },
        )
        .unwrap();
        assert_eq!(
            run.events,
            ["build first", "build second", "prime first", "prime second"]
        );
        assert!(built.iter().all(|(_, copy)| copy.is_some()), "{built:?}");
        // A failed build primes nothing.
        let mut primed = 0;
        let failed = build_then_prime(
            vec![1, 2],
            &mut primed,
            |_, n| {
                if n == 2 {
                    Err("no device".into())
                } else {
                    Ok(n)
                }
            },
            |primed, _| *primed += 1,
        );
        assert_eq!((failed, primed), (Err("no device".into()), 0));
    }

    /// Tile hashes of a 2 x 1 GDI picture.
    fn tiles(pixels: [u32; 2]) -> TileHashes {
        let rect = Rect::new(0, 0, 2, 1);
        tile_hashes(rect, rect, &pixels).unwrap()
    }

    #[test]
    fn a_startup_copy_is_kept_only_when_gdi_is_unchanged_around_it() {
        let screen = tiles([1, 2]);
        assert_eq!(
            settle(
                Some(screen.clone()),
                Some(("copy", 7)),
                Some(screen.clone())
            ),
            Some((("copy", screen.clone()), 7))
        );
        // The screen changed between the two GDI copies: the copy may show either picture.
        assert_eq!(
            settle(Some(screen.clone()), Some(("copy", 7)), Some(tiles([1, 3]))),
            None
        );
        // Without either GDI copy, or without a copy, nothing is kept.
        assert_eq!(settle(None, Some(("copy", 7)), Some(screen.clone())), None);
        assert_eq!(settle(Some(screen.clone()), Some(("copy", 7)), None), None);
        assert_eq!(
            settle::<&str>(Some(screen.clone()), None, Some(screen)),
            None
        );
    }

    #[test]
    fn only_a_frame_acquired_at_the_key_is_staged_without_a_tile_check() {
        let fresh = |f: &str| Ok::<_, &str>(format!("staged {f}"));
        let copy = |c: &str| Ok::<_, &str>(format!("staged {c}"));
        assert_eq!(
            stage_pick::<_, _, u8, _, _>(KeyPick::Fresh("frame"), fresh, copy, "none"),
            Ok(("staged frame".into(), Proof::Fresh))
        );
        assert_eq!(
            stage_pick(KeyPick::Copy(("copy", 9)), fresh, copy, "none"),
            Ok(("staged copy".into(), Proof::Tiles(9)))
        );
        for pick in [
            KeyPick::AfterKey,
            KeyPick::Unclear,
            KeyPick::CopyAfterKey,
            KeyPick::NoCopy,
        ] {
            assert_eq!(
                stage_pick::<&str, &str, u8, String, &str>(pick, fresh, copy, "none"),
                Err("none")
            );
        }
        // A copy that fails to stage is an error, not a fresh frame.
        assert_eq!(
            stage_pick(
                KeyPick::Copy(("copy", 9)),
                fresh,
                |_| Err("stage failed"),
                "none"
            ),
            Err("stage failed")
        );
    }

    #[test]
    fn a_present_after_the_standby_start_never_yields_the_copy() {
        // The prime takes the image presented at 77; at the key, any acquisition that is not a
        // timeout or a true pointer-only frame reports a later present (or cannot rule one
        // out), and none of them may give back the copy.
        let fake = Fake::new();
        let (primed, _) = fake.run(&AtomicBool::new(false), |call, _| match call {
            0 => ImageStatus::PointerOnly,
            _ => ImageStatus::Image("desktop", 77),
        });
        let primed = primed.map(|(copy, presented)| ((copy, tiles([1, 2])), presented));
        assert!(primed.is_some());
        for (later, expected) in [
            (ImageStatus::Image("new", 78), "fresh"),
            (ImageStatus::Image("new", KEY), "fresh"),
            (ImageStatus::Image("new", KEY + 1), "after-key"),
            (ImageStatus::Unclear, "unclear"),
        ] {
            let pick = at_key(later, primed.clone(), KEY);
            assert_eq!(pick.label(), expected);
            assert!(!matches!(pick, KeyPick::Copy(_)));
        }
        assert!(matches!(
            at_key::<&str, _>(ImageStatus::Empty, primed, KEY),
            KeyPick::Copy(_)
        ));
    }

    #[test]
    fn a_startup_copy_whose_frame_cannot_be_released_is_not_kept() {
        let mut phases = Vec::new();
        let copy = prime(
            PRIME_LIMIT,
            || Duration::ZERO,
            &AtomicBool::new(false),
            &mut |phase| phases.push(phase.to_owned()),
            |_, _| Some(ImageStatus::Image("desktop", 5)),
            |_| Some("copy"),
            |_| false,
        );
        assert_eq!(copy, None);
        assert_eq!(phases, ["read", "release"]);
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
