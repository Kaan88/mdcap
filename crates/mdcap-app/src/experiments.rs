//! Pipe-driven test roles. These instances have no resident, clipboard, or library.

use mdcap_capture::{Clock, Warm};
use std::io::{self, BufRead, Write};

pub(crate) fn hover() -> i32 {
    match mdcap_capture::hover_probe() {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

pub(crate) fn fixture() -> i32 {
    match mdcap_capture::fp16_fixture() {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

pub(crate) fn warm(mode: Option<&str>) -> i32 {
    match warm_run(mode) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

fn warm_run(mode: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let mut warm = match mode {
        Some("baseline") => None,
        Some("duplication") => Some(Warm::new(true)?),
        Some("device") => Some(Warm::new(false)?),
        _ => return Err("Expected baseline, duplication or device".into()),
    };
    let clock = Clock::new()?;
    let mut out = io::stdout().lock();
    writeln!(out, "ready")?;
    out.flush()?;
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line == "quit" {
            break;
        }
        let key = line.parse()?;
        match warm
            .as_mut()
            .ok_or("No GPU held for baseline")?
            .capture(clock, key)
        {
            Ok((pixels, visible)) => writeln!(out, "sample {pixels} {visible}")?,
            Err(error) => writeln!(out, "failed {error}")?,
        }
        out.flush()?;
    }
    Ok(())
}
