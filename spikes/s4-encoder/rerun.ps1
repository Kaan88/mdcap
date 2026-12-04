# Run from any directory. Keep Cargo artifacts, external-test files and recordings in this spike.
$ErrorActionPreference = 'Stop'
$spike = $PSScriptRoot
$project = (Resolve-Path (Join-Path $spike '..\..')).Path
$output = Join-Path $spike 'out'
[void][IO.Directory]::CreateDirectory($output)
$originalPath = $env:PATH
$originalTemp = $env:TEMP
$originalTmp = $env:TMP
$originalTarget = $env:CARGO_TARGET_DIR
Push-Location $project
try {
    if (-not (Get-Command ffprobe -ErrorAction SilentlyContinue)) {
        $env:PATH += ';C:\Program Files\Shutter Encoder\app\Library'
    }
    $env:TEMP = $output
    $env:TMP = $output
    $env:CARGO_TARGET_DIR = Join-Path $output 'mux-cargo'
    cargo test --locked -p mdcap-mux -- --include-ignored
    if ($LASTEXITCODE -ne 0) { throw 'Muxer tests failed' }
    cargo clippy --locked -p mdcap-mux --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw 'Muxer Clippy checks failed' }

    Set-Location $spike
    $env:CARGO_TARGET_DIR = Join-Path $output 'target'
    cargo run --release --locked -- mux-test
    if ($LASTEXITCODE -ne 0) { throw 'Mux matrix failed. See the printed run directory.' }
} finally {
    Pop-Location
    $env:PATH = $originalPath
    $env:TEMP = $originalTemp
    $env:TMP = $originalTmp
    $env:CARGO_TARGET_DIR = $originalTarget
}
