use std::{env, fs, path::PathBuf, slice};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::core::{PCSTR, s};

fn main() {
    println!("cargo:rerun-if-changed=src/overlay.hlsl");
    let source = include_bytes!("src/overlay.hlsl");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for (entry, profile, file) in [
        (s!("vertex_main"), s!("vs_5_0"), "overlay.vs"),
        (s!("pixel_main"), s!("ps_5_0"), "overlay.ps"),
    ] {
        let mut code = None;
        let mut messages = None;
        unsafe {
            let result = D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                PCSTR::null(),
                None,
                None,
                entry,
                profile,
                D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &mut code,
                Some(&mut messages),
            );
            if let Some(messages) = messages {
                let bytes = slice::from_raw_parts(
                    messages.GetBufferPointer().cast(),
                    messages.GetBufferSize(),
                );
                assert!(bytes.is_empty(), "{}", String::from_utf8_lossy(bytes));
            }
            result.unwrap();
            let code = code.unwrap();
            let bytes = slice::from_raw_parts(code.GetBufferPointer().cast(), code.GetBufferSize());
            fs::write(output.join(file), bytes).unwrap();
        }
    }
}
