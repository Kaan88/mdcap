use std::time::Duration;
use windows::{
    core::*,
    Win32::{
        Foundation::FILETIME,
        System::{Performance::*, Threading::*},
    },
};

pub struct Clock(i64);
impl Clock {
    pub fn new() -> Result<Self> {
        let mut hz = 0;
        unsafe { QueryPerformanceFrequency(&mut hz)? };
        Ok(Self(hz))
    }
    pub fn ns100(&self, raw: i64) -> i64 {
        (i128::from(raw) * 10_000_000 / i128::from(self.0)) as i64
    }
    pub fn now(&self) -> Result<i64> {
        let mut raw = 0;
        unsafe { QueryPerformanceCounter(&mut raw)? };
        Ok(self.ns100(raw))
    }
}

pub fn cpu() -> Result<f64> {
    let [mut creation, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )?
    };
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Ok((ticks(kernel) + ticks(user)) as f64 / 10_000_000.)
}

pub fn distribution(label: &str, mut values: Vec<f64>) {
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        println!("{label}_ms n=0");
        return;
    }
    let get = |q: f64| values[((values.len() as f64 * q).ceil() as usize).saturating_sub(1)];
    println!(
        "{label}_ms n={} p50={:.4} p95={:.4} p99={:.4} max={:.4}",
        values.len(),
        get(0.5),
        get(0.95),
        get(0.99),
        get(1.)
    );
}

pub fn gpu_distribution(label: &str, durations: Vec<Duration>) {
    distribution(
        label,
        durations
            .into_iter()
            .map(|d| d.as_secs_f64() * 1000.)
            .collect(),
    );
}
