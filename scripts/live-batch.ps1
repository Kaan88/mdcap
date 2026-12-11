[CmdletBinding()]
param(
    [ValidateSet('regression', 'r26', 'gpu-held', 'r19c', 'product-record')][string[]]$Phase,
    [ValidateSet('regression', 'r26', 'gpu-held', 'r19c', 'product-record')][string[]]$Skip,
    [ValidateNotNullOrEmpty()][string[]]$Only,
    [string]$Out,
    [switch]$DryRun,
    [switch]$Preflight,
    [switch]$Offline,
    [switch]$OnAcOnly,
    [string]$Restore,
    [switch]$StorageOnly,
    [switch]$DesignHardware,
    [string]$R17Endpoint,
    [string]$RequestControl,
    [switch]$ProductRecordProfile,
    [switch]$Interactive
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$estimates = [ordered]@{ regression = 28; r26 = 32; 'gpu-held' = 37; r19c = 5; 'product-record' = 9 }
$selected = @($estimates.Keys | Where-Object {
    (!$Phase -or $_ -in $Phase) -and $_ -notin $Skip
})
$hardware = if ($DesignHardware) { 'DESIGN reference requested (see measured modes per stage)' } else { 'other hardware' }
if ($ProductRecordProfile -and 'product-record' -notin $Phase) {
    throw '-ProductRecordProfile requires -Phase product-record.'
}
if ($Interactive -and ($RequestControl -or !$ProductRecordProfile)) {
    throw '-Interactive is for a local -Phase product-record -ProductRecordProfile run with an operator.'
}
. (Join-Path $PSScriptRoot 'live-batch-stages.ps1')
. (Join-Path $PSScriptRoot 'live-batch-product-record.ps1')
if (!$Restore -and !$Preflight) {
    $inventory = @(Import-Csv -LiteralPath (Join-Path $PSScriptRoot 'live-batch-tests.csv') | Where-Object { !$_.Exclude })
    $regression = @($inventory | Where-Object Scope -ne 'product-record')
    if ($Only) {
        $stagePlan = @(Get-BatchStagePlan $selected $inventory $Only)
        if (!$stagePlan.Count) { throw "No stages matched -Only $($Only -join ', ') in the selected phases." }
        $selected = @($selected | Where-Object { $_ -in $stagePlan.Phase })
    }
}
if ($DryRun) {
    & (Join-Path $PSScriptRoot 'live-batch-parse.ps1')
    if ($Restore) {
        "Recovery plan for $Restore. Validate the journal, retry disk cleanup, and restore saved desktop state in the original user's session."
        return
    }
    if ($Preflight) {
        'Preflight only (~1 min). No build, task registration, recordings, or settings changes.'
        return
    }
    "Hardware label: $hardware"
    $buildEstimate = if ($Offline) { 15 } else { 20 }
    "release build  ~$buildEstimate min (cold planning estimate; incremental builds may be shorter)"
    $total = $buildEstimate
    foreach ($name in $selected) {
        $note = switch ($name) {
            regression { 'ordinary workspace suite, then exact ignored assertions' }
            r26 { 'native 10 min, four kill/recovery cases, editor, window, disk, idle, full decode; HDR this PC only' }
            'gpu-held' { 'THIS PC ONLY: A/B, BitBlt, D 2/60/600 s and display-off, AcquireOnly, warm tests' }
            r19c { 'controls x3, minimize, bar/pill screenshots at current scale, deferred editors' }
            'product-record' { if ($Interactive) { 'scripted picker selftest and operator-driven default tray/hotkey route' } else { 'scripted picker selftest, then the default tray/hotkey route driven by synthetic input' } }
        }
        $minutes = if ($name -eq 'gpu-held' -and !$DesignHardware) { 0 } else { $estimates[$name] }
        '{0,-14} ~{1,2} min  {2}' -f $name, $minutes, $note
        if ($name -eq 'product-record') {
            if ($ProductRecordProfile) {
                "  product-route cases ($(if ($Interactive) { 'operator' } else { 'unattended' })):"
                Get-ProductRecordPlan -Interactive:$Interactive
                '  Runs in this Windows profile and leaves it as found: it starts only without an mdcap library and without'
                '  Videos\Screen Recordings, journals what it creates before creating it, and removes exactly that. A killed'
                '  run is cleaned by -Restore <run>. No click or plain key is sent unless the expected window would receive it.'
            } else {
                '  product-route is skipped (REVIEW) without -ProductRecordProfile. Its unattended cases:'
                Get-ProductRecordPlan
            }
        }
        $total += $minutes
    }
    if ($Only) {
        'Selected stages (release build and required hardware gates still run):'
        foreach ($stage in $stagePlan) { "  $($stage.Phase)/$($stage.Item)" }
        if (@($stagePlan | Where-Object Item -eq 'long-take').Count) {
            'Optional long-take adds 30 minutes of recording, plus publishing and any selected full decode.'
        }
        "Full-phase estimate before filtering: ~$total min"
    } else {
        "Estimated total: ~$total min (plus human checks)"
    }
    'Keep-awake request lasts only for the batch process. Keep the lid open and the desktop unlocked.'
    if ($OnAcOnly) { 'AC power and 15 GiB free on C: are required.' }
    return
}

if ($env:OS -ne 'Windows_NT') { throw 'This batch requires Windows.' }
if (!$Restore -and !$Preflight -and !$selected.Count) { throw 'No phase selected.' }
if ($StorageOnly -and !$Restore) { throw '-StorageOnly requires -Restore.' }
if (!$Restore -and !$Preflight -and ($env:CARGO_TARGET_DIR -or $env:CARGO_BUILD_TARGET_DIR)) {
    throw 'Remove the Cargo target directory override before running this batch.'
}

. (Join-Path $PSScriptRoot 'live-batch-support.ps1')
. (Join-Path $PSScriptRoot 'live-batch-disk.ps1')
Add-Type -Path (Join-Path $PSScriptRoot 'live-batch-native.cs')
if ($Restore) {
    $restoreLock = Lock-BatchUserSession
    try { Restore-BatchRun $Restore -StorageOnly:$StorageOnly }
    finally {
        $restoreLock.ReleaseMutex()
        $restoreLock.Dispose()
    }
    exit 0
}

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

$SourceCommit = $null
if ($RequestControl) {
    if ($Out -or !$Offline -or !$OnAcOnly -or $DesignHardware) { throw 'Invalid options for a protected remote request.' }
    . (Join-Path $PSScriptRoot 'live-batch-remote-acl.ps1')
    $request = Get-RemoteBatchRequest $RequestControl
    if ($request.Source -ne $repo) { throw 'The request is executing outside its verified commit deployment.' }
    $Out = $request.State
    $SourceCommit = $request.Config.Commit
}
if (!$Out) { $Out = Join-Path $env:LOCALAPPDATA 'mdcap\live-batch' }
$outputRoot = [IO.Path]::GetFullPath($Out)
Assert-PlainBatchPath $outputRoot
$run = Join-Path $outputRoot ('{0:yyyyMMdd-HHmmss-fff}-{1}' -f [DateTime]::Now, $PID)
New-Item -ItemType Directory -Path $run | Out-Null
Assert-PlainBatchPath $run
$runTemp = if ($RequestControl) { $request.Temp } else {
    $path = Join-Path $run 'tmp'
    [IO.Directory]::CreateDirectory($path) | Out-Null
    $path
}
if (!$SourceCommit) {
    $git = Get-Command git.exe -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($git) {
        $SourceCommit = [string](& $git.Source -C $repo rev-parse HEAD 2>$null)
        if ($SourceCommit -and @(& $git.Source -C $repo status --porcelain 2>$null).Count) { $SourceCommit += '+dirty' }
    }
}
if (!$SourceCommit) { $SourceCommit = 'unknown' }

$rows = [System.Collections.Generic.List[object]]::new()
$journalState = $null
$awake = $false
$sessionLock = $null
$exitCode = 0
try {
    $sessionLock = Lock-BatchUserSession
    if ($RequestControl) { Publish-BatchRunPointer $outputRoot $run }
    $baseline = Get-LiveBatchPreflight
    $baseline | ConvertTo-Json -Depth 7 | Set-Content -LiteralPath (Join-Path $run 'preflight.json') -Encoding UTF8
    if (!$baseline.Interactive -or !$baseline.Unlocked) {
        throw 'Run in a signed-in, unlocked interactive Windows session. For SSH use the remote launcher.'
    }
    if ($OnAcOnly -and $baseline.ACLine -ne 'Online') {
        throw "Laptop requires AC power. Windows reports $($baseline.ACLine)."
    }
    if ($baseline.MdcapProcesses.Count) {
        throw ('Exit mdcap and its standby/recorder first. Found PID(s) ' + ($baseline.MdcapProcesses.Id -join ', '))
    }
    Clear-StaleBatchStorage $outputRoot
    $layout = $baseline.CargoLayout
    if ($layout -is [string]) { throw $layout }
    $targetDir = $layout.Target
    Write-Host "Cargo target directory: $targetDir"
    Write-Host "Cargo intermediate directory: $($layout.Intermediate)"
    Assert-BatchDisk 'C:\' 'The system drive'
    Assert-BatchDisk $outputRoot 'The output drive'
    Assert-BatchDisk $targetDir 'The Cargo target drive'
    Assert-BatchDisk $layout.Intermediate 'The Cargo intermediate drive'
    if ($OnAcOnly -and ($targetDir -ne (Join-Path $repo 'target') -or $layout.Intermediate -ne $targetDir)) {
        throw 'Laptop build and intermediate files must both use the default target directory for this commit.'
    }
    $journalState = New-BatchJournal $run
    Assert-BatchJournalRewrite $run $journalState
    [LiveBatchDesktop]::KeepAwake($true)
    $awake = $true
    $cargo = (Get-Command cargo.exe -ErrorAction Stop | Select-Object -First 1).Source
    $cargoFlags = @('--release', '--locked')
    if ($Offline) {
        $cargoFlags += '--offline'
        $oldOffline = $env:CARGO_NET_OFFLINE
        $env:CARGO_NET_OFFLINE = 'true'
    }
    $buildEstimate = if ($Offline) { 15 } else { 20 }
    $build = Invoke-BatchStage 'build' 'release' $buildEstimate {
        Invoke-BatchCommand $cargo (@('build', '--workspace') + $cargoFlags) -Cargo -TimeoutSeconds 5400
    } -Prerequisite
    if (!$build) { throw 'Release build failed. See build-release logs.' }
    if ('product-record' -in $selected) {
        # The picker self-test and the product route both need this account, inside the
        # batch's command job, to start a recorder. Asked now, it fails in a second instead
        # of after the stages that run before product-record.
        $launch = Invoke-BatchStage 'preflight' 'recorder-launch' 0.1 {
            Invoke-BatchCommand (Join-Path $targetDir 'release\mdcap-app.exe') @('--selftest', 'recorder_launch') -TimeoutSeconds 30
        } -Prerequisite
        if (!$launch) { throw 'This account cannot start a recorder from the batch. See preflight-recorder-launch logs. No stage was run.' }
    }

    foreach ($name in $selected) {
        try { switch ($name) {
            regression {
                [void](Invoke-BatchStage 'regression' 'ordinary-workspace' 4 {
                    Invoke-BatchCommand $cargo (@('test', '--workspace') + $cargoFlags) -Cargo -TimeoutSeconds 1200
                } -Timing)
                foreach ($entry in $regression) {
                    if ($entry.Scope -eq 'main-window-hand') { continue }
                    if ($entry.Scope -eq 'gpu-held') {
                        if (Test-BatchStageSelected 'regression' $entry.Test $Only) {
                            Add-BatchRow 'regression' $entry.Test SKIPPED 'Covered by the gpu-held phase, this PC only' 0
                        }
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
            'product-record' {
                foreach ($entry in $inventory | Where-Object Scope -eq 'product-record') {
                    [void](Invoke-BatchStage 'product-record' $entry.Test 1 {
                        Invoke-BatchCommand (Join-Path $targetDir 'release\mdcap-app.exe') @('--selftest', $entry.Test)
                    })
                }
                [void](Invoke-BatchStage 'product-record' 'product-route' 0 {
                    if ($ProductRecordProfile) {
                        Invoke-ProductRecordRoute -Interactive:$Interactive
                    } else {
                        Set-StageOutcome REVIEW 'product-route was not run: it needs -ProductRecordProfile, in a profile without an mdcap library. See docs/live-batch.md.'
                    }
                })
            }
        } } catch {
            Add-BatchRow $name 'phase-error' FAIL $_.Exception.Message 0
        }
    }
} catch {
    $exitCode = 1
    Add-BatchRow 'session' 'setup-or-interruption' 'FAIL' $_.Exception.Message 0
} finally {
    try {
        if ($journalState) { Restore-BatchRun $run -OwnRun }
    } catch {
        Add-BatchRow 'session' 'restore-state' 'FAIL' $_.Exception.Message 0
        $exitCode = 1
    } finally {
        try { if ($awake) { [LiveBatchDesktop]::KeepAwake($false) } } catch {
            Add-BatchRow 'session' 'release-keep-awake' 'FAIL' $_.Exception.Message 0
        }
        if ($sessionLock) {
            $sessionLock.ReleaseMutex()
            $sessionLock.Dispose()
        }
    }
    $env:PATH = $originalPath
    if (Test-Path variable:oldOffline) { $env:CARGO_NET_OFFLINE = $oldOffline }
    if (@($rows | Where-Object { $_.Status -in 'FAIL', 'ERROR' }).Count) { $exitCode = 1 }
    Write-BatchSummary
}
Write-Host "Batch results in $run"
exit $exitCode
