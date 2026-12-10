//! Checks the optional Windows media platform before entering delay-loaded code.

#![allow(unsafe_code)]

use std::sync::OnceLock;
use windows::{
    Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    core::w,
};

pub(crate) fn require() -> Result<(), &'static str> {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    AVAILABLE
        .get_or_init(probe)
        .then_some(())
        .ok_or(mdcap_model::recording::MEDIA_FEATURE_PACK_REQUIRED)
}

fn probe() -> bool {
    // SAFETY: The DLL name is a static wide string. Keep the System32 module loaded
    // for all subsequent delayed imports in this process.
    unsafe { LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_ok()
}
