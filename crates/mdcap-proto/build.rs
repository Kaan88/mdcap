//! Stamps the wire version every role must share.
//!
//! The resident and the app executable ship and update together, so mixed versions are not
//! supported. The stamp is the wire revision, the workspace package version and, for a release
//! build, the build id the release script passes in `MDCAP_BUILD_ID` (the commit). It is not a
//! hash of the sources: that would rebuild every crate on every edit.

/// Raised whenever a message's shape or meaning changes.
const WIRE_REVISION: u32 = 2;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=MDCAP_BUILD_ID");
    let package = std::env::var("CARGO_PKG_VERSION").unwrap();
    let build = std::env::var("MDCAP_BUILD_ID").unwrap_or_default();
    let build: String = build
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(40)
        .collect();
    let stamp = if build.is_empty() {
        format!("v{WIRE_REVISION}-{package}")
    } else {
        format!("v{WIRE_REVISION}-{package}-{build}")
    };
    println!("cargo:rustc-env=MDCAP_WIRE_VERSION={stamp}");
}
