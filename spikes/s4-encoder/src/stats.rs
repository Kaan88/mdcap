use std::time::Duration;
use windows::{
    core::Result,
    Win32::{Foundation::FILETIME, System::Threading::*},
};
#[derive(Default)]
pub struct Stats {
    pub source_queue_max: usize,
    pub wait_input: Vec<Duration>,
    pub encoder_caller_cpu: f64,
    pub gpu_vp: Vec<Duration>,
    pub interval: Vec<Duration>,
    pub source: Vec<Duration>,
    pub convert: Vec<Duration>,
    pub input: Vec<Duration>,
    pub output: Vec<Duration>,
    pub latency: Vec<Duration>,
    pub mux: Vec<Duration>,
    pub capture_age: Vec<Duration>,
    pub queue: Vec<u32>,
    pub delivered: u64,
    pub schedule: u64,
    pub throttle: u64,
    pub busy: u64,
    pub surfaces: u64,
}
impl Stats {
    pub fn print(&mut self) {
        println!("source_queue_max={}", self.source_queue_max);
        for (label, v) in [
            ("wait_input", &mut self.wait_input),
            ("delivery_interval", &mut self.interval),
            ("vp_gpu", &mut self.gpu_vp),
            ("source", &mut self.source),
            ("vp_submit", &mut self.convert),
            ("mft_input", &mut self.input),
            ("mft_output", &mut self.output),
            ("input_to_output", &mut self.latency),
            ("sink", &mut self.mux),
            ("capture_age", &mut self.capture_age),
        ] {
            if v.is_empty() {
                continue;
            }
            v.sort_unstable();
            let p = |pct: usize| {
                v[(v.len() * pct).div_ceil(100).saturating_sub(1)].as_secs_f64() * 1000.
            };
            println!(
                "stage={label} n={} ms_min={:.4} median={:.4} p99={:.4} max={:.4}",
                v.len(),
                p(0),
                p(50),
                p(99),
                p(100)
            );
        }
        self.queue.sort_unstable();
        if let Some(max) = self.queue.last() {
            println!(
                "outstanding_after_input median={} p99={} max={max}",
                self.queue[self.queue.len() / 2],
                self.queue[(self.queue.len() * 99).div_ceil(100) - 1]
            );
        }
    }
}
pub unsafe fn cpu(thread: bool) -> Result<f64> {
    let (mut a, mut b, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if thread {
        GetThreadTimes(GetCurrentThread(), &mut a, &mut b, &mut k, &mut u)?;
    } else {
        GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u)?;
    }
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    Ok((ticks(k) + ticks(u)) as f64 * 1e-7)
}
pub unsafe fn qpc_hns() -> Result<i64> {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut ticks, mut frequency) = (0, 0);
    QueryPerformanceFrequency(&mut frequency)?;
    QueryPerformanceCounter(&mut ticks)?;
    Ok((ticks as i128 * 10_000_000 / frequency as i128) as i64)
}
