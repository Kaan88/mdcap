# Unit checks for the launcher parser and recovery decisions. No native desktop,
# disk-image, registry, task-scheduler, or network operations are invoked.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'live-batch-poll.ps1')
. (Join-Path $PSScriptRoot 'live-batch-stages.ps1')
. (Join-Path $PSScriptRoot 'live-batch-support.ps1')

function Assert-Equal($Actual, $Expected, [string]$Case) {
    if ($Actual -cne $Expected) { throw "Unit check failed for $Case. Expected '$Expected', got '$Actual'." }
}

$crlf = [string][char]13 + [char]10
$prefix = 'STARTED ' + $crlf + '2840 ' + $crlf
$running = $prefix + '"powershell.exe","2840","Console","1","7,088 K"' + $crlf
$otherProcess = $prefix + '"explorer.exe","2840","Console","1","7,088 K"' + $crlf
Assert-Equal (ConvertFrom-BatchPoll $running).State 'Running' 'STARTED with CMD trailing spaces and CRLF'
Assert-Equal (ConvertFrom-BatchPoll $otherProcess).State 'Exited' 'reviewer capture with a different executable'
Assert-Equal (ConvertFrom-BatchPoll ('STARTED' + $crlf + '2840' + $crlf + '"powershell.exe","2840","Console"')).State 'Running' 'STARTED without padding'
Assert-Equal (ConvertFrom-BatchPoll ($prefix + 'INFO: No tasks are running which match the specified criteria.')).State 'Exited' 'confirmed missing worker'
Assert-Equal (ConvertFrom-BatchPoll ($prefix + 'ERROR: Access is denied.')).State 'Unknown' 'failed process lookup is inconclusive'
Assert-Equal (ConvertFrom-BatchPoll 'STARTED').State 'Unknown' 'truncated reply is inconclusive'
Assert-Equal (ConvertFrom-BatchPoll ('STARTING ' + $crlf)).State 'Starting' 'missing start marker'
Assert-Equal (ConvertFrom-BatchPoll ('DONE ' + $crlf + '17 ' + $crlf)).ExitCode 17 'DONE exit code'

$zeroTests = "running 0 tests`r`ntest result: ok. 0 passed; 0 failed; 0 ignored; 59 filtered out`r`n"
$batchError = $null
try { Assert-BatchExactTest $zeroTests 'encoder::hardware_tests::example' }
catch { $batchError = $_.Exception.Data['BatchStatus'] }
Assert-Equal $batchError 'ERROR' 'zero selected tests are a batch error'
Assert-BatchExactTest "running 1 test`r`ntest result: FAILED. 0 passed; 1 failed" 'example'

$inventory = @(Import-Csv -LiteralPath (Join-Path $PSScriptRoot 'live-batch-tests.csv') | Where-Object { !$_.Exclude })
$picked = @(Get-BatchStagePlan @('regression', 'r26', 'r19c') $inventory @('r26/low-disk', 'regression/*live_r17*-2'))
Assert-Equal $picked.Count 2 'Only selects individual stage rows'
Assert-Equal $picked[0].Item 'mdcap-app-audio-live_r17_default_render_change_keeps_one_track-2' 'Only selects a specific repeat'
Assert-Equal $picked[1].Item 'low-disk' 'Only selects a specific disk stage'

& {
    function Get-ItemProperty {
        [CmdletBinding()] param([string]$LiteralPath)
        switch -Wildcard ($LiteralPath) {
            '*Policies*Desktop' { [pscustomobject]@{ ScreenSaveTimeOut = '120' }; break }
            '*Desktop' { [pscustomobject]@{ ScreenSaveActive = '1'; ScreenSaveTimeOut = '600' }; break }
            '*Policies\System' { [pscustomobject]@{ SomeOtherValue = 7 }; break }
            '*MMDevices*' { [pscustomobject]@{ SomeOtherValue = 7 }; break }
            default { throw "Unexpected registry fixture path: $LiteralPath" }
        }
    }
    $lock = Get-BatchLockSettings
    Assert-Equal $lock.ScreenSaveActive '1' 'missing policy value uses desktop setting'
    Assert-Equal $lock.ScreenSaveTimeOut '120' 'policy setting takes precedence'
    Assert-Equal $lock.ScreenSaverIsSecure $null 'missing desktop value'
    Assert-Equal $lock.InactivityTimeoutSecs $null 'missing machine policy value'
    Assert-Equal (Get-BatchEndpointName 'fixture-endpoint') 'fixture-endpoint' 'missing endpoint friendly name'
}

$scratch = Join-Path ([IO.Path]::GetTempPath()) ('mdcap-batch-unit-' + [guid]::NewGuid().ToString('N'))
$fakeRun = Join-Path $scratch '20261210-120000-000-123'
$imagePaths = Get-BatchVhdPaths $fakeRun 'low-disk'
$journal = Join-Path $fakeRun 'restore.json'
try {
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $imagePaths.Image))
    Write-BatchJournal $fakeRun @{ Vhds = @() }
    Write-BatchJournal $fakeRun @{ Vhds = @('fixture') }
    Assert-Equal ((Get-Content -LiteralPath $journal -Raw | ConvertFrom-Json).Vhds[0]) 'fixture' 'atomic journal replacement in Windows PowerShell'
    & {
        $swept = [System.Collections.Generic.List[string]]::new()
        function Restore-BatchRun([string]$RunDirectory, [switch]$StorageOnly) {
            if (!$StorageOnly) { throw 'Startup must never apply a stale desktop journal.' }
            $swept.Add($RunDirectory)
        }
        $failure = $null
        try { Clear-StaleBatchStorage $scratch } catch { $failure = $_.Exception.Message }
        Assert-Equal $swept.Count 1 'startup cleans stale storage'
        Assert-Equal $swept[0] $fakeRun 'startup scopes the stale cleanup'
        Assert-Equal ($failure -like "*-Restore*$(Split-Path -Leaf $fakeRun)*") $true 'pending journal blocks startup and prints a restore command'
        Assert-Equal ([IO.File]::Exists($journal)) $true 'pending desktop journal remains'
    }

    [IO.File]::WriteAllText($imagePaths.Image, 'not a virtual disk')
    & {
        function Invoke-BatchRetry([scriptblock]$Action) { & $Action }
        function Get-DiskImage {
            [CmdletBinding()] param([string]$ImagePath)
            throw "Corrupt dummy image: $ImagePath"
        }
        function Dismount-DiskImage { throw 'Unit check must never call Dismount-DiskImage.' }
        $fakeEntry = [pscustomobject]@{ Mode = 'low-disk'; Image = $imagePaths.Image; Mount = $imagePaths.Mount; Label = 'MD12345678' }
        Clear-BatchVhd $fakeRun $fakeEntry
        Assert-Equal ([IO.File]::Exists($imagePaths.Image)) $false 'partial image exclusively removed'
        $log = [IO.File]::ReadAllText((Join-Path $fakeRun 'vhd-cleanup.log')).Trim()
        Assert-Equal $log 'low-disk: clean' 'partial image is not a detach failure after removal'

        $held = [IO.File]::Open($imagePaths.Image, 'CreateNew', 'Write', 'None')
        try {
            $failure = $null
            try { Clear-BatchVhd $fakeRun $fakeEntry } catch { $failure = $_.Exception.Message }
            Assert-Equal ($failure -like '*detach: Corrupt dummy image:*') $true 'detach failure is kept while the image remains'
            Assert-Equal ([IO.File]::Exists($imagePaths.Image)) $true 'busy image remains for retry'
        } finally { $held.Dispose() }
    }
} finally {
    foreach ($file in @($imagePaths.Image, $journal, (Join-Path $fakeRun 'vhd-cleanup.log'))) {
        [IO.File]::Delete($file)
    }
    foreach ($directory in @((Split-Path -Parent $imagePaths.Image), (Join-Path $fakeRun 'r26'), $fakeRun, $scratch)) {
        if ([IO.Directory]::Exists($directory)) { [IO.Directory]::Delete($directory, $false) }
    }
}

"Live batch unit checks passed in PowerShell $($PSVersionTable.PSVersion)."
