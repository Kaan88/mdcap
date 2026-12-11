#![cfg(windows)]

use std::{path::PathBuf, process::Command};

fn powershell(script: &str, args: &[&str]) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let shell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let output = Command::new(shell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(root.join("scripts").join(script))
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn release_notices_match_locked_package_sources() {
    powershell(
        "third-party-notices.ps1",
        &["-Check", "-Cargo", env!("CARGO")],
    );
}

#[test]
fn release_import_check_rejects_unlisted_codec_dlls() {
    powershell("test-release-checks.ps1", &[]);
}

#[test]
fn source_attributions_and_vendored_toolkit_license_are_packaged() {
    powershell("test-source-notices.ps1", &["-Cargo", env!("CARGO")]);
}
