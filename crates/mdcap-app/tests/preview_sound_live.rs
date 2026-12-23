//! Run by the ignored flash/click test, on a process's main thread for the editor host.
#![deny(unsafe_code)]

#[cfg(windows)]
#[allow(dead_code, unused_imports, unsafe_code)] // The live runner includes the editor and its native text dialog.
#[path = "../src/annotation.rs"]
mod annotation;

#[cfg(windows)]
#[path = "../src/mf.rs"]
mod mf;

#[cfg(windows)]
#[allow(dead_code, unused_imports)] // The editor starts a pin.
#[path = "../src/pin.rs"]
mod pin;

#[cfg(windows)]
#[allow(dead_code, unused_imports, unsafe_code)] // The editor's text mode comes with the editor.
#[path = "../src/recognise.rs"]
mod recognise;

#[cfg(windows)]
#[allow(dead_code, unused_imports)] // Only the live test is used in this binary.
#[path = "../src/ui.rs"]
mod ui;

#[cfg(windows)]
#[allow(dead_code, unused_imports)] // The Updates page comes with the editor's window.
#[path = "../src/update.rs"]
mod update;

fn main() {
    #[cfg(windows)]
    if std::env::args().any(|arg| arg == "--run-live-r24") {
        ui::tests::run_flash_click();
    }
}
