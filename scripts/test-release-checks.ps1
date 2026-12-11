$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-imports.ps1')
. (Join-Path $PSScriptRoot 'release-build.ps1')
$script:cleanArgs = @()
Clear-MdcapNativeCodecArtifacts {
    $script:cleanArgs = $args
    $global:LASTEXITCODE = 0
}
if (($script:cleanArgs -join ' ') -cne 'clean --release --locked -p libwebp-sys2') {
    throw 'Release must clean both native WebP packages in the default Cargo target directory.'
}
$config = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot '../.cargo/config.toml')
if ($config -notmatch '(?m)^VCPKGRS_NO_LIBWEBP\s*=\s*\{\s*value\s*=\s*"1"\s*,\s*force\s*=\s*true\s*\}') {
    throw 'Cargo must force the vendored libwebp build even when the caller supplies a vcpkg environment.'
}
Assert-MdcapReleaseImports 'mdcap-app.exe' @('KERNEL32.dll', 'mfplat.dll')
foreach ($dll in 'libwebp.dll', 'dav1d.dll', 'jxl.dll', 'arbitrary-codec.dll', 'VCRUNTIME140.dll') {
    $failure = $null
    try {
        Assert-MdcapReleaseImports 'mdcap-app.exe' @('kernel32.dll', $dll)
    } catch {
        $failure = $_
    }
    if (!$failure -or $failure.Exception.Message -notlike "*$dll*") {
        throw "Import validation accepted $dll."
    }
}
