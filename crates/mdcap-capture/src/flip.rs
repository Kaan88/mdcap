//! Non-activating FP16 flip windows for the capture measurements.

use mdcap_model::geom::Rect;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D11::*,
            Dwm::DwmFlush,
            Dxgi::{Common::*, *},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
    core::{BOOL, Interface, Result, w},
};

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    // SAFETY: These are the native window procedure's arguments.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: The window is destroyed on its owning thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

pub(crate) struct Flip {
    chain: IDXGISwapChain3,
    window: Window,
}

impl Flip {
    pub(crate) fn new(
        factory: &IDXGIFactory1,
        dev: &ID3D11Device,
        rect: Rect,
        format: DXGI_FORMAT,
        exclude: bool,
    ) -> Result<Self> {
        // SAFETY: Window creation and all DXGI interfaces stay on this thread.
        unsafe {
            let name = w!("mdcap FP16 test surface");
            let instance = GetModuleHandleW(None)?.into();
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: name,
                lpfnWndProc: Some(window_proc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread());
            }
            let window = Window(CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                name,
                name,
                WS_POPUP,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                None,
                None,
                Some(instance),
                None,
            )?);
            if exclude {
                SetWindowDisplayAffinity(window.0, WDA_EXCLUDEFROMCAPTURE)?;
            }
            let factory: IDXGIFactory2 = factory.cast()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: rect.w as u32,
                Height: rect.h as u32,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let chain: IDXGISwapChain3 = factory
                .CreateSwapChainForHwnd(dev, window.0, &desc, None, None)?
                .cast()?;
            if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                chain.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)?;
            }
            Ok(Self { chain, window })
        }
    }

    pub(crate) fn copy(&self, ctx: &ID3D11DeviceContext, texture: &ID3D11Texture2D) -> Result<()> {
        // SAFETY: The texture and chain share the D3D device, format and dimensions.
        unsafe {
            let back: ID3D11Texture2D = self.chain.GetBuffer(0)?;
            ctx.CopyResource(&back, texture);
            self.chain.Present(0, DXGI_PRESENT(0)).ok()
        }
    }

    pub(crate) fn pixels(&self, ctx: &ID3D11DeviceContext, width: u32, rgba: &[u16]) -> Result<()> {
        // SAFETY: Fixture dimensions match the FP16 buffer and its supplied pitch.
        unsafe {
            let back: ID3D11Texture2D = self.chain.GetBuffer(0)?;
            ctx.UpdateSubresource(&back, 0, None, rgba.as_ptr().cast(), width * 8, 0);
            self.chain.Present(0, DXGI_PRESENT(0)).ok()
        }
    }

    pub(crate) fn show(&self) -> Result<()> {
        // SAFETY: The window is alive and always shown without activation.
        unsafe {
            let _ = ShowWindow(self.window.0, SW_SHOWNOACTIVATE);
            DwmFlush()
        }
    }
}

pub(crate) fn pump() {
    // SAFETY: Dispatches only this thread's pending messages, without synthesizing input.
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

pub(crate) fn frozen_texture(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    source: &ID3D11Texture2D,
) -> Result<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)> {
    // SAFETY: The new texture has the same dimensions and format as the acquired surface.
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        source.GetDesc(&mut desc);
        desc.BindFlags = 0;
        desc.CPUAccessFlags = 0;
        desc.MiscFlags = 0;
        desc.Usage = D3D11_USAGE_DEFAULT;
        let mut texture = None;
        dev.CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture: ID3D11Texture2D =
            texture.ok_or_else(|| windows::core::Error::new(E_FAIL, "No freeze texture"))?;
        ctx.CopyResource(&texture, source);
        ctx.Flush();
        let query_desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut query = None;
        dev.CreateQuery(&query_desc, Some(&mut query))?;
        let query: ID3D11Query =
            query.ok_or_else(|| windows::core::Error::new(E_FAIL, "No copy fence"))?;
        ctx.End(&query);
        ctx.Flush();
        let start = std::time::Instant::now();
        let mut ready = BOOL(0);
        while !ready.as_bool() {
            if start.elapsed() > std::time::Duration::from_millis(100) {
                return Err(windows::core::Error::new(
                    E_FAIL,
                    "GPU freeze copy timed out",
                ));
            }
            // GetData can report S_FALSE until the GPU completes the copy.
            ctx.GetData(
                &query,
                Some((&raw mut ready).cast()),
                size_of::<BOOL>() as u32,
                0,
            )?;
            std::thread::yield_now();
        }
        Ok((texture, desc))
    }
}
