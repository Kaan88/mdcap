[CmdletBinding()]
param(
    [ValidateSet('regression', 'r26', 'gpu-held', 'r19c')][string[]]$Phase,
    [ValidateSet('regression', 'r26', 'gpu-held', 'r19c')][string[]]$Skip,
    [string]$Out,
    [switch]$DryRun,
    [switch]$Preflight,
    [switch]$Offline,
    [switch]$AllowPowerChange,
    [switch]$DesignHardware,
    [string]$R17Endpoint,
    [string]$SourceCommit
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$estimates = [ordered]@{ regression = 28; r26 = 23; 'gpu-held' = 37; r19c = 5 }
$selected = @($estimates.Keys | Where-Object {
    (!$Phase -or $_ -in $Phase) -and $_ -notin $Skip
})
$hardware = if ($DesignHardware) { 'DESIGN reference hardware (owner-confirmed)' } else { 'other hardware' }
if ($DryRun) {
    if ($Preflight) {
        'Preflight only (~1 min). No build, task registration, recordings, or settings changes.'
        return
    }
    "Hardware label: $hardware"
    $buildEstimate = if ($Offline) { 5 } else { 12 }
    "release build  ~$buildEstimate min (cold estimate; offline when requested)"
    $total = $buildEstimate
    foreach ($name in $selected) {
        $note = switch ($name) {
            regression { 'ordinary workspace suite, then exact ignored assertions' }
            r26 { 'native 10 min, four kill/recovery cases, editor, window, disk, idle, playback; HDR this PC only' }
            'gpu-held' { 'THIS PC ONLY: A/B, BitBlt, D 2/60/600 s and display-off, AcquireOnly, warm tests' }
            r19c { 'controls x3, minimize, bar/pill screenshots at current scale, deferred editors' }
        }
        $minutes = if ($name -eq 'gpu-held' -and !$DesignHardware) { 0 } else { $estimates[$name] }
        '{0,-14} ~{1,2} min  {2}' -f $name, $minutes, $note
        $total += $minutes
    }
    "Estimated total: ~$total min (plus human checks)"
    if ($AllowPowerChange) {
        'AC display and sleep timeouts: set to Never during live work, then restore exact values.'
    } else {
        'AC display and sleep timeouts would be set to Never and restored with -AllowPowerChange.'
    }
    return
}

if ($env:OS -ne 'Windows_NT') { throw 'This batch requires Windows.' }
if (!$Preflight -and !$selected.Count) { throw 'No phase selected.' }
if (!$Preflight -and ($env:CARGO_TARGET_DIR -or $env:CARGO_BUILD_TARGET_DIR)) {
    throw 'Remove the Cargo target directory override before running this batch.'
}

. (Join-Path $PSScriptRoot 'live-batch-support.ps1')
Add-Type -Path (Join-Path $PSScriptRoot 'live-batch-native.cs')

$bundlePaths = @(
    (Join-Path $env:LOCALAPPDATA 'Microsoft\WinGet\Links'),
    'C:\Program Files\Shutter Encoder\app\Library',
    'C:\Program Files\Shutter Encoder\Library'
)
$originalPath = $env:PATH
if (!$Preflight) {
    $env:PATH += ';' + (($bundlePaths | Where-Object { Test-Path -LiteralPath $_ -PathType Container }) -join ';')
}
if ($Preflight) {
    Get-LiveBatchPreflight | ConvertTo-Json -Depth 7
    return
}

if (!$Out) { $Out = Join-Path $env:LOCALAPPDATA 'mdcap\live-batch' }
$run = Join-Path ([IO.Path]::GetFullPath($Out)) ('{0:yyyyMMdd-HHmmss-fff}-{1}' -f [DateTime]::Now, $PID)
[IO.Directory]::CreateDirectory($run) | Out-Null
if ($env:MDCAP_BATCH_RUN_POINTER) { [IO.File]::WriteAllText($env:MDCAP_BATCH_RUN_POINTER, $run) }
if (!$SourceCommit) {
    $git = Get-Command git.exe -ErrorAction SilentlyContinue
    if ($git) { $SourceCommit = [string](& $git.Source -C $repo rev-parse HEAD 2>$null) }
}
if (!$SourceCommit) { $SourceCommit = 'unknown' }

$rows = [System.Collections.Generic.List[object]]::new()
$cursor = $null
$audio = $null
$power = $null
$exitCode = 0
try {
    $baseline = Get-LiveBatchPreflight
    $baseline | ConvertTo-Json -Depth 7 | Set-Content -LiteralPath (Join-Path $run 'preflight.json') -Encoding UTF8
    if (!$baseline.Interactive -or !$baseline.Unlocked) {
        throw 'Run in a signed-in, unlocked interactive Windows session. For SSH use the remote launcher.'
    }
    $ownProcesses = @(Get-Process -Name 'mdcap', 'mdcap-app', 'mdcap-fake-app' -ErrorAction SilentlyContinue)
    if ($ownProcesses.Count) {
        throw ('Exit mdcap and its standby/recorder first. Found PID(s) ' + ($ownProcesses.Id -join ', '))
    }
    $cargo = (Get-Command cargo.exe -ErrorAction Stop).Source
    $cargoFlags = @('--release', '--locked')
    if ($Offline) {
        $cargoFlags += '--offline'
        $oldOffline = $env:CARGO_NET_OFFLINE
        $env:CARGO_NET_OFFLINE = 'true'
    }
    $buildEstimate = if ($Offline) { 5 } else { 12 }
    $build = Invoke-BatchStage 'build' 'release' $buildEstimate {
        Invoke-BatchCommand $cargo (@('build', '--workspace') + $cargoFlags) -Cargo -TimeoutSeconds 3600
    }
    if (!$build) { throw 'Release build failed. See build-release logs.' }

    $audio = [LiveBatchAudio]::Defaults()
    $cursor = [LiveBatchDesktop]::Cursor()
    if ($AllowPowerChange) {
        $power = Get-BatchPowerState
        Set-BatchPowerState $power -Never
    } else {
        Write-Host 'AC display/sleep would be set to Never and restored with -AllowPowerChange.'
    }

    $regression = @(Import-Csv -LiteralPath (Join-Path $PSScriptRoot 'live-batch-tests.csv') | Where-Object { !$_.Exclude })
    foreach ($name in $selected) {
        try { switch ($name) {
            regression {
                [void](Invoke-BatchStage 'regression' 'ordinary-workspace' 4 {
                    Invoke-BatchCommand $cargo (@('test', '--workspace') + $cargoFlags) -Cargo -TimeoutSeconds 1200
                } -Timing)
                foreach ($entry in $regression) {
                    if ($entry.Scope -eq 'gpu-held') {
                        Add-BatchRow 'regression' $entry.Test SKIPPED 'Covered by the gpu-held phase, this PC only' 0
                    } else { Invoke-BatchTest $entry 'regression' }
                }
            }
            r26 { Invoke-R26 }
            'gpu-held' {
                Invoke-GpuHeld
            }
            r19c {
                foreach ($entry in $regression | Where-Object { $_.Test -match 'live_controls_are_excluded_and_do_not_activate|minimized_window_hides_and_restores_recording_bar' }) {
                    Invoke-BatchTest $entry 'r19c'
                }
                [void](Invoke-BatchStage 'r19c' 'bar-and-pill' 1 {
                    Invoke-ControlScreens
                    Set-StageOutcome REVIEW 'Inspect the PNGs. Other scaling levels need a manual setting change and rerun.'
                } -Timing)
                [void](Invoke-BatchStage 'r19c' 'deferred-editor' 2 {
                    Invoke-Evidence 'r19c-deferred' 180
                } -Timing)
            }
        } } catch {
            Add-BatchRow $name 'phase-error' FAIL $_.Exception.Message 0
        }
    }
} catch {
    $exitCode = 1
    Add-BatchRow 'session' 'setup-or-interruption' 'FAIL' $_.Exception.Message 0
} finally {
    foreach ($resource in @('power', 'audio', 'cursor')) {
        try {
            switch ($resource) {
                power { if ($null -ne $power) { Set-BatchPowerState $power } }
                audio { if ($null -ne $audio) { [LiveBatchAudio]::Restore($audio) } }
                cursor { if ($null -ne $cursor) { [LiveBatchDesktop]::RestoreCursor($cursor) } }
            }
        } catch {
            Add-BatchRow 'session' "restore-$resource" 'FAIL' $_.Exception.Message 0
            $exitCode = 1
        }
    }
    $env:PATH = $originalPath
    if (Test-Path variable:oldOffline) { $env:CARGO_NET_OFFLINE = $oldOffline }
    if (@($rows | Where-Object Status -eq FAIL).Count) { $exitCode = 1 }
    Write-BatchSummary
}
Write-Host "Batch results in $run"
exit $exitCode
