//! The built `mdcap.exe` imports no graphics library.
//!
//! In S1, the first window of a process with `dxgi.dll` loaded committed a 51 MiB private region
//! on the owner's PC, so the resident must never load DXGI, Direct3D or composition. This reads
//! the executable Cargo just built (and the release build, when there is one) and fails if any
//! name of `mdcap::pe::FORBIDDEN` is in its import or delay-import table.

use std::path::{Path, PathBuf};

fn check(exe: &Path, require_user32: bool) {
    let bytes = std::fs::read(exe).unwrap_or_else(|e| panic!("cannot read {}: {e}", exe.display()));
    let imports = mdcap::pe::imports(&bytes).unwrap_or_else(|e| panic!("{}: {e}", exe.display()));
    assert!(
        imports
            .normal
            .iter()
            .any(|n| n.eq_ignore_ascii_case("kernel32.dll")),
        "{}: import table was not read",
        exe.display()
    );
    assert!(
        !require_user32
            || imports
                .normal
                .iter()
                .any(|n| n.eq_ignore_ascii_case("user32.dll")),
        "{}: the import table was not read (no user32.dll in {:?})",
        exe.display(),
        imports.normal
    );
    let bad = imports.forbidden();
    assert!(
        bad.is_empty(),
        "{} imports graphics libraries {bad:?}; imports {:?}, delayed {:?}",
        exe.display(),
        imports.normal,
        imports.delayed
    );
    println!(
        "{}: imports {:?}, delayed {:?}",
        exe.display(),
        imports.normal,
        imports.delayed
    );
}

#[test]
fn the_resident_executable_imports_no_graphics_library() {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_mdcap"));
    check(&built, true);
    // This binary makes the currently unused settings paths reachable to the linker.
    check(
        &PathBuf::from(env!("CARGO_BIN_EXE_mdcap-settings-import-probe")),
        false,
    );
    // The release build beside it, when it exists, is the one that ships.
    if let Some(target) = built.parent().and_then(Path::parent) {
        let release = target.join("release").join("mdcap.exe");
        if release.exists() {
            check(&release, true);
        }
    }
}
