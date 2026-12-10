use std::{env, fs, path::PathBuf, process::Command};

fn embed_resource(bin: &str, description: &str) {
    println!("cargo::rerun-if-changed=../../packaging/windows/resource.rs");
    println!("cargo::rerun-if-changed=../../packaging/windows/mdcap.ico");
    println!("cargo::rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }

    let rc = resource_compiler().expect("install the Windows SDK resource compiler (rc.exe)");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // Run rc.exe from OUT_DIR and use relative paths so the RC source works even in a
    // checkout with non-ASCII characters in its path.
    fs::copy("../../packaging/windows/mdcap.ico", out.join("mdcap.ico")).unwrap();
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let major = env::var("CARGO_PKG_VERSION_MAJOR").unwrap();
    let minor = env::var("CARGO_PKG_VERSION_MINOR").unwrap();
    let patch = env::var("CARGO_PKG_VERSION_PATCH").unwrap();
    let numeric = format!("{major},{minor},{patch},0");
    let script = format!(
        r#"1 ICON "mdcap.ico"
1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS 0x40004
FILETYPE 1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "Kaan88\0"
            VALUE "FileDescription", "{description}\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "InternalName", "{bin}\0"
            VALUE "OriginalFilename", "{bin}.exe\0"
            VALUE "ProductName", "mdcap\0"
            VALUE "ProductVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );
    fs::write(out.join("mdcap.rc"), script).unwrap();
    let status = Command::new(rc)
        .current_dir(&out)
        .args(["/nologo", "/fo", "mdcap.res", "mdcap.rc"])
        .status()
        .expect("run rc.exe");
    assert!(status.success(), "rc.exe failed: {status}");
    println!(
        "cargo::rustc-link-arg-bin={bin}={}",
        out.join("mdcap.res").display()
    );
}

fn resource_compiler() -> Option<PathBuf> {
    let paths = env::var_os("PATH").unwrap_or_default();
    if let Some(rc) = env::split_paths(&paths)
        .map(|dir| dir.join("rc.exe"))
        .find(|rc| rc.is_file())
    {
        return Some(rc);
    }
    let sdk = env::var_os("WindowsSdkDir")
        .map(PathBuf::from)
        .or_else(|| {
            Some(PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10"))
        })?;
    let host = match env::var("HOST").ok()?.split('-').next()? {
        "aarch64" => "arm64",
        "i686" => "x86",
        _ => "x64",
    };
    fs::read_dir(sdk.join("bin"))
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(host).join("rc.exe"))
        .filter(|rc| rc.is_file())
        .max()
}
