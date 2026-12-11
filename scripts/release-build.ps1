function Clear-MdcapNativeCodecArtifacts($Cargo = 'cargo') {
    # These two resolved packages have native build scripts. Cargo must not reuse
    # the output of a previous build that discovered a local vcpkg installation.
    # Cargo clean selects all resolved versions by package name.
    & $Cargo clean --release --locked -p libwebp-sys2
    if ($LASTEXITCODE -ne 0) { throw "Could not clear release libwebp build artifacts ($LASTEXITCODE)." }
}
