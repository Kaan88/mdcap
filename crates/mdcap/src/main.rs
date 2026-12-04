//! `mdcap.exe`: the resident, or a short-lived command to the running one.
//!
//! See [`mdcap::args`] for the command line. The program has no console window (Windows
//! subsystem); the commands that print (`--selftest`, `--takeover`, `--restore` and errors)
//! attach to the console of the program that started them, if there is one.

#![windows_subsystem = "windows"]

fn main() {
    #[cfg(windows)]
    std::process::exit(mdcap::sys::entry(std::env::args().skip(1)));
    #[cfg(not(windows))]
    {
        eprintln!("mdcap runs on Windows only");
        std::process::exit(2);
    }
}
