//! Timestamp queries read back counters only. Never wait on the GPU during a frame.
use crate::{fail, gpu::Gpu};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use windows::core::*;
use windows::Win32::{
    Foundation::{S_FALSE, S_OK},
    Graphics::Direct3D11::*,
};
type Pair = (ID3D11Query, ID3D11Query);
pub struct GpuTimer {
    ctx: ID3D11DeviceContext,
    disjoint: ID3D11Query,
    free: Vec<Pair>,
    busy: VecDeque<Pair>,
    ticks: Vec<u64>,
    skipped: u64,
    high_water: usize,
}
impl GpuTimer {
    pub unsafe fn new(g: &Gpu) -> Result<Self> {
        let query = |kind| -> Result<ID3D11Query> {
            let mut q = None;
            g.device.CreateQuery(
                &D3D11_QUERY_DESC {
                    Query: kind,
                    MiscFlags: 0,
                },
                Some(&mut q),
            )?;
            Ok(q.unwrap())
        };
        let disjoint = query(D3D11_QUERY_TIMESTAMP_DISJOINT)?;
        let mut free = Vec::new();
        for _ in 0..16 {
            free.push((query(D3D11_QUERY_TIMESTAMP)?, query(D3D11_QUERY_TIMESTAMP)?));
        }
        let ctx: ID3D11DeviceContext = g.ctx.cast()?;
        ctx.Begin(&disjoint);
        Ok(Self {
            ctx,
            disjoint,
            free,
            busy: VecDeque::new(),
            ticks: Vec::new(),
            skipped: 0,
            high_water: 0,
        })
    }
    unsafe fn read<T: Default>(&self, q: &ID3D11Query) -> Result<Option<T>> {
        let mut value = T::default();
        // GetData's generated Result<()> wrapper loses S_FALSE ("not ready").
        let hr = (self.ctx.vtable().GetData)(
            self.ctx.as_raw(),
            q.as_raw(),
            (&mut value as *mut T).cast(),
            std::mem::size_of::<T>() as u32,
            D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
        );
        match hr {
            S_OK => Ok(Some(value)),
            S_FALSE => Ok(None),
            other => Err(Error::from_hresult(other)),
        }
    }
    unsafe fn reap(&mut self) -> Result<()> {
        while let Some((a, b)) = self.busy.front() {
            let Some(end) = self.read::<u64>(b)? else {
                break;
            };
            let Some(start) = self.read::<u64>(a)? else {
                break;
            };
            self.ticks.push(end.saturating_sub(start));
            self.free.push(self.busy.pop_front().unwrap());
        }
        Ok(())
    }
    pub unsafe fn start(&mut self) -> Result<Option<Pair>> {
        self.reap()?;
        let p = self.free.pop();
        if let Some((a, _)) = &p {
            self.ctx.End(a);
        } else {
            self.skipped += 1;
        }
        Ok(p)
    }
    pub unsafe fn end(&mut self, p: Option<Pair>) {
        if let Some((_, b)) = &p {
            self.ctx.End(b);
            self.busy.push_back(p.unwrap());
            self.high_water = self.high_water.max(self.busy.len());
        }
    }
    pub unsafe fn finish(&mut self) -> Result<Vec<Duration>> {
        self.ctx.End(&self.disjoint);
        self.ctx.Flush();
        let t = Instant::now();
        loop {
            if let Some(q) = self.read::<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>(&self.disjoint)? {
                self.reap()?;
                println!(
                    "GPU timestamps disjoint={} missing={} query_queue_high_water={}",
                    q.Disjoint.as_bool(),
                    self.skipped + self.busy.len() as u64,
                    self.high_water
                );
                if q.Disjoint.as_bool() || q.Frequency == 0 {
                    return Ok(Vec::new());
                }
                return Ok(self
                    .ticks
                    .iter()
                    .map(|&n| Duration::from_secs_f64(n as f64 / q.Frequency as f64))
                    .collect());
            }
            if t.elapsed() > Duration::from_secs(1) {
                return Err(fail("GPU query timeout"));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
