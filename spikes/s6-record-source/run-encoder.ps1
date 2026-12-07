param(
    [ValidateSet('keys', 'starts', 'matrix', 'endurance')]
    [string]$Mode,
    [int]$StartsPerCase = 20,
    [ValidateSet('h264', 'hevc', 'av1')]
    [string[]]$KeyCodecs = @('h264', 'hevc', 'av1'),
    [string]$MatrixCase
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$bin = Join-Path $root 'target/work-s0/release'
$encoder = Join-Path $bin 's4-encoder.exe'
$source = Join-Path $bin 's6-record-source.exe'
$ffmpegDir = 'C:\Program Files\Shutter Encoder\app\Library'
$env:PATH = "$ffmpegDir;$env:PATH"
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$output = Join-Path $PSScriptRoot "out/$Mode-$stamp"
[void][IO.Directory]::CreateDirectory($output)
Write-Output "encoder_output=$output"

function Invoke-Record([string]$Name, [string[]]$Options) {
    $log = Join-Path $output "$Name.txt"
    & $encoder record @Options *> $log
    $status = $LASTEXITCODE
    Add-Content -LiteralPath (Join-Path $output 'verdicts.txt') -Value "$Name exit=$status"
    if ($status -ne 0) { Write-Output "$Name failed. See $log" }
}

function Start-Motion([string]$Name) {
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        $tag = "$Name-$attempt"
        $path = Join-Path $output "$tag.motion.csv"
        $proc = Start-Process -FilePath $source -ArgumentList ('motion 120 "' + $path + '"') -WindowStyle Hidden -PassThru `
            -RedirectStandardOutput (Join-Path $output "$tag.motion.txt") `
            -RedirectStandardError (Join-Path $output "$tag.motion.err.txt")
        $until = [datetime]::UtcNow.AddSeconds(25)
        while (!(Test-Path -LiteralPath $path) -and !$proc.HasExited -and [datetime]::UtcNow -lt $until) {
            Start-Sleep -Milliseconds 50
        }
        if ((Test-Path -LiteralPath $path) -and !$proc.HasExited) { return $proc }
        if (!$proc.HasExited) { $proc.Kill(); $proc.WaitForExit() }
        Write-Output "Motion producer did not start in $tag" | Out-Host
    }
    throw "Motion producer could not start for $Name"
}

$common = @('--fps', '143', '--region', '3440x1440', '--mux', 'mdcap')
switch ($Mode) {
    'keys' {
        foreach ($codec in $KeyCodecs) {
            $options = $common + @('--codec', $codec, '--seconds', '5', '--force-keys', '--synthetic', '--variable')
            if ($codec -eq 'h264') { $options += @('--level', '60') }
            Invoke-Record $codec $options
        }
    }
    'starts' {
        foreach ($preset in @('cold', 'armed', 'cold-countdown', 'armed-countdown')) {
            $motion = Start-Motion $preset
            try {
                $options = $common + @('--codec', 'h264', '--seconds', '1', '--level', '60', '--force-keys', '--audio-delay-ms', '272')
                if ($preset.StartsWith('armed')) { $options += @('--arm-ms', '500') }
                if ($preset.EndsWith('countdown')) { $options += @('--countdown-ms', '1000') }
                for ($i = 1; $i -le $StartsPerCase; $i++) {
                    if ($motion.HasExited) { $motion = Start-Motion "$preset-restart-$i" }
                    Invoke-Record "$preset-$i" $options
                }
            } finally {
                if (!$motion.HasExited) { $motion.Kill(); $motion.WaitForExit() }
            }
        }
    }
    'matrix' {
        $options = if ($MatrixCase) { @('--case', $MatrixCase) } else { @() }
        & $encoder mux-test @options *> (Join-Path $output 'matrix.txt')
        $status = $LASTEXITCODE
        Add-Content -LiteralPath (Join-Path $output 'verdicts.txt') -Value "matrix exit=$status"
        Get-Content -LiteralPath (Join-Path $output 'matrix.txt') -Tail 12
    }
    'endurance' {
        $env:CARGO_TARGET_DIR = Join-Path $root 'target/work-s0'
        cargo build --manifest-path (Join-Path $root 'spikes/s4-encoder/Cargo.toml') --release --locked --offline
        if ($LASTEXITCODE -ne 0) { throw 'S4 release build failed' }
        & $PSCommandPath -Mode keys -KeyCodecs h264
        foreach ($codec in @('av1', 'hevc')) {
            & nvidia-smi '--query-gpu=name,driver_version,utilization.gpu,utilization.memory,memory.used' '--format=csv' *> (Join-Path $output "$codec.gpu-before.txt")
            Invoke-Record $codec ($common + @('--codec', $codec, '--seconds', '600', '--synthetic'))
        }
    }
}
Get-Content -LiteralPath (Join-Path $output 'verdicts.txt')
