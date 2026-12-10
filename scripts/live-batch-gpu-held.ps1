function Get-HeldCommand([hashtable]$Settings) {
    $windowsPowerShell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $data = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($Settings | ConvertTo-Json -Compress)))
    # Named parameters and the integer array survive the Windows PowerShell boundary.
    $code = @"
`$ErrorActionPreference = 'Stop'
try {
    `$settings = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('$data')) | ConvertFrom-Json
    `$inputs = @{}
    foreach (`$property in `$settings.PSObject.Properties) { `$inputs[`$property.Name] = `$property.Value }
    `$scriptPath = `$inputs.Script
    `$inputs.Remove('Script')
    if (`$inputs.ContainsKey('Gaps')) { `$inputs.Gaps = [int[]]`$inputs.Gaps }
    & `$scriptPath @inputs
} catch {
    [Console]::Error.WriteLine(`$_)
    exit 1
}
"@
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))
    [pscustomobject]@{ Exe = $windowsPowerShell; Arguments = @(
        '-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-EncodedCommand', $encoded
    ) }
}

function Invoke-HeldMeasurement([string]$Arm, [int]$Count, [int[]]$Gaps, [switch]$DisplayOff, [switch]$AcquireOnly) {
    $tag = Split-Path -Leaf $itemPath
    $label = "$env:COMPUTERNAME-$tag"
    $settings = @{
        Script = $measureScript; Exe = $mdcapApp; Desktop = $label; Build = $SourceCommit
        Screen = 'desktop'; Arm = $Arm; Count = $Count; Work = $itemPath; Csv = $heldCsv
        DisplayOff = [bool]$DisplayOff; AcquireOnly = [bool]$AcquireOnly
    }
    if ($Gaps.Count) { $settings.Gaps = $Gaps }
    $marker = $null
    try {
        if ($Arm -eq 'D') {
            $start = Get-HeldCommand @{
                Script = $measureScript; Exe = $mdcapApp; Arm = 'D'
                Work = $itemPath; Csv = $heldCsv; Marker = $true
            }
            $marker = Start-BatchCommand $start.Exe $start.Arguments
            $deadline = [DateTime]::UtcNow.AddSeconds(20)
            while (!(Test-Path -LiteralPath (Join-Path $itemPath 'marker.ready') -PathType Leaf)) {
                if ($marker.Process.HasExited -or [DateTime]::UtcNow -ge $deadline) {
                    throw 'The arm D marker did not establish its window.'
                }
                Start-Sleep -Milliseconds 100
            }
        }
        $invocation = Get-HeldCommand $settings
        $timeout = if ($Arm -eq 'D') { [int](($Gaps | Measure-Object -Sum).Sum + 80) } else { $Count * 7 + 45 }
        Invoke-BatchCommand $invocation.Exe $invocation.Arguments -TimeoutSeconds $timeout
        $shots = @(Import-Csv -LiteralPath $heldCsv | Where-Object desktop -eq $label)
        if ($shots.Count -ne $Count -or @($shots | Where-Object { !$_.held -or !$_.visible_ms }).Count) {
            throw "Incomplete held evidence. Expected $Count rows with held result and visible time, found $($shots.Count)."
        }
        if ($Arm -eq 'D') {
            if (@($shots | Where-Object changed -ne '1').Count) { throw 'A D shot lacks marker change acknowledgement.' }
            $stale = @($shots | Where-Object { $_.held -eq 'used' -and $_.held_source -match ':copy(;|$)' })
            if ($stale.Count) { throw "Arm D selected a standby startup copy after the change ($($stale.Count) shot(s))." }
        }
        if ($AcquireOnly -and @($shots | Where-Object prime_mode -ne 'acquire-only').Count) {
            throw 'One or more shots did not report acquire-only priming.'
        }
        $held = @($shots | Where-Object held -eq 'used')
        $copy = @($held | Where-Object held_source -match ':copy(;|$)')
        $mismatch = @($shots | Where-Object held_reason -match 'copy-mismatch')
        $line = "used $($held.Count)/$Count, with $($copy.Count) startup copies, $($held.Count - $copy.Count) fresh, and $($mismatch.Count) copy mismatches"
        [IO.File]::WriteAllText((Join-Path $itemPath 'result.txt'), $line)
        if ($DisplayOff) {
            Set-StageOutcome REVIEW "Arm D copy assertion passed; confirm the HDR display physically went dark and woke. $line"
        } else {
            Set-StageOutcome PASS $line
        }
    } finally {
        if ($DisplayOff) { [LiveBatchDesktop]::WakeDisplay() }
        if ($marker) {
            try {
                [IO.File]::WriteAllText((Join-Path $itemPath 'marker.stop'), '')
            } finally { Stop-BatchCommand $marker }
        }
    }
}

function Invoke-GpuHeld {
    if (!$DesignHardware) {
        Add-BatchRow 'gpu-held' 'hardware-gate' SKIPPED 'THIS PC ONLY: the reference HDR output is required' 0
        return
    }
    $enabled = Invoke-BatchStage 'gpu-held' 'hardware-gate' 0.5 {
        Invoke-Evidence 'gpu-held-precheck' 120
    }
    if (!$enabled) { return }
    $measureScript = Join-Path $repo 'docs\gpu-standby-held-measure.ps1'
    $mdcapApp = Join-Path $repo 'target\release\mdcap-app.exe'
    $heldCsv = Join-Path $run 'gpu-held\held-frame-shots.csv'
    foreach ($arm in 'A', 'B') {
        [void](Invoke-BatchStage 'gpu-held' "desktop-$arm" 2.5 {
            Invoke-HeldMeasurement $arm 30 @()
        } -Timing)
    }
    [void](Invoke-BatchStage 'gpu-held' 'bitblt-determinism' 1 {
        Invoke-BatchCommand $cargo (@('test') + $cargoFlags + @('-p', 'mdcap-capture', '--lib', '--',
            '--ignored', '--exact', 'warm::tests::per_output_bitblt_matches_the_virtual_desktop_crop', '--nocapture')) -Cargo
        $log = Get-Content -LiteralPath $script:lastCommandStdout -Raw
        if ($log -notmatch 'test result: ok\. 1 passed; 0 failed; 0 ignored') { throw 'The exact BitBlt check did not pass.' }
        $review = [regex]::Match($log, '(?m)^R26_RESULT=REVIEW ([^\r\n]+)')
        if ($review.Success) { Set-StageOutcome REVIEW $review.Groups[1].Value }
    } -Timing)
    [void](Invoke-BatchStage 'gpu-held' 'desktop-D' 11.5 {
        Invoke-HeldMeasurement 'D' 3 @(2, 60, 600)
    } -Timing)
    [void](Invoke-BatchStage 'gpu-held' 'display-off-D' 11.5 {
        Invoke-HeldMeasurement 'D' 3 @(2, 60, 600) -DisplayOff
    } -Timing)
    foreach ($arm in 'A', 'B') {
        [void](Invoke-BatchStage 'gpu-held' "acquire-only-$arm" 2.5 {
            Invoke-HeldMeasurement $arm 30 @() -AcquireOnly
        } -Timing)
    }
    foreach ($entry in $regression | Where-Object Scope -eq 'gpu-held') {
        Invoke-BatchTest $entry 'gpu-held'
    }
}
