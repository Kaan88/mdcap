use crate::{fail, gpu::Gpu};
use std::{
    sync::mpsc::{self, Receiver},
    time::Duration,
};
use windows::Win32::{
    Graphics::{Direct3D11::*, Dxgi::*},
    System::WinRT::{Direct3D11::*, Graphics::Capture::*},
};
use windows::{
    core::*,
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
};

pub struct Capture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: i64,
    rx: Receiver<()>,
}
impl Capture {
    pub unsafe fn new(g: &Gpu, size: (u32, u32)) -> Result<Self> {
        let interop = crate::at(
            factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>(),
            "capture item factory",
        )?;
        let item: GraphicsCaptureItem = crate::at(
            interop.CreateForMonitor(g.display.Monitor),
            "CreateForMonitor",
        )?;
        if item.Size()?.Width < size.0 as i32 || item.Size()?.Height < size.1 as i32 {
            return Err(fail("region exceeds display"));
        }
        let dx: IDXGIDevice = g.device.cast()?;
        let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dx)?.cast()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            4,
            item.Size()?,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(false)?;
        println!(
            "WGC border request={:?} minimum interval={:?}",
            session.SetIsBorderRequired(false),
            session.SetMinUpdateInterval(TimeSpan { Duration: 0 })
        );
        let (tx, rx) = mpsc::sync_channel(1);
        let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = tx.try_send(());
            Ok(())
        }))?;
        crate::at(session.StartCapture(), "StartCapture")?;
        Ok(Self {
            pool,
            session,
            token,
            rx,
        })
    }
    pub fn next(&self, wait: Duration) -> Result<Option<Direct3D11CaptureFrame>> {
        // Drain the pool before waiting. Notifications may coalesce.
        match self.pool.TryGetNextFrame() {
            Ok(f) => return Ok(Some(f)),
            Err(e) if e.code() == HRESULT(0) => {}
            Err(e) => return Err(e),
        }
        if self.rx.recv_timeout(wait).is_err() {
            return Ok(None);
        }
        match self.pool.TryGetNextFrame() {
            Ok(f) => Ok(Some(f)),
            Err(e) if e.code() == HRESULT(0) => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub unsafe fn texture(frame: &Direct3D11CaptureFrame) -> Result<ID3D11Texture2D> {
        frame
            .Surface()?
            .cast::<IDirect3DDxgiInterfaceAccess>()?
            .GetInterface()
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
