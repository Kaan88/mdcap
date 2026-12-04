use std::sync::atomic::{AtomicUsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::{
    Direct3D::*, Direct3D11::*, DirectComposition::*, Dwm::*, Dxgi::Common::*, Dxgi::*,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, w};

use crate::capture::{Adapter, Capture, Output};
use crate::{Clock, Result, Timings, height, width};

const CLASS: windows::core::PCWSTR = w!("mdcap S1 Frozen Overlay");
static ACTIVATIONS: AtomicUsize = AtomicUsize::new(0);

pub fn activations() -> usize {
    ACTIVATIONS.load(Ordering::Relaxed)
}

pub unsafe fn register_class() -> Result<()> {
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: GetModuleHandleW(None)?.into(),
        hCursor: LoadCursorW(None, IDC_CROSS)?,
        lpszClassName: CLASS,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        return Err(windows::core::Error::from_thread().into());
    }
    Ok(())
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_ACTIVATE if w.0 & 0xffff != WA_INACTIVE as usize => {
            ACTIVATIONS.fetch_add(1, Ordering::Relaxed);
            return LRESULT(0);
        }
        WM_SETFOCUS => {
            ACTIVATIONS.fetch_add(1, Ordering::Relaxed);
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_CLOSE | WM_DISPLAYCHANGE => {
            let _ = PostThreadMessageW(
                windows::Win32::System::Threading::GetCurrentThreadId(),
                WM_HOTKEY,
                WPARAM(crate::ESC as usize),
                LPARAM(0),
            );
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w, l)
}

struct Window(HWND);

impl Window {
    unsafe fn new(output: &Output, exclude: bool) -> Result<Self> {
        let rect = output.rect;
        let window = Self(CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            CLASS,
            WS_POPUP,
            rect.left,
            rect.top,
            width(rect) as i32,
            height(rect) as i32,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?);
        if exclude {
            SetWindowDisplayAffinity(window.0, WDA_EXCLUDEFROMCAPTURE)
                .map_err(|error| format!("{} SetWindowDisplayAffinity: {error}", output.name))?;
        }
        Ok(window)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct View {
    window: Window,
    chain: IDXGISwapChain1,
    target_view: ID3D11RenderTargetView,
    target: IDCompositionTarget,
    visual: IDCompositionVisual,
}

struct Renderer {
    composition: IDCompositionDevice,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    constants: ID3D11Buffer,
    views: Vec<View>,
}

pub struct Overlay {
    renderers: Vec<Renderer>,
    pub shown: i64,
}

#[repr(C)]
struct Scene {
    selection: [i32; 4],
    source_size: [i32; 2],
    rotation: i32,
    live: i32,
}

impl Overlay {
    pub unsafe fn open(capture: &Capture, clock: Clock, timing: &mut Timings) -> Result<Self> {
        let mut overlay = Self::prepare(capture, clock, timing)?;
        overlay.present(capture, clock, timing)?;
        Ok(overlay)
    }

    pub unsafe fn prepare(capture: &Capture, clock: Clock, timing: &mut Timings) -> Result<Self> {
        let begin = clock.now();
        let renderers = capture
            .adapters
            .iter()
            .map(|adapter| Renderer::new(&capture.factory, adapter))
            .collect::<Result<_>>()?;
        timing.windows = clock.since(begin);
        Ok(Self {
            renderers,
            shown: 0,
        })
    }

    pub unsafe fn present(
        &mut self,
        capture: &Capture,
        clock: Clock,
        timing: &mut Timings,
    ) -> Result<()> {
        let begin = clock.now();
        self.draw(capture, RECT::default(), false)?;
        for renderer in &self.renderers {
            renderer.composition.Commit()?;
        }
        self.shown = clock.now();
        self.show();
        DwmFlush()?;
        timing.visible = clock.now();
        timing.present = timing.visible - begin;
        Ok(())
    }

    pub fn has_window(&self, hwnd: HWND) -> bool {
        self.windows().any(|window| window == hwnd)
    }

    fn windows(&self) -> impl Iterator<Item = HWND> + '_ {
        self.renderers
            .iter()
            .flat_map(|renderer| renderer.views.iter().map(|view| view.window.0))
    }

    pub unsafe fn show(&self) {
        for hwnd in self.windows() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    pub unsafe fn hide(&self) {
        for hwnd in self.windows() {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }

    pub unsafe fn raise(&self) -> Result<()> {
        for hwnd in self.windows() {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )?;
        }
        Ok(())
    }

    pub unsafe fn detach(&self) -> Result<()> {
        for renderer in &self.renderers {
            for view in &renderer.views {
                view.visual.SetContent(None)?;
                view.target.SetRoot(None)?;
            }
            renderer.composition.Commit()?;
        }
        for renderer in &self.renderers {
            renderer.composition.WaitForCommitCompletion()?;
        }
        Ok(())
    }

    pub unsafe fn draw(&self, capture: &Capture, selection: RECT, live: bool) -> Result<()> {
        for (renderer, adapter) in self.renderers.iter().zip(&capture.adapters) {
            let context = &adapter.context;
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&renderer.vertex, None);
            context.PSSetShader(&renderer.pixel, None);
            context.PSSetConstantBuffers(0, Some(&[Some(renderer.constants.clone())]));
            for (view, output) in renderer.views.iter().zip(&adapter.outputs) {
                let display = output.rect;
                let desc = output.snapshot().desc;
                let scene = Scene {
                    selection: [
                        selection.left - display.left,
                        selection.top - display.top,
                        selection.right - display.left,
                        selection.bottom - display.top,
                    ],
                    source_size: [desc.Width as i32, desc.Height as i32],
                    rotation: output.rotation.0,
                    live: i32::from(live),
                };
                context.UpdateSubresource(
                    &renderer.constants,
                    0,
                    None,
                    (&raw const scene).cast(),
                    0,
                    0,
                );
                context.PSSetShaderResources(0, Some(&[Some(shader_view(adapter, output)?)]));
                context.OMSetRenderTargets(Some(&[Some(view.target_view.clone())]), None);
                context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    Width: width(display) as f32,
                    Height: height(display) as f32,
                    MaxDepth: 1.0,
                    ..Default::default()
                }]));
                context.Draw(3, 0);
                // Flip-model DXGI unbinds the back buffer after each successful present.
                view.chain.Present(0, DXGI_PRESENT(0)).ok()?;
            }
            context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }
}

impl Renderer {
    unsafe fn new(factory: &IDXGIFactory2, adapter: &Adapter) -> Result<Self> {
        let dxgi = adapter.device.cast::<IDXGIDevice>()?;
        let composition: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
        let mut vertex = None;
        let mut pixel = None;
        let mut constants = None;
        adapter.device.CreateVertexShader(
            include_bytes!(concat!(env!("OUT_DIR"), "/overlay.vs")),
            None,
            Some(&mut vertex),
        )?;
        adapter.device.CreatePixelShader(
            include_bytes!(concat!(env!("OUT_DIR"), "/overlay.ps")),
            None,
            Some(&mut pixel),
        )?;
        adapter.device.CreateBuffer(
            &D3D11_BUFFER_DESC {
                ByteWidth: size_of::<Scene>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            },
            None,
            Some(&mut constants),
        )?;
        let views = adapter
            .outputs
            .iter()
            .map(|output| View::new(factory, &composition, adapter, output))
            .collect::<Result<_>>()?;
        Ok(Self {
            composition,
            vertex: vertex.unwrap(),
            pixel: pixel.unwrap(),
            constants: constants.unwrap(),
            views,
        })
    }
}

impl View {
    unsafe fn new(
        factory: &IDXGIFactory2,
        composition: &IDCompositionDevice,
        adapter: &Adapter,
        output: &Output,
    ) -> Result<Self> {
        let window = Window::new(output, true)?;
        let chain = create_chain(factory, adapter, output)?;
        let buffer: ID3D11Texture2D = chain.GetBuffer(0)?;
        let mut target_view = None;
        adapter
            .device
            .CreateRenderTargetView(&buffer, None, Some(&mut target_view))?;
        let target = composition.CreateTargetForHwnd(window.0, true)?;
        let visual = composition.CreateVisual()?;
        visual.SetContent(&chain)?;
        target.SetRoot(&visual)?;
        Ok(Self {
            window,
            chain,
            target_view: target_view.unwrap(),
            target,
            visual,
        })
    }
}

pub unsafe fn probe_swap_chains(capture: &Capture) -> Result<()> {
    for adapter in &capture.adapters {
        for output in &adapter.outputs {
            let _chain = create_chain(&capture.factory, adapter, output)?;
        }
    }
    Ok(())
}

pub unsafe fn probe_windows(capture: &Capture, composition: bool, exclude: bool) -> Result<()> {
    for adapter in &capture.adapters {
        for output in &adapter.outputs {
            let window = Window::new(output, exclude)?;
            if composition {
                let dxgi = adapter.device.cast::<IDXGIDevice>()?;
                let device: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
                let target = device.CreateTargetForHwnd(window.0, true)?;
                let visual = device.CreateVisual()?;
                target.SetRoot(&visual)?;
                target.SetRoot(None)?;
                device.Commit()?;
                device.WaitForCommitCompletion()?;
            }
        }
    }
    Ok(())
}

unsafe fn create_chain(
    factory: &IDXGIFactory2,
    adapter: &Adapter,
    output: &Output,
) -> Result<IDXGISwapChain1> {
    let chain = factory.CreateSwapChainForComposition(
        &adapter.device,
        &DXGI_SWAP_CHAIN_DESC1 {
            Width: width(output.rect),
            Height: height(output.rect),
            Format: if output.hdr {
                DXGI_FORMAT_R16G16B16A16_FLOAT
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        },
        None,
    )?;
    if output.hdr {
        chain
            .cast::<IDXGISwapChain3>()?
            .SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)?;
    }
    Ok(chain)
}

unsafe fn shader_view(adapter: &Adapter, output: &Output) -> Result<ID3D11ShaderResourceView> {
    let mut view = None;
    adapter
        .device
        .CreateShaderResourceView(&output.snapshot().texture, None, Some(&mut view))?;
    Ok(view.unwrap())
}
