//! mdcap's updater: is there a newer release, and its Setup downloaded, checked and started.
//!
//! The source is one small file, `hub.txt`, that every release carries (Hub's contract,
//! `docs/RELEASE.md`). It is asked for at `releases/latest`, which GitHub resolves to the newest
//! release that is neither a draft nor a prerelease. Nothing about the user, the PC or the
//! installed version is sent: a request holds the address and the user agent `mdcap`.
//!
//! - [`manifest`] reads `hub.txt`, strictly: one wrong line refuses all of it.
//! - [`check`] asks a [`Transport`] for it and compares versions.
//! - [`state`] is what the user sees: the words and buttons of Settings and of the main window's
//!   bar, apart from any drawing.
//! - [`stage`] is the updater's own folder: what was found last, what was announced, the
//!   downloaded Setup, and what became of the last installation.
//! - [`setup`] runs the checked Setup and says what its exit code means.
//! - [`http`] is the system's edge: `GET` over WinHTTP, the only `unsafe` code here.
//!
//! What decides *when* any of this runs (the user's settings, Hub's marker, a capture in
//! progress) is the caller's.

#![deny(unsafe_code)]

pub mod check;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod http;
pub mod manifest;
pub mod setup;
pub mod stage;
pub mod state;

pub use check::{Answer, Failure, Transport, check};
pub use manifest::{Offer, Setup};
pub use mdshared_app::update::Version;
pub use stage::Stage;
pub use state::{Model, Place};

/// Where the newest release's manifest is.
pub const MANIFEST_URL: &str = "https://github.com/Kaan88/mdcap/releases/latest/download/hub.txt";
/// Where every file of a release is.
pub const DOWNLOADS: &str = "https://github.com/Kaan88/mdcap/releases/download/";
/// The page of one release is this and its tag.
pub const RELEASE_PAGES: &str = "https://github.com/Kaan88/mdcap/releases/tag/";
/// The page with every release.
pub const RELEASES_PAGE: &str = "https://github.com/Kaan88/mdcap/releases";
/// The whole user agent. No version: a server has no use for it.
pub const USER_AGENT: &str = "mdcap";
/// The uninstall key of mdcap's Setup (`packaging/windows/mdcap.iss`), under `HKEY_CURRENT_USER`.
pub const UNINSTALL: &str = "{F4461865-8F2D-44DD-9603-B7F0EB28112D}_is1";

/// Whether Hub has taken over mdcap's updates: its marker is there. When that cannot be told,
/// the answer is yes, because two programs must never install the same update.
pub fn managed_by_hub(local_app_data: &std::path::Path) -> bool {
    local_app_data
        .join("Hub")
        .join("managed")
        .join("mdcap")
        .try_exists()
        .unwrap_or(true)
}

#[cfg(test)]
pub(crate) mod testing {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A folder of a test's own, removed when dropped.
    pub struct Scratch(PathBuf);

    impl Scratch {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "mdcap-update-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_manages_updates_while_its_marker_exists() {
        let dir = testing::Scratch::new();
        assert!(!managed_by_hub(dir.path()));
        let managed = dir.path().join("Hub").join("managed");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(managed.join("mdview"), "hub").unwrap();
        assert!(!managed_by_hub(dir.path()));
        std::fs::write(managed.join("mdcap"), "hub").unwrap();
        assert!(managed_by_hub(dir.path()));
        std::fs::remove_file(managed.join("mdcap")).unwrap();
        assert!(!managed_by_hub(dir.path()));
    }

    /// The installer, the release script and this crate name the same installation.
    #[test]
    fn the_uninstall_key_is_the_installers() {
        let iss = include_str!("../../../packaging/windows/mdcap.iss");
        let guid = UNINSTALL
            .strip_prefix('{')
            .and_then(|rest| rest.strip_suffix("}_is1"))
            .unwrap();
        assert!(iss.contains(&format!("#define AppGuid \"{guid}\"")));
        assert!(iss.contains("AppId={{{#AppGuid}}"));
    }
}
