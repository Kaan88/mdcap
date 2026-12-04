mod fast;
mod hdr;
mod parent;
mod standby;

use crate::{Clock, Result, round2};
use std::{thread, time::Duration};
use windows::Win32::UI::{HiDpi::*, WindowsAndMessaging::*};

pub unsafe fn entry(args: Vec<String>) -> Result<()> {
    let clock = Clock::new()?;
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
    let mut msg = MSG::default();
    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    match args[0].as_str() {
        "--r3-fast" => {
            let cfg = fast::Options::parse(args.get(1).ok_or("missing fast variant")?)?;
            let n = args.get(2).map(|n| n.parse()).transpose()?.unwrap_or(3);
            for _ in 0..n {
                let start = round2::hotkey_stamp(clock)?;
                fast::automatic(clock, start, cfg, "local")?;
                thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        }
        "--standby" | "--r3-standby" => parent::resident(&std::env::current_exe()?, &args, false),
        "--r3-capture-child" => standby::child(clock, &args),
        "--r3-colour" => hdr::colour(clock),
        "--r3-hdr-check" => hdr::fixture(clock, args.get(1).is_some_and(|value| value == "blink")),
        _ => Err("unknown round-three mode".into()),
    }
}
