#![allow(unsafe_op_in_unsafe_fn)]

#[path = "../round3/parent.rs"]
mod standby_parent;
#[path = "../tray_probe.rs"]
mod tray_probe;

fn main() {
    let result = unsafe { run() };
    if let Err(error) = result {
        eprintln!("s1-tray-probe: {error}");
        std::process::exit(1);
    }
}

unsafe fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mode = args.first().map_or("", String::as_str);
    if matches!(mode, "--standby" | "--r3-standby") {
        let exe = std::env::current_exe()?.with_file_name("s1-overlay.exe");
        return standby_parent::resident(
            &exe,
            &args,
            mode == "--standby" || args.iter().any(|arg| arg == "--with-tray"),
        );
    }
    tray_probe::run(mode)
}
