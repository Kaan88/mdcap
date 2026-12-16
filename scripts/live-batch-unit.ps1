# Batch logic and filesystem fixtures. No input is sent and no desktop, disk-image, registry,
# task-scheduler, or network operations are invoked.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'live-batch-poll.ps1')
. (Join-Path $PSScriptRoot 'live-batch-stages.ps1')
. (Join-Path $PSScriptRoot 'live-batch-support.ps1')
. (Join-Path $PSScriptRoot 'live-batch-remote-acl.ps1')
. (Join-Path $PSScriptRoot 'live-batch-retire.ps1')
. (Join-Path $PSScriptRoot 'live-batch-r26.ps1')
. (Join-Path $PSScriptRoot 'live-batch-product-record.ps1')
Add-Type -Path (Join-Path $PSScriptRoot 'live-batch-native.cs')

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

function New-IdleFixture($Tid, $Born, $Sample, $Cpu, $Kind) {
    $module = if ($Kind -eq 'ntdll') { 'C:\Windows\System32\ntdll.dll' }
        elseif ($Kind -eq 'mdcap') { 'C:\fixture\mdcap-app.exe' }
    [pscustomobject]@{
        PID = 101; TID = $Tid; CreatedFileTime = $Born; Sample = $Sample
        Kernel100ns = $Cpu; User100ns = 0; StartKind = $Kind
        StartModule = $module; ModuleOffset = '+0x10'; ContextSwitches = $null
    }
}
$idle = @(
    New-IdleFixture 1 90 0 500 ntdll
    New-IdleFixture 2 90 0 200 mdcap
    New-IdleFixture 3 90 0 350 ntdll
    New-IdleFixture 2 90 1 1200 mdcap
    New-IdleFixture 3 102 2 156250 ntdll
    New-IdleFixture 4 102 2 1500 unknown
    New-IdleFixture 1 90 60 1000 ntdll
)
$idleCpu = @(Measure-IdleThreadCpu $idle 100 60)
$strict = @($idleCpu | Where-Object { $_.Category -eq 'strict' -and $_.Cpu100ns -gt 0 })
Assert-Equal $strict.Count 2 'retired mdcap and long-lived ntdll both remain strict'
Assert-Equal (($strict | Where-Object TID -eq 2).Cpu100ns) 1000 'subtract the initial CPU on a retired mdcap thread'
Assert-Equal (($idleCpu | Where-Object Category -eq 'ntdll-worker-candidate').Cpu100ns) 156250 'count a new Windows worker candidate from creation'
Assert-Equal (@($idleCpu | Where-Object TID -eq 3).Count) 2 'reused TID has two thread lifetimes'
Assert-Equal (($idleCpu | Where-Object TID -eq 4).Category) 'unattributed' 'unresolved transient CPU has no worker attribution'
$self = Get-Process -Id $PID
try {
    # Sample only this test process. Sample 1 bypasses the boundary WMI query.
    $localThreads = @(Get-IdleThreadSample @($self) 1 10)
    Assert-Equal (@($localThreads | Where-Object { $_.CreatedFileTime -and $_.StartModule -and $_.ModuleOffset }).Count -gt 0) $true 'read local thread times and resolve a native start address'
} finally { $self.Dispose() }

$zeroTests = "running 0 tests`r`ntest result: ok. 0 passed; 0 failed; 0 ignored; 59 filtered out`r`n"
$batchError = $null
try { Assert-BatchExactTest $zeroTests 'encoder::hardware_tests::example' }
catch { $batchError = $_.Exception.Data['BatchStatus'] }
Assert-Equal $batchError 'ERROR' 'zero selected tests are a batch error'
Assert-BatchExactTest "running 1 test`r`ntest result: FAILED. 0 passed; 1 failed" 'example'

$detail = 'virtual endpoint, render timing unverifiable (CABLE Input, +90.000 ms)'
Assert-Equal (Get-BatchReviewReason @('prefix REVIEW: fake', "REVIEW: $detail")) $detail 'stable review marker'
Assert-Equal (Get-BatchReviewReason @('warning: REVIEW: fake', 'REVIEW without separator')) $null 'ignores embedded markers'
# A regression row that passes with a REVIEW line is a REVIEW row with that line.
$fallback = 'HEVC did not start here: HEVC wrong transfer (1) ' + [char]0xb7 + ' H.264'
$codecRow = @('', 'running 1 test', "REVIEW: $fallback", 'test audio::live_codec_hevc ... ok', '',
    'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 97 filtered out; finished in 141.02s')
$outcome = Get-BatchStageOutcome 'PASS' '' $codecRow
Assert-Equal $outcome.Status 'REVIEW' 'a passing regression row with a REVIEW line is REVIEW'
Assert-Equal $outcome.Reason $fallback 'the REVIEW line is the row reason'
$serial = Get-BatchStageOutcome 'PASS' '' @('running 1 test', "test audio::live_codec_hevc ... REVIEW: $fallback", 'ok')
Assert-Equal "$($serial.Status) $($serial.Reason)" "REVIEW $fallback" 'a REVIEW line after the harness prints the test name'
$twice = Get-BatchStageOutcome 'REVIEW' 'measured mode' @('REVIEW: first', 'noise', 'REVIEW: second')
Assert-Equal $twice.Reason 'measured mode; first; second' 'every REVIEW line joins the earlier reason'
$plain = Get-BatchStageOutcome 'PASS' '' @('running 1 test', 'test audio::live_codec_h264 ... ok')
Assert-Equal "$($plain.Status)|$($plain.Reason)" 'PASS|' 'a row without a REVIEW line stays PASS'
foreach ($settled in 'SKIPPED', 'FAIL', 'ERROR') {
    $kept = Get-BatchStageOutcome $settled 'why' @("REVIEW: $fallback")
    Assert-Equal "$($kept.Status)|$($kept.Reason)" "$settled|why" "$settled is not turned into REVIEW"
}
$support = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'live-batch-support.ps1')
Assert-Equal ([regex]::Matches($support, 'Get-BatchStageOutcome \$script:stageStatus').Count) 1 'every stage reports through the review check'
Assert-Equal ($support -match '(?s)function Invoke-BatchTest.*?Invoke-BatchStage \$Stage \$item') $true 'regression rows run as stages'
$muxNoise = '[null @ 000001c3bda29980] Application provided invalid, non monotonically increasing dts to muxer in stream 0: 73838 >= 73838'
$decoderError = '[h264 @ 000001c3bda29980] Invalid NAL unit size'
Assert-Equal (Get-FullDecodeErrors @($muxNoise, $decoderError)) $decoderError 'only the exact null-output DTS diagnostic is filtered'
$backward = $muxNoise.Replace('73838 >= 73838','73838 >= 73837')
Assert-Equal (Get-FullDecodeErrors @($muxNoise, $backward)) $backward 'backward DTS fails even if the process exited zero'
Assert-Equal (Get-RemoteDiskFixture '[{"Mode":"enospc","VolumeGuid":"guid"}]' 'enospc').VolumeGuid 'guid' 'literal one-row fixture JSON'
Assert-Equal (Get-RemoteDiskFixture '[{"Mode":"low-disk","VolumeGuid":"guid"},{"Mode":"enospc","VolumeGuid":"","Status":"ERROR","Reason":"VHD failed"}]' 'enospc').Status 'ERROR' 'literal multi-row fixture JSON preserves setup error'
foreach ($json in '[]','[{"Mode":"low-disk"}]','[{"Mode":"enospc"},{"Mode":"enospc"}]') {
    $rejected = $false
    try { Get-RemoteDiskFixture $json 'enospc' | Out-Null } catch { $rejected = $_.Exception.Message -like '*Expected one*' }
    Assert-Equal $rejected $true "no silent VHD skip for $json"
}
$mediaRows = @(ConvertFrom-Csv @'
Phase,Item,Status
r26,native-10min,PASS
r26,paused,SKIPPED
r26,long-take,REVIEW
r26,first-flush,FAIL
'@)
Assert-Equal ((Get-PublishedMediaProducers $mediaRows) -join ',') 'native-10min,long-take' 'all successful producers expected independently of manifests'
& {
    $rows = $mediaRows
    function Get-PublishedTake([string]$Stage) {
        if ($Stage -eq 'native-10min') { [pscustomobject]@{ Stage = $Stage } }
    }
    function Get-BatchTool([string]$Tool) {}
    $rejected = $false
    try { Test-PublishedMedia } catch { $rejected = $_.Exception.Message -like '*long-take completed*missing*' }
    Assert-Equal $rejected $true 'media coverage flags a missing clip even when another survives'
}
& {
    $guid = '\\?\Volume{12345678-1234-1234-1234-1234567890ab}\'
    function Get-DiskImage { [CmdletBinding()] param([string]$ImagePath) [pscustomobject]@{ Attached = $true } }
    function Get-Disk { [CmdletBinding()] param([Parameter(ValueFromPipeline)]$InputObject) process { $InputObject } }
    function Get-Partition {
        [CmdletBinding()] param([Parameter(ValueFromPipeline)]$InputObject)
        process { [pscustomobject]@{ GptType = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}' } }
    }
    function Get-Volume {
        [CmdletBinding()] param([Parameter(ValueFromPipeline)]$InputObject)
        process { [pscustomobject]@{ FileSystemLabel = 'MD12345678'; Path = $guid } }
    }
    Assert-Equal (Get-BatchVhdVolumeGuid @{ Image = 'fixture'; Label = 'MD12345678' }) $guid 'VHD identity can be derived without a mount'
}

$firstCommit = '1' * 40
$secondCommit = '2' * 40
$testRoot = 'C:\ProgramData\mdcap-live-batch\test'
Assert-RemoteSeedPath $testRoot
$tempRoot = 'C:\ProgramData\mdcap-live-batch\laptop'
$shortTemp = Get-RemoteBatchTempPath $tempRoot '20261210-170439-0b23c528'
Assert-Equal $shortTemp "$tempRoot\t\0b23c528" 'short TEMP derives from the request ID'
Assert-Equal $shortTemp.Length 49 'default TEMP path length'
foreach ($candidate in @(
    @{ Root = $tempRoot; Request = '..\0b23c528' },
    @{ Root = "$tempRoot-with-too-many-characters"; Request = '20261210-170439-0b23c528' }
)) {
    $rejected = $false
    try { Get-RemoteBatchTempPath $candidate.Root $candidate.Request | Out-Null }
    catch { $rejected = $true }
    Assert-Equal $rejected $true 'invalid or overlong TEMP path rejected'
}

& {
    $path = Join-Path $PSScriptRoot 'live-batch-remote-host.ps1'
    $tokens = $null
    $errors = $null
    $hostAst = [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$tokens, [ref]$errors)
    $actions = $hostAst.Find({
        param($node)
        $node -is [System.Management.Automation.Language.SwitchStatementAst] -and $node.Condition.Extent.Text -eq '$Action'
    }, $true)
    $preflight = @($actions.Clauses | Where-Object { $_.Item1.Extent.Text -eq 'Preflight' })[0].Item2.Extent.Text
    $runPreflight = [scriptblock]::Create($preflight.Substring(1, $preflight.Length - 2))
    $preflightRequest = $true
    $mainTask = 'fixture'
    $trace = [Collections.Generic.List[string]]::new()
    function Initialize-RequestWorker { $trace.Add('prepare') }
    function Register-RequestTask([string]$Name) { $trace.Add("register $Name") }
    function Get-RequestTask([string]$Name) { [pscustomobject]@{ State = 'Ready' } }
    function Start-RequestTask { throw 'Preflight must not start the scheduled task.' }
    function New-RequestStorage { throw 'Preflight must not provision VHDs.' }
    & $runPreflight | Out-Null
    Assert-Equal ($trace -join ',') 'prepare,register fixture' 'preflight verifies task registration without starting it'
}

$testSid = 'S-1-5-21-1-2-3-1001'
foreach ($output in $false, $true) {
    $acl = New-RemoteDirectoryAcl $testSid -Output:$output
    Assert-Equal $acl.AreAccessRulesProtected $true 'directory ACL disables inheritance'
    $rules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
    Assert-Equal $rules.Count 4 'explicit system, admins, owner rights and tester entries'
    foreach ($sid in 'S-1-5-18','S-1-5-32-544') {
        Assert-Equal ($rules | Where-Object { $_.IdentityReference.Value -eq $sid }).FileSystemRights FullControl 'system and admins full control'
    }
    $testRights = ($rules | Where-Object { $_.IdentityReference.Value -eq $testSid }).FileSystemRights
    Assert-Equal ([bool]($testRights -band [Security.AccessControl.FileSystemRights]::WriteData)) $output 'tester writes only to outputs'
}
$firstDeployment = Get-RemoteDeploymentPath $testRoot $firstCommit
Assert-Equal ($firstDeployment -ne (Get-RemoteDeploymentPath $testRoot $secondCommit)) $true 'distinct target per revision'
Assert-Equal (Get-RemoteDeploymentPath $testRoot $firstCommit) $firstDeployment 'switch back uses only the original target'
$rejected = $false
try { Assert-RemoteSeedPath (Join-Path $env:USERPROFILE 'mdcap-batch') } catch { $rejected = $true }
Assert-Equal $rejected $true 'a populated user-profile root cannot be adopted'

& {
    $endpoint = '{0.0.0.00000000}.{00000000-0000-0000-0000-000000000001}'
    $device = 'ROOT\MEDIA\0001'
    function Get-PnpDeviceProperty {
        [CmdletBinding()] param([string]$InstanceId, [string]$KeyName)
        if ($InstanceId -eq "SWD\MMDEVAPI\$endpoint" -and $KeyName -eq 'DEVPKEY_Device_Parent') {
            [pscustomobject]@{ Data = $device }
        }
        if ($InstanceId -eq $device -and $KeyName -eq 'DEVPKEY_Device_HardwareIds') {
            [pscustomobject]@{ Data = @($fixtureHardware) }
        }
    }
    $fixtureHardware = 'VBAudioVACWDM'
    Assert-Equal (Get-VerifiedVirtualRenderEndpoint $endpoint).Endpoint $endpoint 'verified VB-CABLE PnP parent'
    $fixtureHardware = 'HDAUDIO\PHYSICAL'
    Assert-Equal (Get-VerifiedVirtualRenderEndpoint $endpoint) $null 'friendly name cannot grant the virtual exemption'
}

$inventory = @(Import-Csv -LiteralPath (Join-Path $PSScriptRoot 'live-batch-tests.csv') | Where-Object { !$_.Exclude })
$picked = @(Get-BatchStagePlan @('regression', 'r26', 'r19c') $inventory @('r26/low-disk', 'regression/*live_r17*-2'))
Assert-Equal $picked.Count 2 'Only selects individual stage rows'
Assert-Equal $picked[0].Item 'mdcap-app-audio-live_r17_default_render_change_keeps_one_track-2' 'Only selects a specific repeat'
Assert-Equal $picked[1].Item 'low-disk' 'Only selects a specific disk stage'
$product = @(Get-BatchStagePlan @('regression', 'product-record') $inventory @('record_picker', 'product-route'))
Assert-Equal ($product.Phase -join ',') 'product-record,product-record' 'product stages stay out of ignored regression'
Assert-Equal (($product | ForEach-Object Item) -join ',') 'record_picker,product-route' 'scripted picker precedes the product route'

& {
    $WarningPreference = 'SilentlyContinue'
    $steps = [Collections.Generic.List[string]]::new()
    $library = $PSScriptRoot
    $canonical = [LiveBatchTree]::CanonicalDirectory($library)
    $commandLine = '"fixture\mdcap-app.exe" "record" "--library" "' + $canonical + '"'
    $app = 'fixture\mdcap-app.exe'
    function Invoke-BatchCommand($Exe, $Arguments) {
        $steps.Add(($Arguments -join ' '))
        if ($steps.Count -eq 1) { throw 'Quit refused during recording' }
    }
    function Get-CimInstance {
        [CmdletBinding()] param($ClassName, $Filter)
        if ('operator stopped identified take' -notin $steps) {
            [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = $commandLine; ProcessId = 24 }
        }
        [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = "$commandLine --instance test"; ProcessId = 25 }
        [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = '"mdcap-app.exe" "record" "--library" "' + (Split-Path -Parent $library) + '"'; ProcessId = 26 }
        [pscustomobject]@{ SessionId = 4; ExecutablePath = $app; CommandLine = $commandLine; ProcessId = 27 }
        [pscustomobject]@{ SessionId = 3; ExecutablePath = 'other\mdcap-app.exe'; CommandLine = $commandLine; ProcessId = 28 }
    }
    function Read-Host($Prompt) { $steps.Add('operator stopped identified take') }
    Assert-Equal (@(Get-ProductRecorders 3 $app $library).ProcessId -join ',') 24 'quoted default recorder identity'
    $resident = [pscustomobject]@{ HasExited = $false; SessionId = 3; Id = 22 }
    $resident | Add-Member ScriptMethod WaitForExit { param($Timeout) $this.HasExited = $true; $true }
    Stop-ProductRecordResident $resident 3 'fixture\mdcap.exe' $app $library 'missing-fixture.log' -Interactive
    Assert-Equal ($steps -join ',') '--quit,operator stopped identified take,--quit' 'busy resident retries quit after operator Stop'
    Assert-Equal $resident.HasExited $true 'cleanup waits for the launched resident to exit'
    $steps.Clear()
    Stop-ProductRecordResident $resident 3 'fixture\mdcap.exe' $app $library 'missing-fixture.log' -Interactive
    Assert-Equal ($steps -join ',') 'operator stopped identified take' 'cleanup checks the recorder after the resident has already exited'

    function Read-Host($Prompt) { 'failed' }
    $first = $null
    try {
        Invoke-ProductRecordWithCleanup { Confirm-ProductRecordCase 'key-window-key' } { throw 'cleanup failure' }
    } catch { $first = $_.Exception.Message }
    Assert-Equal $first 'key-window-key did not stop by the requested control.' 'failed Stop remains the first error when cleanup fails'
}

& {
    # Unattended cleanup: nobody is asked. An idle recorder is waited out; one that stays is
    # ended by the identity it was found with; a resident that will not quit is ended last.
    $WarningPreference = 'SilentlyContinue'
    $steps = [Collections.Generic.List[string]]::new()
    $library = $PSScriptRoot
    $canonical = [LiveBatchTree]::CanonicalDirectory($library)
    $app = 'fixture\mdcap-app.exe'
    $commandLine = '"' + $app + '" "record" "--library" "' + $canonical + '"'
    $script:recorderAlive = $true
    function Read-Host($Prompt) { throw 'the unattended path asked an operator' }
    function Start-Sleep { }
    function Get-CimInstance {
        [CmdletBinding()] param($ClassName, $Filter)
        if ($script:recorderAlive) {
            [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = $commandLine; ProcessId = 24 }
        }
        [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = "$commandLine --instance test"; ProcessId = 25 }
    }
    function Get-ProductProcessCreated($ProcessId) { 1000 + $ProcessId }
    function Stop-ProductProcess($ProcessId, $Created) { $steps.Add("end $ProcessId@$Created"); $script:recorderAlive = $false }
    function Resume-ProductProcess($ProcessId, $Created) { $steps.Add("resume $ProcessId@$Created") }
    function New-FixtureResident {
        $resident = [pscustomobject]@{ HasExited = $false; Id = 22; Killed = $false }
        $resident | Add-Member ScriptMethod WaitForExit { param($Timeout) $this.HasExited }
        $resident | Add-Member ScriptMethod Kill { $this.Killed = $true; $this.HasExited = $true }
        $resident
    }

    # The recorder stays (a take is running): quit is refused until it is ended by identity.
    function Invoke-BatchCommand($Exe, $Arguments) {
        $steps.Add(($Arguments -join ' '))
        if ($script:recorderAlive) { throw 'Quit refused during recording' }
        $script:fixtureResident.HasExited = $true
    }
    $script:fixtureResident = New-FixtureResident
    $suspended = [pscustomobject]@{ ProcessId = 24; Created = 1024 }
    Stop-ProductRecordResident $script:fixtureResident 3 'fixture\mdcap.exe' $app $library 'missing-fixture.log' -Suspended $suspended
    Assert-Equal $steps[0] 'resume 24@1024' 'a recorder the run suspended is resumed first'
    Assert-Equal ($steps -contains 'end 24@1024') $true 'the surviving recorder is ended by pid and creation time'
    Assert-Equal ($steps -contains 'end 25@1025') $false 'a recorder of another instance is never touched'
    Assert-Equal $steps[-1] '--quit' 'quit is retried after the recorder is gone'
    Assert-Equal $script:fixtureResident.Killed $false 'a resident that quits is not ended'

    # An idle recorder leaves by itself during the wait: nothing is ended.
    $steps.Clear()
    $script:recorderAlive = $true
    $script:quits = 0
    function Invoke-BatchCommand($Exe, $Arguments) {
        $script:quits++
        if ($script:quits -ge 3) { $script:recorderAlive = $false; $script:fixtureResident.HasExited = $true }
        else { throw 'Quit refused: recorder not stopped' }
    }
    $script:fixtureResident = New-FixtureResident
    Stop-ProductRecordUnattended $script:fixtureResident 3 'fixture\mdcap.exe' $app $library $null 60000 0
    Assert-Equal $steps.Count 0 'an idle recorder that leaves by itself is not ended'

    # A resident that never quits is ended through its own handle, and the result is checked.
    $script:recorderAlive = $false
    function Invoke-BatchCommand($Exe, $Arguments) { throw 'no answer' }
    $script:fixtureResident = New-FixtureResident
    Stop-ProductRecordUnattended $script:fixtureResident 3 'fixture\mdcap.exe' $app $library $null 0 0
    Assert-Equal $script:fixtureResident.Killed $true 'a resident that will not quit is ended'
}

& {
    # Keys: the key table's text to virtual keys, and the chord's input sequence.
    $key = ConvertFrom-ProductKeyText 'Win+Shift+R'
    Assert-Equal ($key.Modifiers -join ',') '91,16' 'modifiers in the order written'
    Assert-Equal $key.Key 82 'letter key'
    Assert-Equal (ConvertFrom-ProductKeyText 'Ctrl+Alt+Shift+F10').Key 0x79 'function key'
    Assert-Equal (ConvertFrom-ProductKeyText 'F24').Key 0x87 'last function key'
    Assert-Equal (ConvertFrom-ProductKeyText 'PrintScreen').Key 0x2C 'named key'
    Assert-Equal (ConvertFrom-ProductKeyText 'Ctrl+0').Key 0x30 'digit key'
    foreach ($bad in 'Hyper+R', 'Ctrl+', 'Ctrl+F25', 'Ctrl+Nope', '') {
        $failed = $false
        try { [void](ConvertFrom-ProductKeyText $bad) } catch { $failed = $true }
        Assert-Equal $failed $true "key '$bad' is refused"
    }
    $inputs = @(Get-ProductKeyInputs $key)
    Assert-Equal (($inputs | ForEach-Object { if ($_.Kind -eq 'key') { "$($_.Vk)$(if ($_.Up) { 'u' } else { 'd' })" } else { 'w' } }) -join ' ') '91d 16d 82d w 82u 16u 91u' 'chord presses in order and releases in reverse'
    $plain = @(Get-ProductKeyInputs (ConvertFrom-ProductKeyText 'Escape'))
    Assert-Equal $plain.Count 3 'a plain key is down, hold, up'

    # The resident's status rows pick the hotkey: only a registered row can be driven.
    $status = @(
        'pid=1', 'paused=no'
        "row=PrintScreen = select`tregistered"
        "row=Win+Shift+R = record`trefused: 0x80070581 Hot key is already registered"
        "row=Ctrl+Alt+Shift+F10 = record`tregistered"
        "row=Ctrl+Shift+PrintScreen = last-region, quiet`tregistered"
        "row=Ctrl+Alt+Shift+F11 = record-last-region`tpaused"
        'standby=ready', 'standby_pid=7'
    ) -join "`n"
    $rows = @(Get-ProductStatusRows $status)
    Assert-Equal $rows.Count 5 'status rows'
    Assert-Equal $rows[3].Mode 'last-region' 'the after-capture choice is not part of the mode'
    Assert-Equal (Select-ProductHotkey $rows 'record').Text 'Ctrl+Alt+Shift+F10' 'a refused row is skipped for the next registered one'
    Assert-Equal (Select-ProductHotkey $rows 'select').Text 'PrintScreen' 'select key'
    $message = ''
    try { [void](Select-ProductHotkey $rows 'record-last-region') } catch { $message = $_.Exception.Message }
    Assert-Equal ($message -match "No registered hotkey for 'record-last-region'.*paused") $true 'a paused row is named, not driven'
    $defaults = @(Get-ProductStatusRows (((Get-ProductDefaultKeys) -split "`r`n" | ForEach-Object { "row=$_`tregistered" }) -join "`n"))
    foreach ($mode in 'select', 'record', 'record-last-region') {
        [void](ConvertFrom-ProductKeyText (Select-ProductHotkey $defaults $mode).Text)
    }
    Assert-Equal (Select-ProductHotkey $defaults 'record').Text 'Ctrl+Alt+Shift+F10' 'the written table drives Record with a key Windows does not own'
    # The settings file the route writes: the three records mdcap acts on only when stated,
    # and the key table carried in it, escaped as the settings store reads it.
    $table = [Text.Encoding]::UTF8.GetBytes("Ctrl+Alt+Shift+F9 = select`r`n50% = x`r`n")
    $seed = [Text.Encoding]::UTF8.GetString((Get-ProductSettingsSeed $table))
    Assert-Equal $seed "version=1`nfolder_copy=all`nwindows_key_takeover=false`nstart_with_windows=false`nkeys=Ctrl+Alt+Shift+F9 = select%0D%0A50%25 = x%0D%0A`n" 'the seeded settings state the copy, keep Windows out and carry the keys'
    Assert-Equal ([Text.Encoding]::UTF8.GetString((Get-ProductSettingsSeed $null))) "version=1`nfolder_copy=all`nwindows_key_takeover=false`nstart_with_windows=false`n" 'without a key table no keys record is written'
    Assert-Equal @(Get-ProductSettingsGaps $seed).Count 0 'the seed is fit for the route'
    Assert-Equal (@(Get-ProductSettingsGaps "version=1`r`nfolder_copy=off`r`nwindows_key_takeover=false`r`n") -join ',') 'folder_copy=all,start_with_windows=false' 'an existing file is checked, not edited'
}

& {
    # Pointer: absolute coordinates over a virtual desktop with a display to the left.
    $virtual = @(-1920, 0, 5360, 1440)
    $origin = ConvertTo-ProductAbsolute -1920 0 $virtual
    Assert-Equal "$($origin.X),$($origin.Y)" '0,0' 'the desktop corner'
    $far = ConvertTo-ProductAbsolute 3439 1439 $virtual
    Assert-Equal "$($far.X),$($far.Y)" '65535,65535' 'the opposite corner'
    $zero = ConvertTo-ProductAbsolute 0 720 $virtual
    Assert-Equal $zero.X ([int][Math]::Round(1920 * 65535.0 / 5359)) 'the primary origin on a desktop that starts left of it'
    $outside = $false
    try { [void](ConvertTo-ProductAbsolute 3440 0 $virtual) } catch { $outside = $true }
    Assert-Equal $outside $true 'a point off the desktop is refused'

    $target = New-ProductExpect 'a fixture window' 4242 ([IntPtr]77) '#32768'
    $click = @(Get-ProductClickInputs 100 200 @(0, 0, 1920, 1080) 1 $target)
    Assert-Equal (($click | ForEach-Object Kind) -join ',') 'check,move,wait,press,wait,button' 'a click checks, moves, checks again as it presses, releases'
    Assert-Equal "$($click[3].Button) $($click[3].SX),$($click[3].SY) $($click[5].Button)$($click[5].Up)" '1 100,200 1True' 'right button down at the checked point, then up'
    Assert-Equal ([object]::ReferenceEquals($click[0].Expect, $target) -and [object]::ReferenceEquals($click[3].Expect, $target)) $true 'the check and the press carry the same expectation'
    Assert-Equal (@($click | Where-Object { $_.Kind -eq 'button' -and !$_.Up }).Count) 0 'no button goes down unguarded'
    $blind = $false
    try { [void](Get-ProductClickInputs 100 200 @(0, 0, 1920, 1080) 0 $null) } catch { $blind = $true }
    Assert-Equal $blind $true 'a click without an expected window cannot be built'

    $region = Get-ProductRegion @(1920, 1080)
    Assert-Equal "$($region.From -join ',') $($region.To -join ',')" '480,270 1440,810' 'the middle half of the primary display'
    $small = $false
    try { [void](Get-ProductRegion @(600, 400)) } catch { $small = $true }
    Assert-Equal $small $true 'a display too small for a take is refused'
    $drag = @(Get-ProductDragInputs $region.From $region.To @(0, 0, 1920, 1080) 4 $target)
    $buttons = @($drag | Where-Object { $_.Kind -in 'press', 'button' })
    Assert-Equal "$($buttons.Count) $($buttons[0].Kind) $($buttons[1].Kind)$($buttons[1].Up)" '2 press buttonTrue' 'one guarded press and one release'
    Assert-Equal "$($drag[0].Kind) $($buttons[0].SX),$($buttons[0].SY)" 'check 480,270' 'the drag is checked before the pointer moves and pressed at its start'
    $moves = @($drag | Where-Object Kind -eq 'move')
    Assert-Equal $moves.Count 5 'the start and four moves'
    $end = ConvertTo-ProductAbsolute 1440 810 @(0, 0, 1920, 1080)
    Assert-Equal "$($moves[-1].X),$($moves[-1].Y)" "$($end.X),$($end.Y)" 'the drag ends on the far corner'
    $pressAt = [Array]::IndexOf($drag, $buttons[0]); $releaseAt = [Array]::IndexOf($drag, $buttons[1])
    Assert-Equal (@($drag[($pressAt + 1)..($releaseAt - 1)] | Where-Object Kind -eq 'move').Count) 4 'every move after the first is between press and release'

    # The recording controls publish their button centres as window properties.
    $point = ConvertFrom-ProductControlPoint (1 + 460 + (20 -shl 16))
    Assert-Equal "$($point.X),$($point.Y)" '460,20' 'a published control point'
    Assert-Equal (ConvertFrom-ProductControlPoint 0) $null 'a control that is not offered'
    Assert-Equal (ConvertFrom-ProductControlPoint 1).X 0 'the client origin is a real point'
}

& {
    # The tray menu as [LiveBatchInput]::MenuItems describes it.
    function Item($Id, $Text, $Top, [switch]$Disabled, [switch]$Submenu, [switch]$Separator) {
        [pscustomobject]@{ Id = $Id; Text = $Text; Enabled = !$Disabled; Submenu = [bool]$Submenu; Separator = [bool]$Separator
            Left = 1000; Top = $Top; Right = 1200; Bottom = $Top + 24 }
    }
    $recording = @(
        (Item 100 'Capture region' 100), (Item 0 '' 124 -Separator)
        (Item 110 'Stop recording' 130), (Item 111 'Pause recording' 154), (Item 105 'Open mdcap' 178)
        (Item 0 'Open recovered recording' 202 -Submenu), (Item 0 'Keys' 226 -Submenu), (Item 109 'Quit' 250)
    )
    $stop = Get-ProductMenuTarget $recording $script:ProductMenu.Stop 'Stop recording'
    Assert-Equal "$($stop.X),$($stop.Y)" '1100,142' 'the item is clicked at its centre'
    Assert-Equal (Find-ProductMenuItem $recording $script:ProductMenu.End) $null 'End recording is absent while the recorder answers'
    Assert-Equal (Find-ProductMenuItem $recording 0) $null 'a submenu or separator is never taken for a command'
    $message = ''
    try { [void](Get-ProductMenuTarget $recording $script:ProductMenu.Record 'Record') } catch { $message = $_.Exception.Message }
    Assert-Equal ($message -match "no 'Record' item.*Stop recording") $true 'a missing item names what the menu shows'
    $finishing = @((Item 104 'Record' 130 -Disabled), (Item 112 ('End recording (not responding)' + [char]0x2026) 154))
    $disabled = ''
    try { [void](Get-ProductMenuTarget $finishing $script:ProductMenu.Record 'Record') } catch { $disabled = $_.Exception.Message }
    Assert-Equal ($disabled -match 'disabled') $true 'a disabled item is not clicked'
    Assert-Equal (Get-ProductMenuTarget $finishing $script:ProductMenu.End 'End recording').Y 166 'End recording when it is offered'
    $empty = $false
    try { [void](Get-ProductRectCenter 5 5 5 9) } catch { $empty = $true }
    Assert-Equal $empty $true 'an item without a rectangle is not clicked'
}

& {
    # Log checks of the new cases, on the resident's real lines.
    $quick = @(
        '2026-12-11 11:00:00.000 hotkey: record key: start'
        '2026-12-11 11:00:00.001 record: pick dispatched (record)'
        '2026-12-11 11:00:00.002 hotkey: Ctrl+Alt+Shift+F10'
        '2026-12-11 11:00:00.160 hotkey: record key: stop once the take is known'
        '2026-12-11 11:00:00.161 record: cancel the picker in child 3'
        '2026-12-11 11:00:00.162 hotkey: Ctrl+Alt+Shift+F10'
        '2026-12-11 11:00:00.400 capture done: id=- outcome=cancelled'
    )
    Assert-Equal @(Test-ProductQuickCancel $quick).Count 0 'two quick presses that closed the picker'
    $armed = $quick | ForEach-Object { $_ -replace 'stop once the take is known', 'stop' }
    Assert-Equal @(Test-ProductQuickCancel $armed).Count 0 'the second press may find the pick already armed'
    $noticed = $quick + '2026-12-11 11:00:12.200 recording: Could not close the recording picker. Press Esc in the picker to cancel it.'
    Assert-Equal (@(Test-ProductQuickCancel $noticed) -join ';' -match 'notices were shown') $true 'a late notice fails the case'
    $started = $quick[0..2] + '2026-12-11 11:00:03.000 capture done: id=00000000000000000009-0000000000000000 outcome=recording-started'
    Assert-Equal (@(Test-ProductQuickCancel $started).Count -ge 3) $true 'a take that started is not a cancel'
    Assert-Equal (@(Get-ProductNotices $noticed) -join '|') 'Could not close the recording picker. Press Esc in the picker to cancel it.' 'notices are the recording: lines'
    Assert-Equal @(Get-ProductNotices @('2026-12-11 11:00:00.000 recording stop failed: Timeout', '2026-12-11 11:00:00.000 recording recovery: started pid 9')).Count 0 'log-only lines are not notices'

    $ended = @(
        '2026-12-11 11:05:00.000 hotkey: record key: stop'
        '2026-12-11 11:05:16.000 recording stop failed: Stop was not acknowledged after reconnecting'
        '2026-12-11 11:05:16.001 recording: The recorder is not responding. To end it, choose End recording in the mdcap tray menu. What it recorded so far is kept.'
        '2026-12-11 11:05:20.000 menu: shown for 800 ms, chose 112'
        '2026-12-11 11:05:22.000 record: ended recorder pid 4242'
        '2026-12-11 11:05:23.000 record: the recorder process is gone; the take is over'
        '2026-12-11 11:05:23.100 recording recovery: started pid 4300'
    )
    Assert-Equal @(Test-ProductEndRecording $ended 4242).Count 0 'End recording with recovery started'
    Assert-Equal (@(Test-ProductEndRecording $ended 4243) -join ';' -match 'did not log ending recorder 4243') $true 'another recorder is not the one that was ended'
    Assert-Equal (@(Test-ProductEndRecording $ended[0..5] 4242) -join ';' -match 'recovery was not started') $true 'recovery must follow'
    Assert-Equal (@(Test-ProductEndRecording $ended[3..6] 4242) -join ';' -match 'no "not responding" notice') $true 'the offer must follow the notice'
}

& {
    # The plan: every case is driven, in an order that gives later cases what they need.
    $cases = @(Get-ProductRecordCases)
    $names = @($cases | ForEach-Object Name)
    Assert-Equal ($names -join ',') 'baseline-screenshot,tray-region-bar,key-window-key,tray-display-tray,last-region,cancel,back-to-back,quick-double-press,nested-modal,open-mdcap,end-recording,post-screenshot' 'product route cases'
    Assert-Equal ([Array]::IndexOf($names, 'baseline-screenshot') -lt [Array]::IndexOf($names, 'last-region')) $true 'a screenshot region exists before RecordLastRegion'
    Assert-Equal ([Array]::IndexOf($names, 'nested-modal') -lt [Array]::IndexOf($names, 'open-mdcap')) $true 'a main window exists before Open mdcap reuses it'
    Assert-Equal (@($cases | Where-Object { !$_.Drive -or !$_.Steps }).Count) 0 'every case says how it is driven and what an operator would do'
    Assert-Equal (@($cases | Where-Object Kind -eq 'take' | ForEach-Object Stop | Sort-Object -Unique) -join ',') 'bar,key,menu' 'Stop is driven from the bar, the key and the tray'
    Assert-Equal (@($cases | Where-Object { $_.PSObject.Properties['Target'] } | ForEach-Object Target | Sort-Object -Unique) -join ',') 'display,last,region,window' 'every picker target is driven'
    Assert-Equal (@($cases | Where-Object { $_.PSObject.Properties['Route'] } | ForEach-Object Route | Sort-Object -Unique) -join ',') 'hotkey,menu' 'both start routes are driven'
    $plan = @(Get-ProductRecordPlan)
    Assert-Equal $plan.Count $cases.Count 'the dry run lists every case'
    Assert-Equal ($plan[7] -match 'quick-double-press\s+SendInput the Record hotkey twice') $true 'the dry run says how a case is driven'
    Assert-Equal (@(Get-ProductRecordPlan -Interactive)[7] -match 'Press the Record hotkey twice') $true 'the interactive plan keeps the operator steps'

    # Route assertions by case, on real log lines.
    $menuTake = @(
        '2026-12-11 10:00:00.120 menu: shown for 1400 ms, chose 104'
        '2026-12-11 10:00:00.121 menu: record key: start'
        '2026-12-11 10:00:00.122 record: pick dispatched (record)'
        '2026-12-11 10:00:09.000 menu: shown for 900 ms, chose 110'
        '2026-12-11 10:00:09.001 menu: stop recording'
    )
    $trayCase = $cases | Where-Object Name -eq 'tray-display-tray'
    Assert-ProductRoute $trayCase $menuTake
    $failed = ''
    try { Assert-ProductRoute $trayCase $menuTake[0..3] } catch { $failed = $_.Exception.Message }
    Assert-Equal $failed 'The tray Stop was not dispatched.' 'a tray Stop that was only chosen, not dispatched'
    $failed = ''
    try { Assert-ProductRoute $trayCase $menuTake[1..4] } catch { $failed = $_.Exception.Message }
    Assert-Equal ($failed -match 'did not report Record') $true 'a start that did not come from the native menu'
    $keyCase = $cases | Where-Object Name -eq 'key-window-key'
    $keyTake = @(
        '2026-12-11 10:01:00.000 hotkey: record key: start'
        '2026-12-11 10:01:00.001 record: pick dispatched (record)'
        '2026-12-11 10:01:00.002 hotkey: Ctrl+Alt+Shift+F10'
        '2026-12-11 10:01:08.000 hotkey: record key: stop'
        '2026-12-11 10:01:08.002 hotkey: Ctrl+Alt+Shift+F10'
    )
    Assert-ProductRoute $keyCase $keyTake
    $failed = ''
    try { Assert-ProductRoute $keyCase $keyTake[0..2] } catch { $failed = $_.Exception.Message }
    Assert-Equal $failed 'The second key press was not logged as a Stop.' 'a key Stop that never reached the resident'
}

& {
    # Bounded waits name their step.
    $message = ''
    $script:waitTries = 0
    try { [void](Wait-ProductStep 'cancel: the picker overlay' 30 { $script:waitTries++; $false } 5) } catch { $message = $_.Exception.Message }
    Assert-Equal $message 'cancel: the picker overlay did not happen within 0 s.' 'a wait that runs out names its step'
    Assert-Equal ($script:waitTries -ge 2) $true 'a wait polls until its time is up'
    Assert-Equal (Wait-ProductStep 'value' 1000 { 'ready' }) 'ready' 'a wait returns what its test found'
}

& {
    # Resident log lines exactly as crates/mdcap/src/sys/resident.rs writes them (its test
    # `the_record_log_lines_are_the_ones_the_live_batch_reads` pins the same text).
    $trayTake = @(
        '2026-12-11 10:00:00.120 menu: shown for 1400 ms, chose 104'
        '2026-12-11 10:00:00.121 menu: record key: start'
        '2026-12-11 10:00:00.122 record: pick dispatched (record)'
        '2026-12-11 10:00:04.000 capture done: id=00000000000000000001-0000000000000000 outcome=recording-started'
        '2026-12-11 10:00:09.000 menu: shown for 900 ms, chose 110'
        '2026-12-11 10:00:09.001 menu: stop recording'
        '2026-12-11 10:00:09.002 record: stop Selection(SessionToken(7), Selection { attempt: AttemptId(3), generation: 1 })'
    )
    Assert-Equal (Get-ProductRecordStarts $trayTake 'menu' 'record') 1 'tray start is read from the resident log'
    Assert-Equal (Get-ProductRecordStarts $trayTake 'hotkey' 'record') 0 'a tray start is not a hotkey start'
    Assert-Equal (Get-ProductRecordStarts $trayTake 'menu' 'record-last-region') 0 'the mode must match'
    Assert-Equal ([bool]($trayTake -match 'menu: stop recording$')) $true 'tray Stop line'
    $keyTake = @(
        '2026-12-11 10:01:00.000 hotkey: record key: start'
        '2026-12-11 10:01:00.001 record: pick dispatched (record)'
        '2026-12-11 10:01:00.002 hotkey: Win+Shift+R'
        '2026-12-11 10:01:08.000 hotkey: record key: stop'
        '2026-12-11 10:01:08.001 record: stop Attempt(TakeKey { session: SessionToken(7), attempt: AttemptId(4) })'
        '2026-12-11 10:01:08.002 hotkey: Win+Shift+R'
    )
    Assert-Equal (Get-ProductRecordStarts $keyTake 'hotkey' 'record') 1 'the Stop press is not counted as a second start'
    Assert-Equal ([bool]($keyTake -match 'hotkey: record key: stop$')) $true 'key Stop line'
    $keys = @($keyTake | Select-String 'hotkey: (\S+)$' | ForEach-Object { $_.Matches[0].Groups[1].Value })
    Assert-Equal ($keys -join ',') 'Win+Shift+R,Win+Shift+R' 'record key decisions are not mistaken for key names'
    $asked = @(
        '2026-12-11 10:02:00.000 hotkey: record key: ask the recorder first'
        '2026-12-11 10:02:00.300 record: pick dispatched (record-last-region)'
    )
    Assert-Equal (Get-ProductRecordStarts $asked 'hotkey' 'record-last-region') 1 'a start that first asked the recorder'
    $twice = $trayTake + $trayTake
    Assert-Equal (Get-ProductRecordStarts $twice 'menu' 'record') 2 'back-to-back takes'
    $old = @('2026-12-11 09:00:00.000 menu: capture record')
    Assert-Equal (Get-ProductRecordStarts $old 'menu' 'record') 0 'the pre-take-model line is not a start'
    $undelivered = @('2026-12-11 10:03:00.000 menu: record key: start')
    Assert-Equal (Get-ProductRecordStarts $undelivered 'menu' 'record') 0 'a decision without a dispatched pick is not a start'
}

& {
    # Window reuse: the owner keeps its first command line while its status file names the
    # capture it shows now.
    $library = Join-Path ([IO.Path]::GetTempPath()) ('mdcap-batch-window-' + [guid]::NewGuid().ToString('N'))
    $log = Join-Path $library 'log'
    [void][IO.Directory]::CreateDirectory($log)
    try {
        $canonical = [LiveBatchTree]::CanonicalDirectory($library)
        $app = 'fixture\mdcap-app.exe'
        $first = '00000000000000000001-0000000000000000'
        $second = '00000000000000000002-0000000000000000'
        $owner = '"' + $app + '" "ui" "--open" "' + $first + '" "--library" "' + $canonical + '"'
        $script:windowFixtures = @(
            [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = $owner; ProcessId = 31 }
            [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = '"' + $app + '" "ui" "--open" "' + $second + '" "--library" "' + (Split-Path -Parent $canonical) + '"'; ProcessId = 32 }
            [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = '"' + $app + '" "record" "--library" "' + $canonical + '"'; ProcessId = 33 }
            [pscustomobject]@{ SessionId = 4; ExecutablePath = $app; CommandLine = $owner; ProcessId = 34 }
            [pscustomobject]@{ SessionId = 3; ExecutablePath = 'other\mdcap-app.exe'; CommandLine = $owner; ProcessId = 35 }
        )
        function Get-CimInstance {
            [CmdletBinding()] param($ClassName, $Filter)
            $script:windowFixtures
        }
        function Set-Selection([int]$ProcessId, [string]$Value) {
            [IO.File]::WriteAllText((Join-Path $log "main-window-$ProcessId.txt"), "selected=$Value`n")
        }
        Assert-Equal (@(Get-ProductMainWindows 3 $app $library).ProcessId -join ',') 31 'only the live main window of this session, executable and library'
        # A stale file of a process that is not a live main window names the expected capture.
        Set-Selection 99 $second
        Set-Selection 32 $second
        Set-Selection 31 '-'
        Assert-Equal (Get-ProductMainWindowSelection $library 31) $null 'nothing loaded yet'
        $failure = $null
        try { [void](Wait-ProductMainWindowSelection 3 $app $library $second 250) } catch { $failure = $_.Exception.Message }
        Assert-Equal $failure "Expected one main window showing $second. Found PID 31 selected=-." 'a stale or foreign status file is not the owner selection'
        Set-Selection 31 $first
        $failure = $null
        try { [void](Wait-ProductMainWindowSelection 3 $app $library $second 250) } catch { $failure = $_.Exception.Message }
        Assert-Equal $failure "Expected one main window showing $second. Found PID 31 selected=$first." 'the first take is not the second'
        # The reused window now shows the second take; its command line still names the first.
        Set-Selection 31 $second
        $reused = Wait-ProductMainWindowSelection 3 $app $library $second 250
        Assert-Equal $reused.ProcessId 31 'the reused window is recognised by its published selection'
        Assert-Equal ($reused.CommandLine -like "*$first*") $true 'the reused window keeps its original command line'
        # A second window for the same library is a reuse failure even when it shows the take.
        $script:windowFixtures += [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = '"' + $app + '" "ui" "--open" "' + $second + '"'; ProcessId = 36 }
        Set-Selection 36 $second
        $failure = $null
        try { [void](Wait-ProductMainWindowSelection 3 $app $library $second 250) } catch { $failure = $_.Exception.Message }
        Assert-Equal ($failure -like 'Expected one main window*PID 31*PID 36*') $true 'two windows for one library fail the reuse check'
    } finally {
        [IO.Directory]::Delete($library, $true)
    }
}

& {
    $Only = @('r26/*hdr*', 'r26/*a_real_wgc_display_frame_converts*')
    $DesignHardware = $false
    $regression = $inventory
    # The H.264-only release excludes the HDR10 recording row, so one HDR assertion remains.
    Assert-Equal @($regression | Where-Object Scope -eq 'hdr').Count 1 'one reference HDR assertion'
    $plan = @(Get-BatchStagePlan @('r26') $regression $Only)
    Assert-Equal $plan.Count 2 'R26 selects the HDR gate and the assertion'
    $skips = [Collections.Generic.List[string]]::new()
    function Add-BatchRow($Phase, $Item, $Status, $Reason, $Seconds) {
        Assert-Equal $Status 'SKIPPED' 'HDR gate skips on laptop'
        $skips.Add($Item)
    }
    function Invoke-BatchStage {}
    function Get-BatchTool { throw 'HDR selection must skip before probing tools or endpoints' }
    Invoke-R26
    Assert-Equal ($skips -join ',') (($plan | ForEach-Object { $_.Item }) -join ',') 'each selected HDR row skips independently'
}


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
$quietRun = Join-Path $scratch 'fixture-only'
$switchPath = Join-Path $quietRun 'render-switch.txt'
$imagePaths = Get-BatchVhdPaths $fakeRun 'low-disk'
$journal = Join-Path $fakeRun 'restore.json'
$productJournal = Join-Path $scratch 'product-journal.txt'
try {
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $imagePaths.Image))
    [void][IO.Directory]::CreateDirectory($quietRun)
    $quietState = New-BatchJournal $quietRun
    Assert-Equal $quietState.AudioSwitch $null 'a fixture-only run starts without a recorded switch'
    Assert-Equal ($null -eq $quietState.PSObject.Properties['Cursor']) $true 'journal omits cursor state'
    Restore-BatchRun $quietRun -OwnRun
    Assert-Equal ([IO.File]::Exists((Join-Path $quietRun 'restored.json'))) $true 'fixture-only run needs no desktop recovery'
    Assert-Equal (Read-BatchAudioSwitch $quietRun $switchPath) $null 'a stage that stops before the switch needs no recovery'
    [IO.File]::WriteAllLines($switchPath, [string[]]@('original'))
    Assert-Equal (Read-BatchAudioSwitch $quietRun $switchPath) $null 'an interrupted pre-switch write needs no recovery'
    [IO.File]::WriteAllLines($switchPath, [string[]]@('original', 'replacement'))
    $switch = Read-BatchAudioSwitch $quietRun $switchPath
    Assert-Equal $switch.Original 'original' 'journal records the console default immediately before the switch'
    Assert-Equal $switch.Replacement 'replacement' 'journal records the target of the switch'
    $outside = $false
    try { Read-BatchAudioSwitch $quietRun (Join-Path $scratch 'render-switch.txt') | Out-Null }
    catch { $outside = $true }
    Assert-Equal $outside $true 'audio switch journal is confined to its run'
    $productId = '00000000000000000001-0000000000000000'
    [IO.File]::WriteAllLines($productJournal, @(
        "mdcap-journal 1`tchecksum",
        "created`t$productId`t1`trecording`t320`t240",
        "finished`t$productId`t2000`t1024"
    ))
    $productRows = @(Get-ProductRecordJournal $productJournal)
    $productCreated = @($productRows | Where-Object { $_[0] -eq 'created' -and $_[3] -eq 'recording' })
    Assert-Equal $productCreated.Count 1 'one recording row in the product journal'
    Assert-Equal $productCreated[0][1] $productId 'product journal preserves the capture ID field'
    $legacy = Join-Path $scratch 'legacy-layout'
    $legacyPath = 'C:\Users\kaank\mdcap-batch'
    $oldId = '20261210-170439-0b23c528'
    $oldRequest = Join-Path $legacy "runs\request-$oldId"
    try {
        [void][IO.Directory]::CreateDirectory((Join-Path $legacy 'src\scripts'))
        [void][IO.Directory]::CreateDirectory($oldRequest)
        foreach ($relative in 'src\Cargo.toml','src\Cargo.lock','src\scripts\live-batch-task.ps1') {
            [IO.File]::WriteAllText((Join-Path $legacy $relative), '')
        }
        $record = @{ Control = "$legacyPath\runs\request-$oldId"; Source = "$legacyPath\src"; Runs = "$legacyPath\runs" }
        $record | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $oldRequest 'config.json')
        Assert-Equal (Get-LegacyBatchRequests $legacy $legacyPath) $oldId 'verified legacy layout'
        $oldRun = 'runs\20261210-170439-123-42'
        $foreignRun = 'runs\20261210-170439-321-99'
        foreach ($dir in $oldRun, $foreignRun) { [void][IO.Directory]::CreateDirectory((Join-Path $legacy $dir)) }
        [IO.File]::WriteAllText((Join-Path $oldRequest 'run-path.txt'), (Join-Path $legacy $oldRun))
        foreach ($file in "$oldRun\summary.md","$foreignRun\summary.md",'src\personal.txt',"runs\request-$oldId\personal.txt","runs\request-$oldId\logs.zip") {
            [IO.File]::WriteAllText((Join-Path $legacy $file), '')
        }
        $retire = @(Get-LegacyBatchRetirementFiles $legacy @($oldId))
        Assert-Equal (Compare-Object @("runs\request-$oldId\logs.zip", "$oldRun\summary.md") $retire) $null 'retire only identified outputs'
        foreach ($file in $retire) { [LiveBatchTree]::RemoveFile($legacy, $file) }
        Assert-Equal ([IO.File]::Exists((Join-Path $legacy "$foreignRun\summary.md"))) $true 'unassociated run survives'
        Assert-Equal ([IO.File]::Exists((Join-Path $legacy 'src\personal.txt'))) $true 'unrelated nested source file survives'
        foreach ($extra in 'personal.txt','deployment.lock','runs\request-20261210-170439-0b23c528\restore.json') {
            $path = Join-Path $legacy $extra
            [IO.File]::WriteAllText($path, '')
            $rejected = $false
            try { Get-LegacyBatchRequests $legacy $legacyPath | Out-Null } catch { $rejected = $true }
            Assert-Equal $rejected $true "legacy check refuses $extra"
            [IO.File]::Delete($path)
        }
        $record.Source = 'C:\Other'
        $record | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $oldRequest 'config.json')
        $rejected = $false
        try { Get-LegacyBatchRequests $legacy $legacyPath | Out-Null } catch { $rejected = $true }
        Assert-Equal $rejected $true 'legacy check refuses a foreign source'
        $junction = Join-Path $legacy 'src\link'
        New-Item -ItemType Junction -Path $junction -Target $oldRequest | Out-Null
        try {
            $rejected = $false
            try { Get-LegacyBatchRequests $legacy $legacyPath | Out-Null } catch { $rejected = $_.Exception.Message -like '*reparse point*' }
            Assert-Equal $rejected $true 'legacy check refuses a reparse point'
        } finally { [IO.Directory]::Delete($junction, $false) }
    } finally { [LiveBatchTree]::Remove($legacy) }
    $state = Join-Path $scratch 'pointer-state'
    [void][IO.Directory]::CreateDirectory($state)
    $ownedRun = Join-Path $state '20261210-120000-000-123'
    $rejected = $false
    try { Publish-BatchRunPointer $state $fakeRun } catch { $rejected = $true }
    Assert-Equal $rejected $true 'pointer rejects a run outside the request state'
    Publish-BatchRunPointer $state $ownedRun
    $rejected = $false
    try { Publish-BatchRunPointer $state (Join-Path $state '20261210-120001-000-123') } catch { $rejected = $true }
    Assert-Equal $rejected $true 'pointer will never overwrite an existing file'
    $read = [IO.StreamReader]::new([LiveBatchTree]::ReadFile($scratch, 'pointer-state\run-path.txt'))
    try { Assert-Equal ($read.ReadToEnd()) $ownedRun 'guarded read returns the original pointer' } finally { $read.Dispose() }
    [LiveBatchTree]::Remove($state)
    Assert-Equal ([IO.Directory]::Exists($state)) $false 'guarded deletion removes only the owned fixture'
    $tree = Join-Path $scratch 'owned-tree'
    $sibling = Join-Path $scratch 'unowned-sibling'
    $link = Join-Path $tree 'junction'
    try {
        [void][IO.Directory]::CreateDirectory($tree)
        [void][IO.Directory]::CreateDirectory($sibling)
        [IO.File]::WriteAllText((Join-Path $sibling 'keep.txt'), 'keep')
        New-Item -ItemType Junction -Path $link -Target $sibling | Out-Null
        $rejected = $false
        try { [LiveBatchTree]::Remove($tree) } catch { $rejected = $_.Exception.Message -like '*reparse point*' }
        Assert-Equal $rejected $true 'recursive removal refuses a junction'
        $rejected = $false
        try { [LiveBatchTree]::ReadFile($tree, 'junction\keep.txt').Dispose() } catch { $rejected = $_.Exception.Message -like '*reparse point*' }
        Assert-Equal $rejected $true 'archive reader refuses a junction'
        $rejected = $false
        try { [LiveBatchTree]::RemoveFile($tree, 'junction\keep.txt') } catch { $rejected = $_.Exception.Message -like '*plain directory*' }
        Assert-Equal $rejected $true 'marker cleanup refuses intermediate junctions'
        Assert-Equal ([IO.File]::ReadAllText((Join-Path $sibling 'keep.txt'))) 'keep' 'junction target remains intact'
    } finally {
        if ([IO.Directory]::Exists($link)) { [IO.Directory]::Delete($link, $false) }
        if ([IO.Directory]::Exists($tree)) { [LiveBatchTree]::Remove($tree) }
        if ([IO.Directory]::Exists($sibling)) { [LiveBatchTree]::Remove($sibling) }
    }
    $probeFixture = Join-Path $scratch 'probe-fixture'
    [void][IO.Directory]::CreateDirectory($probeFixture)
    try {
        $clip = Join-Path $probeFixture 'sample.mp4'
        [IO.File]::WriteAllBytes($clip, [byte[]]@(42))
        $csv = Join-Path $probeFixture 'media.csv'
        $header = 'capture_id,journal_duration_ms,journal_bytes,stream_kind,packets,start_100ns,end_100ns'
        $fixtures = @(
            @{ Stage = 'native-10min'; Csv = @('take,600028,1,video,59998,285111,6000271778')
               Movie = '599.998667'; Start = '0.028511'; Duration = '599.998667'; Count = '59998' },
            @{ Stage = 'long-take'; Csv = @('take,1800018,1,video,179997,296778,18000172556')
               Movie = '1800.017256'; Start = '0.029678'; Duration = '1800.017256'; Count = '179997' },
            @{ Stage = 'paused'; Csv = @('take,1366,1,video,7,180889,13653333','take,1366,1,audio,62,0,13226667')
               Movie = '1.365333'; Start = '0.018089'; Duration = '1.347244'; Count = '7' }
        )
        foreach ($fixture in $fixtures) {
            $streams = @([pscustomobject]@{
                codec_type = 'video'; codec_name = 'h264'; start_time = $fixture.Start
                duration = $fixture.Duration; nb_read_packets = $fixture.Count
            })
            if ($fixture.Stage -eq 'paused') {
                $streams += [pscustomobject]@{
                    codec_type = 'audio'; codec_name = 'aac'; start_time = '0.000000'
                    duration = '1.322667'; nb_read_packets = '62'
                }
            }
            [IO.File]::WriteAllLines($csv, [string[]](@($header) + $fixture.Csv))
            $take = [pscustomobject]@{ Stage = $fixture.Stage; Clip = $clip; Expected = $csv }
            $probe = [pscustomobject]@{ streams = $streams; format = [pscustomobject]@{ duration = $fixture.Movie } }
            Assert-Equal ((Compare-PublishedMedia $take $probe) -match 'presentation end') $true "$($fixture.Stage) saved run-3 metadata"
            $probe.format.duration = '1.000000'
            $rejected = $false
            try { Compare-PublishedMedia $take $probe | Out-Null } catch { $rejected = $true }
            Assert-Equal $rejected $true "$($fixture.Stage) rejects an unrelated format duration"
        }
        [IO.File]::WriteAllLines($csv, [string[]]@($header, $fixtures[2].Csv[0]))
        $probe.streams = @($probe.streams[0])
        $probe.format.duration = $fixtures[2].Movie
        $rejected = $false
        try { Compare-PublishedMedia $take $probe | Out-Null } catch { $rejected = $_.Exception.Message -like '*no AAC*' }
        Assert-Equal $rejected $true 'paused proof rejects an otherwise consistent video-only clip'
    } finally { [LiveBatchTree]::Remove($probeFixture) }
    Write-BatchJournal $fakeRun @{ Vhds = @() }
    Write-BatchJournal $fakeRun @{ Vhds = @('fixture') }
    Assert-Equal ((Get-Content -LiteralPath $journal -Raw | ConvertFrom-Json).Vhds[0]) 'fixture' 'atomic journal replacement in Windows PowerShell'
    & {
        # Run A on the laptop: the worker owns its run directory through an ACL like this one
        # (Modify for the user, owner rights cut down to read). File.Replace needs WRITE_DAC
        # there and was denied; the journal rewrite must work with Modify alone.
        $locked = Join-Path $scratch 'limited-acl'
        [void][IO.Directory]::CreateDirectory($locked)
        $me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $icacls = Join-Path $env:SystemRoot 'System32\icacls.exe'
        & $icacls $locked /inheritance:r /grant "*S-1-3-4:(OI)(CI)(RC,S)" /grant "*${me}:(OI)(CI)M" | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Could not build the limited ACL fixture.' }
        try {
            Write-BatchJournal $locked @{ Vhds = @() }
            Assert-BatchJournalRewrite $locked @{ Vhds = @('second') }
            Assert-Equal ((Get-Content -LiteralPath (Join-Path $locked 'restore.json') -Raw | ConvertFrom-Json).Vhds[0]) 'second' 'journal replaced under a Modify-only ACL'
            Assert-Equal ([IO.File]::Exists((Join-Path $locked 'restore.json.pending'))) $false 'no pending journal is left behind'
            # The fixture really is the laptop's condition: the old call is denied in it.
            [IO.File]::WriteAllText((Join-Path $locked 'old.pending'), 'x')
            $denied = $false
            try { [IO.File]::Replace((Join-Path $locked 'old.pending'), (Join-Path $locked 'restore.json'), [NullString]::Value) }
            catch [UnauthorizedAccessException] { $denied = $true }
            catch { $denied = $_.Exception.InnerException -is [UnauthorizedAccessException] }
            # The hosted CI runner's account lets the old call through under this ACL, so there
            # the fixture cannot show the laptop's condition; the rewrite itself is still checked.
            if ($env:GITHUB_ACTIONS -eq 'true') {
                Write-Host "CI runner: File.Replace under the worker ACL was $(if ($denied) { 'denied' } else { 'allowed' }); not checked here."
            } else {
                Assert-Equal $denied $true 'File.Replace is denied under the worker ACL (the run A failure)'
            }
        } finally {
            & $icacls $locked /reset /T /C | Out-Null
            [LiveBatchTree]::Remove($locked)
        }
        $failure = $null
        try { Assert-BatchJournalRewrite (Join-Path $scratch 'no-such-run') @{ Vhds = @() } } catch { $failure = $_.Exception.Message }
        Assert-Equal ($failure -like 'This account cannot replace its own journal in *Nothing was run.') $true 'a journal that cannot be rewritten stops the run at once'
    }
    & {
        # The data folder an ordinary mdcap-app start creates in a profile that had none.
        $data = Join-Path $scratch 'mdcap-data'
        $entry = [pscustomobject]@{ Path = $data; Existed = $false }
        Assert-Equal (Restore-BatchMdcapData $entry) $null 'nothing to do when the folder never appeared'
        [void][IO.Directory]::CreateDirectory($data)
        [IO.File]::WriteAllBytes((Join-Path $data 'setup.lock'), [byte[]]@())
        Assert-Equal (Restore-BatchMdcapData $entry) $null 'an empty gate in a folder the run caused is removed'
        Assert-Equal ([IO.Directory]::Exists($data)) $false 'the folder goes with it'
        # Anything else in it is not the batch's to remove.
        [void][IO.Directory]::CreateDirectory($data)
        [IO.File]::WriteAllBytes((Join-Path $data 'setup.lock'), [byte[]]@())
        [IO.File]::WriteAllText((Join-Path $data 'keys.txt'), 'mine')
        $left = Restore-BatchMdcapData $entry
        Assert-Equal ($left -like '*is not empty; it was left') $true 'a folder with other content is left and reported'
        Assert-Equal ([IO.File]::Exists((Join-Path $data 'keys.txt'))) $true 'other content is untouched'
        # A gate that is not empty is not the installer's empty lock.
        [IO.File]::Delete((Join-Path $data 'keys.txt'))
        [IO.File]::WriteAllText((Join-Path $data 'setup.lock'), 'x')
        [void](Restore-BatchMdcapData $entry)
        Assert-Equal ([IO.File]::Exists((Join-Path $data 'setup.lock'))) $true 'a non-empty setup.lock is left'
        # A folder that was there before the run is never touched.
        [IO.File]::WriteAllBytes((Join-Path $data 'setup.lock'), [byte[]]@())
        Assert-Equal (Restore-BatchMdcapData ([pscustomobject]@{ Path = $data; Existed = $true })) $null 'a pre-existing folder is not examined'
        Assert-Equal ([IO.File]::Exists((Join-Path $data 'setup.lock'))) $true 'a pre-existing folder keeps its gate'
        [LiveBatchTree]::Remove($data)
        Assert-Equal ((Get-BatchMdcapData).Path) (Join-Path $env:LOCALAPPDATA 'mdcap') 'the journalled folder is the per-user data folder'
    }
    & {
        # Run B on the laptop: a helper the run had already closed was still openable (a
        # handle to it was held), and ending it again was refused with "access denied".
        # An exited process is not running, and ending it is not an error.
        $start = New-Object Diagnostics.ProcessStartInfo
        $start.FileName = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
        $start.Arguments = '-NoProfile -NonInteractive -Command "Start-Sleep -Seconds 120"'
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $gone = [Diagnostics.Process]::Start($start)
        $live = [Diagnostics.Process]::Start($start)
        $other = [Diagnostics.Process]::Start($start)
        try {
            $goneCreated = [LiveBatchInput]::Created([uint32]$gone.Id)
            $liveCreated = [LiveBatchInput]::Created([uint32]$live.Id)
            $otherCreated = [LiveBatchInput]::Created([uint32]$other.Id)
            Assert-Equal ([LiveBatchInput]::IsProcess([uint32]$gone.Id, $goneCreated)) $true 'a running process is itself'
            $gone.Kill()
            [void]$gone.WaitForExit(10000)
            # $gone is still held, so the exited process can still be opened.
            Assert-Equal ([LiveBatchInput]::Created([uint32]$gone.Id)) $goneCreated 'an exited process that is still held keeps its identity'
            Assert-Equal ([LiveBatchInput]::IsProcess([uint32]$gone.Id, $goneCreated)) $false 'an exited process is not running'
            [LiveBatchInput]::Terminate([uint32]$gone.Id, $goneCreated)
            $run = Join-Path $scratch 'leftovers'
            [void][IO.Directory]::CreateDirectory($run)
            $journalled = @{ Version = 1; Product = @{ Processes = @(
                @{ Role = 'helper-window'; ProcessId = [string]$gone.Id; Created = [string]$goneCreated }
                @{ Role = 'main-window'; ProcessId = [string]$live.Id; Created = [string]$liveCreated }
                @{ Role = 'recorder'; ProcessId = [string]$other.Id; Created = [string]($otherCreated + 1) }
            ) } }
            [IO.File]::WriteAllText((Join-Path $run 'restored.json'), ($journalled | ConvertTo-Json -Depth 6))
            $ended = @(Stop-BatchJournalledProcesses $run)
            Assert-Equal ($ended -join '|') "Ended leftover main-window process $($live.Id)." 'only the journalled process that still runs is ended'
            Assert-Equal ($live.WaitForExit(10000)) $true 'the leftover is gone'
            Assert-Equal ($other.HasExited) $false 'a process with another creation time is never touched'
            Assert-Equal (@(Stop-BatchJournalledProcesses $run).Count) 0 'a second pass finds nothing'
            Assert-Equal (@(Stop-BatchJournalledProcesses (Join-Path $scratch 'no-run')).Count) 0 'no journal, nothing to do'
            [LiveBatchTree]::Remove($run)
        } finally {
            foreach ($process in $gone, $live, $other) {
                try { if (!$process.HasExited) { $process.Kill() } } catch { }
                $process.Dispose()
            }
        }
    }
    & {
        # The nested-modal case: the editor waits for the box, and the box's button is
        # clicked through the same verified path as every other click.
        $drive = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'live-batch-product-drive.ps1') -Raw
        $from = $drive.IndexOf('function Invoke-ProductNestedCase')
        $case = $drive.Substring($from, $drive.IndexOf('function Test-ProductTakeShown') - $from)
        Assert-Equal ($case -match "editor: waiting for the open message box\$") $true 'the case waits for the resident line'
        Assert-Equal ($case.IndexOf('Test-ProductTakeShown') -lt $case.IndexOf('Invoke-ProductDialogButton')) $true 'the take must not be shown before Cancel'
        Assert-Equal ($case.IndexOf('Invoke-ProductDialogButton') -lt $case.LastIndexOf('Wait-ProductMainWindowSelection')) $true 'the editor is awaited after Cancel'
        $resident = Get-Content -LiteralPath (Join-Path (Split-Path -Parent $PSScriptRoot) 'crates\mdcap\src\sys\resident.rs') -Raw
        Assert-Equal ($resident.Contains('"editor: waiting for the open message box"')) $true 'the resident writes the line the case reads'
        $hostScript = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'live-batch-remote-host.ps1') -Raw
        Assert-Equal ($hostScript -match 'Stop-BatchJournalledProcesses') $true 'the host ends what the worker could not'
        # The host loads the restore script alone; it must load without the profile script.
        $alone = Join-Path $scratch 'host-alone'
        [void][IO.Directory]::CreateDirectory($alone)
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'live-batch-restore.ps1') -Destination (Join-Path $alone 'host-restore.ps1')
        $loaded = & { . (Join-Path $alone 'host-restore.ps1'); [bool](Get-Command Stop-BatchJournalledProcesses -ErrorAction SilentlyContinue) }
        Assert-Equal $loaded $true 'the restore script loads on the host without the profile script'
        [LiveBatchTree]::Remove($alone)
    }
    & {
        # The limited worker must not try to delete its own task: it cannot, and the error
        # looked like a leftover task. The host removes it.
        $worker = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'live-batch-task.ps1') -Raw
        Assert-Equal ($worker -match 'Unregister-ScheduledTask') $false 'the worker does not unregister its task'
        $hostScript = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'live-batch-remote-host.ps1') -Raw
        Assert-Equal ($hostScript -match 'Unregister-ScheduledTask') $true 'the host does'
        $batch = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'live-batch.ps1') -Raw
        Assert-Equal ($batch.IndexOf('Assert-BatchJournalRewrite') -lt $batch.IndexOf("Invoke-BatchStage 'build'")) $true 'the journal rewrite is checked before the build'
        Assert-Equal ($batch.IndexOf("'recorder_launch'") -lt $batch.IndexOf('r26 { Invoke-R26 }')) $true 'the recorder launch is checked before any stage'
    }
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
    foreach ($file in @($imagePaths.Image, $journal, $productJournal, (Join-Path $fakeRun 'vhd-cleanup.log'), $switchPath,
        (Join-Path $quietRun 'restore.json'), (Join-Path $quietRun 'restore.json.pending'),
        (Join-Path $quietRun 'restored.json'), (Join-Path $quietRun 'restore-status.log'))) {
        [IO.File]::Delete($file)
    }
    foreach ($directory in @((Split-Path -Parent $imagePaths.Image), (Join-Path $fakeRun 'r26'), $fakeRun, $quietRun, $scratch)) {
        if ([IO.Directory]::Exists($directory)) { [IO.Directory]::Delete($directory, $false) }
    }
}

$manual = @(Get-BatchStagePlan @('regression', 'r26') $inventory @('*repeated-open'))
Assert-Equal $manual.Count 1 'Manual evidence does not enter the ignored Rust test runner'
Assert-Equal $manual[0].Phase 'r26' 'Only selects the main window hand check'

& {
    # D1. Guards: the decision is pure. A press goes only to the expected process, window and
    # class; a plain key only to the expected process, or (for the picker, which never takes
    # the foreground) only while the picker shows and the key is held as a hotkey.
    function New-Seen([uint32]$ProcessId, [int]$Window, [int]$Root, [string]$Class, [string]$RootClass, [bool]$Taken = $false) {
        $seen = New-Object 'LiveBatchInput+Seen'
        $seen.ProcessId = $ProcessId; $seen.Window = [IntPtr]$Window; $seen.Root = [IntPtr]$Root
        $seen.ClassName = $Class; $seen.RootClass = $RootClass; $seen.HotkeyTaken = $Taken
        $seen
    }
    $menu = New-ProductExpect "the tray menu's 'Record'" 500 ([IntPtr]77) '#32768'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 500 77 77 '#32768' '#32768'), $menu)) $null 'the resident menu under the pointer'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 501 77 77 '#32768' '#32768'), $menu) -match 'another process \(expected process 500, found process 501') $true 'a menu of another process is refused, naming both'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 500 78 78 '#32768' '#32768'), $menu) -match 'not the expected window') $true 'another menu window of the same process is refused'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 500 77 77 'Button' 'Chrome_WidgetWin_1'), $menu) -match "not of class '#32768'") $true 'the wrong class is refused'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Object 'LiveBatchInput+Seen'), $menu) -match 'no window at the point') $true 'nothing at the point is refused'
    $box = New-ProductExpect 'the mdcap message box' 500 ([IntPtr]90) '#32770'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 500 91 90 'Button' '#32770'), $box)) $null 'a button inside the expected message box'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 500 91 92 'Button' '#32770'), $box) -match 'not the expected window') $true 'a button of another message box is refused'
    $overlay = Get-ProductPickerPointExpect 600
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 600 5 5 'mdcap frozen display' 'mdcap frozen display'), $overlay)) $null 'the picker overlay of this capture helper'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 600 5 5 'Notepad' 'Notepad'), $overlay) -match "not of class 'mdcap \*'") $true 'another window of the helper is not the overlay'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 601 5 5 'mdcap frozen display' 'mdcap frozen display'), $overlay) -match 'another process') $true 'the overlay of an older helper is refused'
    Assert-Equal ([LiveBatchInput]::ClickRefusal((New-Seen 600 5 5 'x' 'x'), (New-Object 'LiveBatchInput+Expect')) -match 'names no process') $true 'an expectation without a process allows nothing'

    $resident = New-ProductExpect 'the tray menu' 500
    Assert-Equal ([LiveBatchInput]::KeyRefusal((New-Seen 500 10 10 'mdcap-resident' 'mdcap-resident'), $resident)) $null 'Escape while the resident holds the foreground'
    Assert-Equal ([LiveBatchInput]::KeyRefusal((New-Seen 777 10 10 'Chrome_WidgetWin_1' 'Chrome_WidgetWin_1'), $resident) -match 'foreground window belongs to another process \(expected process 500, found process 777') $true 'Escape is not typed into another application'
    Assert-Equal ([LiveBatchInput]::KeyRefusal((New-Object 'LiveBatchInput+Seen'), $resident) -match 'no foreground window') $true 'no foreground window, no key'
    $picker = Get-ProductPickerKeyExpect 600
    Assert-Equal $picker.Hotkey $true 'picker keys are checked as hotkeys'
    Assert-Equal ([LiveBatchInput]::KeyRefusal((New-Seen 600 5 5 'mdcap frozen display' 'mdcap frozen display' $true), $picker)) $null 'Enter while the picker shows and holds it'
    Assert-Equal ([LiveBatchInput]::KeyRefusal((New-Seen 600 5 5 'mdcap frozen display' 'mdcap frozen display' $false), $picker) -match 'would go to the foreground window') $true 'Enter that nobody holds as a hotkey is not sent'
    Assert-Equal ([LiveBatchInput]::KeyRefusal((New-Object 'LiveBatchInput+Seen'), $picker) -match "shows no 'mdcap frozen display' window") $true 'no picker window, no key'
    Assert-Equal ([LiveBatchInput]::KeyRefusal((New-Seen 601 5 5 'mdcap frozen display' 'mdcap frozen display' $true), $picker) -match 'process 600 shows no') $true 'another helper holding the key is not this picker'
    $none = $false
    try { [void](New-ProductExpect 'nobody' 0) } catch { $none = $true }
    Assert-Equal $none $true 'an expectation needs a process'

    # A plain key carries its guard on the key itself; a hotkey chord has none.
    $enter = @(Get-ProductKeyInputs (ConvertFrom-ProductKeyText 'Enter') 40 $picker)
    Assert-Equal (($enter | ForEach-Object Kind) -join ',') 'keydown,wait,key' 'a guarded key: checked press, hold, release'
    Assert-Equal ([object]::ReferenceEquals($enter[0].Expect, $picker)) $true 'the press carries the expectation'
    Assert-Equal (@(Get-ProductKeyInputs (ConvertFrom-ProductKeyText 'Win+Shift+R') | Where-Object Kind -eq 'keydown').Count) 0 'a hotkey chord is not foreground-checked'
    $blind = $false
    try { Send-ProductKey 'Enter' 'a step' $null } catch { $blind = $_.Exception.Message -match 'needs the process' }
    Assert-Equal $blind $true 'a plain key without a receiver is never sent'
}

& {
    # D1 and D5. A refused guard sends nothing after it, and whatever was pressed before is
    # released in the finally, with every modifier the system still reports down.
    $sent = [Collections.Generic.List[string]]::new()
    $script:refuseAt = ''
    function Invoke-ProductInputStep($One) {
        $name = "$($One.Kind)$(if ($One.Kind -in 'key', 'button') { if ($One.Up) { '^' } else { 'v' } })$(if ($One.Kind -in 'key', 'keydown') { $One.Vk } elseif ($One.Kind -in 'press', 'button') { $One.Button })"
        if ($One.Kind -eq $script:refuseAt) { throw 'Nothing was sent to the fixture: the foreground window belongs to another process.' }
        if ($One.Kind -ne 'wait') { $sent.Add($name) }
    }
    $script:held = @()
    function Get-ProductHeldModifiers { $script:held }
    $expect = New-ProductExpect 'the fixture' 9

    Send-ProductInputs (Get-ProductKeyInputs (ConvertFrom-ProductKeyText 'Win+Shift+R')) 'chord'
    Assert-Equal ($sent -join ' ') 'keyv91 keyv16 keyv82 key^82 key^16 key^91' 'a chord that ran needs no extra release'

    # The key of a modified chord is refused: the modifiers already down come back up.
    $sent.Clear(); $script:refuseAt = 'keydown'
    $message = ''
    try { Send-ProductInputs (Get-ProductKeyInputs (ConvertFrom-ProductKeyText 'Ctrl+Shift+S') 40 $expect) 'save: Ctrl+Shift+S' } catch { $message = $_.Exception.Message }
    Assert-Equal ($sent -join ' ') 'keyv17 keyv16 key^16 key^17' 'the refused key is never pressed and the modifiers are released, newest first'
    Assert-Equal ($message -match '^save: Ctrl\+Shift\+S could not be sent\. Nothing was sent to the fixture') $true 'the error names the step and the refusal'

    # A refused click: the pointer does not even move.
    $sent.Clear(); $script:refuseAt = 'check'
    $message = ''
    try { Send-ProductInputs (Get-ProductClickInputs 10 10 @(0, 0, 100, 100) 0 $expect) 'menu: click' } catch { $message = $_.Exception.Message }
    Assert-Equal $sent.Count 0 'a click whose target is not there sends nothing at all'
    Assert-Equal ($message -match '^menu: click could not be sent') $true 'the refused click names its step'
    # The target vanishes between the move and the press: no button goes down or up.
    $sent.Clear(); $script:refuseAt = 'press'
    try { Send-ProductInputs (Get-ProductClickInputs 10 10 @(0, 0, 100, 100) 0 $expect) 'menu: click' } catch { }
    Assert-Equal ($sent -join ' ') 'check move' 'a press refused at the last moment leaves no button event'

    # An exception in the middle of a drag releases the button; a modifier the system still
    # reports down is released whatever the sequence did.
    $sent.Clear(); $script:refuseAt = 'move-after-press'
    function Invoke-ProductInputStep($One) {
        if ($One.Kind -eq 'move' -and ($sent -contains 'press0')) { throw 'the display went away' }
        if ($One.Kind -ne 'wait') { $sent.Add("$($One.Kind)$(if ($One.Kind -in 'press') { $One.Button })$(if ($One.Kind -eq 'button') { "^$($One.Button)" })$(if ($One.Kind -eq 'key') { "^$($One.Vk)" })") }
    }
    $script:held = @(0x5B, 0xA0)
    try { Send-ProductInputs (Get-ProductDragInputs @(10, 10) @(50, 50) @(0, 0, 100, 100) 2 $expect) 'drag' } catch { }
    Assert-Equal ($sent -join ' ') 'check move press0 button^0 key^91 key^160' 'the button is released, then every held modifier'

    # The release sequence on its own.
    $chord = @(Get-ProductKeyInputs (ConvertFrom-ProductKeyText 'Ctrl+Alt+Shift+F10'))
    $release = @(Get-ProductReleaseInputs $chord 3)
    Assert-Equal (($release | ForEach-Object { "$($_.Vk)$($_.Up)" }) -join ' ') '16True 18True 17True' 'three modifiers down, released in reverse'
    Assert-Equal @(Get-ProductReleaseInputs $chord $chord.Count).Count 0 'a completed chord leaves nothing down'
    Assert-Equal @(Get-ProductReleaseInputs $chord 0).Count 0 'nothing sent, nothing to release'
    $mixed = @(Get-ProductReleaseInputs $chord 4 @(0x5B, 0x11))
    Assert-Equal (($mixed | ForEach-Object Vk) -join ',') '121,16,18,17,91' 'held modifiers are added once, after what the sequence pressed'
    Assert-Equal (@($mixed | Where-Object { !$_.Up }).Count) 0 'a release sequence only releases'
}

& {
    # D3. The helper window is a child of the batch with a title of its own.
    $script = Get-ProductHelperScript 'mdcap batch target 0123abcd'
    Assert-Equal ($script -match "\.Text = 'mdcap batch target 0123abcd'") $true 'the form carries the unique title'
    Assert-Equal ($script -match "WriteLine\('window=' \+ \`$form\.Handle\.ToInt64\(\)\)") $true 'the child reports its window handle'
    Assert-Equal ($script -match 'notepad') $false 'no borrowed application'
    $injected = $false
    try { [void](Get-ProductHelperScript "x'; Remove-Item C:\ -Recurse; '") } catch { $injected = $true }
    Assert-Equal $injected $true 'a title cannot carry script'
    Assert-Equal (ConvertFrom-ProductHelperReport 'window=197862').ToInt64() 197862 'the reported handle'
    foreach ($bad in '', 'window=0', 'window=abc', 'hwnd=5', 'window=5 extra') {
        $refused = $false
        try { [void](ConvertFrom-ProductHelperReport $bad) } catch { $refused = $true }
        Assert-Equal $refused $true "helper report '$bad' is refused"
    }
}

& {
    # D6 and D7, with the process functions replaced.
    $WarningPreference = 'SilentlyContinue'
    $calls = [Collections.Generic.List[string]]::new()
    $script:createdNow = 5000
    function Get-ProductProcessCreated($ProcessId) { $script:createdNow }
    function Suspend-ProductProcess($ProcessId, $Created) {
        if ($Created -ne 5000) { throw "Process $ProcessId is not the process that was identified; refusing to suspend it." }
        $calls.Add("suspend $ProcessId@$Created")
    }
    $driver = [pscustomobject]@{ Known = @{}; Profile = $null; Suspended = $null; Resident = 'fixture\mdcap.exe'; Process = $null }

    # The recorder's creation time is read once, when it is first seen.
    $first = Register-ProductProcess $driver 'recorder' 24
    $script:createdNow = 9999   # the id was reused since
    Assert-Equal (Register-ProductProcess $driver 'recorder' 24).Created 5000 'a later look does not replace the first identity'
    $take = [pscustomobject]@{ ProcessId = [uint32]24; Created = $first.Created }
    Suspend-ProductRecorder $driver $take
    Assert-Equal ($calls -join ',') 'suspend 24@5000' 'the suspend carries the identity first seen, not one read just before'
    Assert-Equal "$($driver.Suspended.ProcessId)@$($driver.Suspended.Created)" '24@5000' 'what was suspended is remembered for the resume'
    $driver.Suspended = $null
    $stale = [pscustomobject]@{ ProcessId = [uint32]24; Created = [long]4999 }
    $refused = ''
    try { Suspend-ProductRecorder $driver $stale } catch { $refused = $_.Exception.Message }
    Assert-Equal ($refused -match 'refusing to suspend') $true 'another process under the id is not suspended'
    Assert-Equal $driver.Suspended $null 'and nothing is recorded as suspended'

    # The second start: only while the original resident lives.
    function New-FixtureProcess([int]$Id, [bool]$Exited, [bool]$HandsOver) {
        $process = [pscustomobject]@{ Id = $Id; HasExited = $Exited; HandsOver = $HandsOver }
        $process | Add-Member ScriptMethod WaitForExit { param($Timeout) $this.HandsOver } -PassThru
    }
    $script:copies = 0
    $script:copy = New-FixtureProcess 71 $false $true
    function Start-ProductResidentCopy($Resident) { $script:copies++; $script:copy }
    $driver.Process = New-FixtureProcess 22 $true $true
    $message = ''
    try { Invoke-ProductSecondStart $driver 'menu' } catch { $message = $_.Exception.Message }
    Assert-Equal "$($script:copies) $($message -match 'no longer running')" '0 True' 'no second start when the resident is gone'
    $driver.Process = New-FixtureProcess 22 $false $true
    Invoke-ProductSecondStart $driver 'menu'
    Assert-Equal "$($script:copies) $($driver.Known.Count)" '1 1' 'a second start that hands over leaves nothing to clean'
    # The copy does not exit: it became a resident. It is recorded for cleanup and the step fails.
    $script:copy = New-FixtureProcess 72 $false $false
    $script:createdNow = 7200
    $message = ''
    try { Invoke-ProductSecondStart $driver 'menu' } catch { $message = $_.Exception.Message }
    Assert-Equal ($message -match 'did not hand the menu request') $true 'a second start that stays fails the step'
    Assert-Equal "$($driver.Known['resident-copy 72'].ProcessId)@$($driver.Known['resident-copy 72'].Created)" '72@7200' 'and is remembered by id and creation time'
}

& {
    # D2 and D7. Cleanup closes the main windows it opened, ends what will not close by its
    # first-seen identity, and ends a second start that became a resident.
    $WarningPreference = 'SilentlyContinue'
    $steps = [Collections.Generic.List[string]]::new()
    $library = $PSScriptRoot
    $canonical = [LiveBatchTree]::CanonicalDirectory($library)
    $app = 'fixture\mdcap-app.exe'
    $script:alive = @{ 31 = $true; 32 = $true }
    function Start-Sleep { }
    function Read-Host($Prompt) { throw 'the unattended path asked an operator' }
    function Get-CimInstance {
        [CmdletBinding()] param($ClassName, $Filter)
        foreach ($id in 31, 32) {
            if ($script:alive[$id]) { [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = '"' + $app + '" "ui" "--library" "' + $canonical + '"'; ProcessId = $id } }
        }
        # Never this run's: another library, another executable, another session.
        [pscustomobject]@{ SessionId = 3; ExecutablePath = $app; CommandLine = '"' + $app + '" "ui" "--library" "' + (Split-Path -Parent $canonical) + '"'; ProcessId = 41 }
        [pscustomobject]@{ SessionId = 3; ExecutablePath = 'other\mdcap-app.exe'; CommandLine = '"x" "ui"'; ProcessId = 42 }
        [pscustomobject]@{ SessionId = 4; ExecutablePath = $app; CommandLine = '"' + $app + '" "ui"'; ProcessId = 43 }
    }
    function Get-ProductProcessCreated($ProcessId) { 1000 + $ProcessId }
    function Get-ProductProcessWindows($ProcessId) { @("w$ProcessId-a", "w$ProcessId-b") }
    function Close-ProductWindow($Window) {
        $steps.Add("close $Window")
        if ($Window -eq 'w31-b') { $script:alive[31] = $false }   # 31 closes; 32 ignores the request
    }
    function Test-ProductProcess($ProcessId, $Created) { [bool]$script:alive[[int]$ProcessId] -and $Created -eq 1000 + $ProcessId -or ($ProcessId -eq 72 -and $Created -eq 7200) }
    function Stop-ProductProcess($ProcessId, $Created) { $steps.Add("end $ProcessId@$Created"); $script:alive[[int]$ProcessId] = $false }
    function Resume-ProductProcess($ProcessId, $Created) { }
    function Invoke-BatchCommand($Exe, $Arguments) { $steps.Add('--quit'); $script:fixtureResident.HasExited = $true }
    $script:fixtureResident = [pscustomobject]@{ HasExited = $false; Id = 22 }
    $script:fixtureResident | Add-Member ScriptMethod WaitForExit { param($Timeout) $this.HasExited }
    $known = @{
        'main-window 31' = [pscustomobject]@{ Role = 'main-window'; ProcessId = [uint32]31; Created = [long]1031 }
        'main-window 32' = [pscustomobject]@{ Role = 'main-window'; ProcessId = [uint32]32; Created = [long]1032 }
        'resident-copy 72' = [pscustomobject]@{ Role = 'resident-copy'; ProcessId = [uint32]72; Created = [long]7200 }
    }
    Stop-ProductRecordUnattended $script:fixtureResident 3 'fixture\mdcap.exe' $app $library $null 0 0 -Known $known
    Assert-Equal (($steps | Where-Object { $_ -like 'close *' }) -join ',') 'close w31-a,close w31-b,close w32-a,close w32-b' 'every window of the main windows of this run is asked to close'
    Assert-Equal ($steps -contains 'end 32@1032') $true 'a main window that stays is ended by its first-seen identity'
    Assert-Equal ($steps -contains 'end 31@1031') $false 'a main window that closed is not ended'
    Assert-Equal (@($steps | Where-Object { $_ -match '^(close w4|end 4)' }).Count) 0 'main windows of another library, executable or session are never touched'
    Assert-Equal ([Array]::IndexOf($steps.ToArray(), 'end 32@1032') -lt [Array]::IndexOf($steps.ToArray(), '--quit')) $true 'the windows are closed before the resident is asked to quit'
    Assert-Equal $steps[-1] 'end 72@7200' 'a second start that became a resident is ended last, by identity'
}

& {
    # D4. The profile journal: what the run created is removed, nothing else is, and a killed
    # run is cleaned from the journal alone.
    $WarningPreference = 'SilentlyContinue'
    $base = Join-Path ([IO.Path]::GetTempPath()) ('mdcap-batch-profile-' + [guid]::NewGuid().ToString('N'))
    $ended = [Collections.Generic.List[string]]::new()
    function Test-ProductProcess($ProcessId, $Created) { $ProcessId -ne 99 }
    function Stop-ProductProcess($ProcessId, $Created) { $ended.Add("$ProcessId@$Created") }
    function Remove-ProductIconKey($Name, $Resident) { $ended.Add("key $Name") }
    function New-Layout([string]$Name) {
        $at = Join-Path $base $Name
        [pscustomobject]@{
            Local = Join-Path $at 'local\mdcap'; Roaming = Join-Path $at 'roaming\mdcap'
            Library = Join-Path $at 'local\mdcap\library'; Exports = Join-Path $at 'videos\Screen Recordings'
            Screens = Join-Path $at 'pictures\Screenshots'
        }
    }
    function New-Journal($Layout) { New-ProductProfileJournal $Layout.Local $Layout.Roaming $Layout.Library $Layout.Exports $Layout.Screens }
    function Write-Bytes([string]$Path, [string]$Text) {
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $Path))
        [IO.File]::WriteAllBytes($Path, [Text.Encoding]::UTF8.GetBytes($Text))
    }
    # What a run leaves: a library with two captures, a log, keys, a Videos copy, a flat copy.
    function Invoke-FixtureRun($Layout, $Journal) {
        $keys = [Text.Encoding]::UTF8.GetBytes("Ctrl+Alt+Shift+F10 = record`r`n")
        $keysFile = Join-Path $Layout.Roaming 'keys.txt'
        Add-ProductJournalFile $Journal 'keys' $keysFile ([string]$keys.Length) (Get-ProductBytesHash $keys)
        [void][IO.Directory]::CreateDirectory($Layout.Roaming)
        [IO.File]::WriteAllBytes($keysFile, $keys)
        Add-ProductJournalProcess $Journal 'resident' 22 1022
        Add-ProductJournalProcess $Journal 'recorder' 24 1024
        Add-ProductJournalProcess $Journal 'helper-window' 99 1099
        Write-Bytes (Join-Path $Layout.Library 'journal.txt') "mdcap-journal 1`tx`ncreated`t0001`t1`tscreenshot`ncreated`t0002`t2`trecording`nfinished`t0002`t9`n"
        Write-Bytes (Join-Path $Layout.Library '2026\12\11\000001-0002\clip.mp4') 'clip'
        Write-Bytes (Join-Path $Layout.Library 'log\main-window-31.txt') 'selected=0002'
        Write-Bytes (Join-Path $Layout.Local 'log\resident.log') 'start'
        Write-Bytes (Join-Path $Layout.Exports 'take 1.mp4') 'clip'
        Write-Bytes (Join-Path $Layout.Screens 'shot 1.png') 'png'
    }
    try {
        # 1. A complete run in a profile that had none of mdcap's folders.
        $layout = New-Layout 'fresh'
        Write-Bytes (Join-Path $layout.Screens 'holiday.png') 'mine'
        $journal = New-Journal $layout
        Assert-Equal "$($journal.Library.Existed) $($journal.Exports.Existed) $($journal.Screenshots.Existed) $($journal.Roots[0].Existed)" 'False False True False' 'what existed is recorded before anything is created'
        Invoke-FixtureRun $layout $journal
        Update-ProductProfileJournal $journal @('holiday.png')
        Assert-Equal (($journal.CaptureIds | Sort-Object) -join ',') '0001,0002' 'the library captures are journalled'
        Assert-Equal ((@($journal.Files | ForEach-Object Kind) | Sort-Object) -join ',') 'keys,screenshot-copy,videos-copy' 'the keys file, the Videos copy and the flat screenshot copy are journalled'
        Assert-Equal (Test-ProductJournalHasFile $journal (Join-Path $layout.Screens 'holiday.png')) $false 'a picture that was there before is never journalled'
        # The journal survives the batch's restore.json: restore from the parsed copy alone.
        $parsed = ($journal | ConvertTo-Json -Depth 8) | ConvertFrom-Json
        $issues = @(Restore-ProductProfile $parsed)
        Assert-Equal ($issues -join '; ') '' 'a killed run is cleaned from the journal alone'
        Assert-Equal ($ended -join ',') '22@1022,24@1024' 'leftover processes are ended by id and creation time; one that is gone is not'
        foreach ($gone in $layout.Local, $layout.Roaming, $layout.Exports, (Join-Path $layout.Screens 'shot 1.png')) {
            Assert-Equal (Test-Path -LiteralPath $gone) $false "removed: $gone"
        }
        Assert-Equal ([IO.File]::ReadAllText((Join-Path $layout.Screens 'holiday.png'))) 'mine' 'the picture that was there before is untouched'
        Assert-Equal (Test-Path -LiteralPath (Split-Path -Parent $layout.Local)) $true 'folders above mdcap''s own are never removed'
        Assert-Equal @(Restore-ProductProfile $parsed).Count 0 'restoring twice changes nothing'

        # 2. Bytes changed since the run wrote them: left in place and reported.
        $layout = New-Layout 'changed'
        $journal = New-Journal $layout
        Invoke-FixtureRun $layout $journal
        Update-ProductProfileJournal $journal @()
        Write-Bytes (Join-Path $layout.Roaming 'keys.txt') "PrintScreen = select`r`n"          # the owner edited it
        [IO.File]::AppendAllText((Join-Path $layout.Exports 'take 1.mp4'), 'more')
        Write-Bytes (Join-Path $layout.Exports 'my own clip.mp4') 'not the run''s'               # appeared after the last journal update
        $issues = @(Restore-ProductProfile (($journal | ConvertTo-Json -Depth 8) | ConvertFrom-Json))
        Assert-Equal (@($issues | Where-Object { $_ -match 'keys\.txt changed since the run wrote it; left in place' }).Count) 1 'the edited keys file is reported'
        Assert-Equal ([IO.File]::ReadAllText((Join-Path $layout.Roaming 'keys.txt'))) "PrintScreen = select`r`n" 'and left exactly as edited'
        Assert-Equal (Test-Path -LiteralPath (Join-Path $layout.Exports 'take 1.mp4')) $true 'a changed copy is left'
        Assert-Equal ([IO.File]::ReadAllText((Join-Path $layout.Exports 'my own clip.mp4'))) 'not the run''s' 'a file the journal does not name is never removed'
        Assert-Equal (@($issues | Where-Object { $_ -match 'Screen Recordings holds 2 item\(s\) the run did not record; left in place' }).Count) 1 'the folder that is not empty stays and is reported'
        Assert-Equal (Test-Path -LiteralPath $layout.Library) $false 'the library the run created whole is still removed'

        # 3. Folders that existed before: nothing of theirs is removed.
        $layout = New-Layout 'existing'
        Write-Bytes (Join-Path $layout.Local 'log\resident.log') "old line`r`n"
        Write-Bytes (Join-Path $layout.Local 'settings.txt') 'theme=dark'
        [void][IO.Directory]::CreateDirectory((Join-Path $layout.Local 'empty-before'))
        Write-Bytes (Join-Path $layout.Roaming 'notes.txt') 'keep'
        Write-Bytes (Join-Path $layout.Exports 'older take.mp4') 'older'
        $journal = New-Journal $layout
        Assert-Equal "$($journal.Roots[0].Existed) $($journal.Roots[0].Files.Count) $($journal.Exports.Existed)" 'True 2 True' 'the folders and files that exist are snapshotted'
        $keys = [Text.Encoding]::UTF8.GetBytes('k')
        Add-ProductJournalFile $journal 'keys' (Join-Path $layout.Roaming 'keys.txt') '1' (Get-ProductBytesHash $keys)
        [IO.File]::WriteAllBytes((Join-Path $layout.Roaming 'keys.txt'), $keys)
        [IO.File]::AppendAllText((Join-Path $layout.Local 'log\resident.log'), "run line`r`n")     # the resident appends
        Write-Bytes (Join-Path $layout.Local 'log\shot-1.log') 'new'
        Write-Bytes (Join-Path $layout.Local 'cache\warm\marker') 'new'
        Write-Bytes (Join-Path $layout.Local 'settings.txt') 'theme=lite'                          # rewritten, not appended
        Write-Bytes (Join-Path $layout.Library 'journal.txt') "created`t0007`t1`tscreenshot`n"
        Write-Bytes (Join-Path $layout.Exports 'new take.mp4') 'new'
        Update-ProductProfileJournal $journal @()
        Assert-Equal (Test-ProductJournalHasFile $journal (Join-Path $layout.Exports 'new take.mp4')) $false 'copies in a Videos folder that existed before are not claimed'
        $issues = @(Restore-ProductProfile (($journal | ConvertTo-Json -Depth 8) | ConvertFrom-Json))
        Assert-Equal ([IO.File]::ReadAllText((Join-Path $layout.Local 'log\resident.log'))) "old line`r`n" 'a log that only grew is cut back to its old bytes'
        Assert-Equal (Test-Path -LiteralPath (Join-Path $layout.Local 'log\shot-1.log')) $false 'a file that was not there before is removed'
        Assert-Equal (Test-Path -LiteralPath (Join-Path $layout.Local 'cache')) $false 'folders the run made are removed when empty'
        Assert-Equal (Test-Path -LiteralPath (Join-Path $layout.Local 'empty-before')) $true 'an empty folder that was there before stays'
        Assert-Equal ([IO.File]::ReadAllText((Join-Path $layout.Local 'settings.txt'))) 'theme=lite' 'a pre-existing file that was rewritten is not touched'
        Assert-Equal (@($issues | Where-Object { $_ -match 'settings\.txt existed before the run and its contents changed' }).Count) 1 'and is reported'
        Assert-Equal ([IO.File]::ReadAllText((Join-Path $layout.Roaming 'notes.txt'))) 'keep' 'the roaming folder keeps what it had'
        Assert-Equal (Test-Path -LiteralPath (Join-Path $layout.Roaming 'keys.txt')) $false 'the keys file the run wrote is removed from the folder that existed'
        Assert-Equal (@([IO.Directory]::GetFiles($layout.Exports)).Count) 2 'a Videos folder that existed before is left entirely alone'
        Assert-Equal (Test-Path -LiteralPath $layout.Library) $false 'the library the run created is removed'
        # A library that existed before the run is never removed, whatever the journal lists.
        Write-Bytes (Join-Path $layout.Library 'journal.txt') "created`t0007`t1`tscreenshot`n"
        $old = New-Journal $layout
        Assert-Equal $old.Library.Existed $true 'an existing library is recorded as existing'
        $old.CaptureIds = @('0007')
        [void](Restore-ProductProfile $old)
        Assert-Equal (Test-Path -LiteralPath (Join-Path $layout.Library 'journal.txt')) $true 'a library that existed before is never removed'

        # 4. The library holds a capture the run did not record (mdcap was used after a
        # killed run): the library and mdcap's folders are left whole.
        $layout = New-Layout 'used'
        $journal = New-Journal $layout
        Invoke-FixtureRun $layout $journal
        Update-ProductProfileJournal $journal @()
        [IO.File]::AppendAllText((Join-Path $layout.Library 'journal.txt'), "created`t0003`t3`tscreenshot`n")
        Write-Bytes (Join-Path $layout.Local 'log\later.log') 'later'
        $issues = @(Restore-ProductProfile (($journal | ConvertTo-Json -Depth 8) | ConvertFrom-Json))
        Assert-Equal (@($issues | Where-Object { $_ -match 'holds 1 capture\(s\) the run did not record \(first: 0003\)' }).Count) 1 'an unrecorded capture is reported'
        Assert-Equal (Test-Path -LiteralPath (Join-Path $layout.Library '2026\12\11\000001-0002\clip.mp4')) $true 'the library stays whole'
        Assert-Equal (Test-Path -LiteralPath (Join-Path $layout.Local 'log\later.log')) $true 'and so does everything around it'

        # A changed keys file in a folder that existed is not swept as "new" by the folder pass.
        $layout = New-Layout 'kept'
        Write-Bytes (Join-Path $layout.Roaming 'notes.txt') 'keep'
        $journal = New-Journal $layout
        Add-ProductJournalFile $journal 'keys' (Join-Path $layout.Roaming 'keys.txt') '1' (Get-ProductBytesHash ([byte[]]@(107)))
        Write-Bytes (Join-Path $layout.Roaming 'keys.txt') 'edited by the owner'
        [void](Restore-ProductProfile $journal)
        Assert-Equal ([IO.File]::ReadAllText((Join-Path $layout.Roaming 'keys.txt'))) 'edited by the owner' 'a journalled file that changed survives both passes'

        # A journal of another version is not acted on.
        $other = New-Journal (New-Layout 'version')
        $other.Version = 2
        Assert-Equal (@(Restore-ProductProfile $other) -join '') 'the profile journal has version 2' 'an unknown journal version changes nothing'
    } finally {
        if (Test-Path -LiteralPath $base) { [LiveBatchTree]::Remove($base) }
    }

    # The notification-icon settings key Explorer adds for this resident.
    $after = @(
        [pscustomobject]@{ Name = '100'; ExecutablePath = 'C:\Windows\explorer.exe' }
        [pscustomobject]@{ Name = '200'; ExecutablePath = 'D:\repo\target\release\mdcap.exe' }
        [pscustomobject]@{ Name = '300'; ExecutablePath = 'd:\repo\target\release\MDCAP.exe' }
        [pscustomobject]@{ Name = '400'; ExecutablePath = 'C:\Program Files\mdcap\mdcap.exe' }
    )
    Assert-Equal ((Select-ProductNewIconKeys @('100', '200') $after 'D:\repo\target\release\mdcap.exe') -join ',') '300' 'only a key that is new and names this exact resident'
    Assert-Equal @(Select-ProductNewIconKeys @('100', '200', '300') $after 'D:\repo\target\release\mdcap.exe').Count 0 'a key that was there before is never removed'
}

& {
    # The settings row's registry journal, over an in-memory registry. Nothing here reads or
    # writes HKCU.
    function New-Value([uint32]$Kind, [string]$Bytes) { [pscustomobject]@{ Present = $true; Kind = $Kind; Bytes = $Bytes } }
    $absent = [pscustomobject]@{ Present = $false; Kind = [uint32]0; Bytes = '' }
    $resident = 'D:\batch\release\mdcap.exe'
    $ours = New-BatchRegistryText ('"' + $resident + '"')
    $installed = New-BatchRegistryText '"C:\Program Files\mdcap\mdcap.exe"'
    $one = New-Value 4 'AQAAAA=='
    $zero = New-Value 4 'AAAAAA=='
    Assert-Equal (Get-BatchRegistryText (Get-BatchTakeoverHotkeys $absent)) 'SR' 'an absent DisabledHotkeys becomes SR'
    Assert-Equal (Get-BatchRegistryText (Get-BatchTakeoverHotkeys (New-BatchRegistryText 'XS'))) 'XSR' 'letters already disabled are kept'
    Assert-Equal (Test-BatchRegistryValueEqual $absent ([pscustomobject]@{ Present = $false; Kind = 7; Bytes = 'x' })) $true 'absence has no type or bytes'
    Assert-Equal (Test-BatchRegistryValueEqual $one $zero) $false 'bytes are compared exactly'

    function New-Fixture($Run, $Hotkeys, $Print) {
        $fixture = [pscustomobject]@{
            Live = @($Run, $Hotkeys, $Print); Writes = [Collections.Generic.List[string]]::new()
            Saved = $null; Saves = 0; FailWrite = -1; FailSaveAt = 0; Entry = $null
            Read = $null; Write = $null; Save = $null
        }
        $fixture.Read = { param($index) $fixture.Live[$index] }.GetNewClosure()
        $fixture.Write = {
            param($index, $value)
            if ($fixture.FailWrite -eq $index) { throw 'access denied' }
            $fixture.Writes.Add("$index")
            $fixture.Live[$index] = $value
        }.GetNewClosure()
        # The journal on "disk" is what the last successful save serialised.
        $fixture.Save = {
            $fixture.Saves++
            if ($fixture.FailSaveAt -and $fixture.Saves -ge $fixture.FailSaveAt) { throw 'killed before the journal was flushed' }
            $fixture.Saved = $fixture.Entry | ConvertTo-Json -Depth 8
        }.GetNewClosure()
        $fixture.Entry = New-BatchSettingsRegistryJournal $fixture.Read
        & $fixture.Save
        $fixture
    }
    function Restart-Fixture($Fixture) {
        # A new process: only the flushed journal survives.
        $Fixture.Entry = $Fixture.Saved | ConvertFrom-Json
        $Fixture.Writes.Clear()
        $Fixture.FailSaveAt = 0
        $Fixture.FailWrite = -1
    }
    function Invoke-Replay($Fixture) {
        @(Restore-BatchSettingsRegistryValues $Fixture.Entry $Fixture.Read $Fixture.Write $Fixture.Save | ForEach-Object { $_ })
    }

    # 1. Killed right after the row deleted the Run entry. The user then changes the two
    # values the row never reached. The replay restores Run and nothing else.
    $f = New-Fixture $installed $absent $one
    Add-BatchSettingsRegistryIntent $f.Entry 0 @($absent) $f.Save
    $f.Live[0] = $absent
    $f.Live[1] = New-BatchRegistryText 'X'
    $f.Live[2] = $zero
    Restart-Fixture $f
    $problems = @(Invoke-Replay $f)
    Assert-Equal $problems.Count 0 'untouched values are not conflicts'
    Assert-Equal ($f.Writes -join ',') '0' 'only the Run entry is written'
    Assert-Equal (Test-BatchRegistryValueEqual $f.Live[0] $installed) $true 'the Run entry is back'
    Assert-Equal (Get-BatchRegistryText $f.Live[1]) 'X' 'a value the row never reached keeps the newer setting'
    Assert-Equal (Test-BatchRegistryValueEqual $f.Live[2] $zero) $true 'and so does the other'
    Assert-Equal (($f.Entry.Values | ForEach-Object Outcome) -join ',') 'restored,never touched,never touched' 'each value says how it was settled'
    Assert-Equal $f.Entry.Done $true 'the entry is done'

    # An intent was journalled but the write never happened: the value is left alone.
    $f = New-Fixture $absent $absent $one
    Add-BatchSettingsRegistryIntent $f.Entry 2 @($zero) $f.Save
    Restart-Fixture $f
    Assert-Equal @(Invoke-Replay $f).Count 0 'an unexecuted intent is no problem'
    Assert-Equal $f.Writes.Count 0 'an unexecuted intent writes nothing'
    Assert-Equal $f.Entry.Values[2].Outcome 'already original' 'the value already holds its original'

    # 2. The user changed a value the row had written. It is kept and reported; the others
    # are restored. A second replay neither writes nor reports.
    $f = New-Fixture $absent (New-BatchRegistryText 'X') $one
    Add-BatchSettingsRegistryIntent $f.Entry 0 @($absent, $ours) $f.Save
    Add-BatchSettingsRegistryIntent $f.Entry 1 @(Get-BatchTakeoverHotkeys $f.Entry.Values[1].Original) $f.Save
    Add-BatchSettingsRegistryIntent $f.Entry 2 @($zero) $f.Save
    $f.Live[0] = $ours
    $f.Live[1] = New-BatchRegistryText 'XSRQ'
    $f.Live[2] = $zero
    Restart-Fixture $f
    $problems = @(Invoke-Replay $f)
    Assert-Equal $problems.Count 1 'one conflict is reported'
    Assert-Equal ($problems[0] -like 'Explorer\Advanced\DisabledHotkeys was changed outside the batch and was kept*') $true 'the report names the value'
    Assert-Equal ($f.Writes -join ',') '0,2' 'the other two are restored'
    Assert-Equal (Get-BatchRegistryText $f.Live[1]) 'XSRQ' 'the changed value is preserved'
    Assert-Equal $f.Live[0].Present $false 'the Run entry the row created is removed'
    Assert-Equal (Test-BatchRegistryValueEqual $f.Live[2] $one) $true 'Print Screen is back'
    Restart-Fixture $f
    Assert-Equal @(Invoke-Replay $f).Count 0 'a settled conflict is not raised again'
    Assert-Equal $f.Writes.Count 0 'and is never written'

    # 3. A complete replay, then a later cleanup step fails and -Restore runs again. The user
    # has meanwhile set a value to exactly what the row once wrote: zero writes all the same.
    $f = New-Fixture $installed $absent $one
    Add-BatchSettingsRegistryIntent $f.Entry 0 @($absent) $f.Save
    Add-BatchSettingsRegistryIntent $f.Entry 1 @(Get-BatchTakeoverHotkeys $absent) $f.Save
    Add-BatchSettingsRegistryIntent $f.Entry 2 @($zero) $f.Save
    $f.Live = @($absent, (New-BatchRegistryText 'SR'), $zero)
    Restart-Fixture $f
    Assert-Equal @(Invoke-Replay $f).Count 0 'the first replay restores everything'
    Assert-Equal ($f.Writes -join ',') '0,1,2' 'all three were the row''s'
    Restart-Fixture $f
    $f.Live[2] = $zero
    Assert-Equal @(Invoke-Replay $f).Count 0 'the second replay has nothing to report'
    Assert-Equal $f.Writes.Count 0 'the second replay performs zero writes'
    Assert-Equal (Test-BatchRegistryValueEqual $f.Live[2] $zero) $true 'a later choice equal to what the row wrote survives'

    # 4. Killed between a restoring write and its durable mark. The replay finds the
    # original in place and only marks it.
    $f = New-Fixture $absent $absent $one
    Add-BatchSettingsRegistryIntent $f.Entry 2 @($zero) $f.Save
    $f.Live[2] = $zero
    Restart-Fixture $f
    $f.FailSaveAt = $f.Saves + 3
    $problems = @(Invoke-Replay $f)
    Assert-Equal $problems[0] 'Keyboard\PrintScreenKeyForSnippingEnabled: killed before the journal was flushed' 'the mark was lost'
    Assert-Equal ($f.Writes -join ',') '2' 'the value itself was restored'
    Restart-Fixture $f
    Assert-Equal ($f.Entry.Values[2].Restored) $false 'the flushed journal does not claim it'
    Assert-Equal @(Invoke-Replay $f).Count 0 'the replay settles it'
    Assert-Equal $f.Writes.Count 0 'without writing again'
    Assert-Equal $f.Entry.Values[2].Outcome 'already original' 'because the original is in place'
    Assert-Equal $f.Entry.Done $true 'and the entry is done'

    # A write that fails leaves the value pending for the next replay; the rest goes on.
    $f = New-Fixture $installed $absent $one
    Add-BatchSettingsRegistryIntent $f.Entry 0 @($absent) $f.Save
    Add-BatchSettingsRegistryIntent $f.Entry 2 @($zero) $f.Save
    $f.Live[0] = $absent
    $f.Live[2] = $zero
    $f.FailWrite = 0
    $problems = @(Invoke-Replay $f)
    Assert-Equal ($problems -join '') 'Run\mdcap: access denied' 'a failed write is reported'
    Assert-Equal ($f.Writes -join ',') '2' 'the next value is still restored'
    Assert-Equal $f.Entry.Done $false 'the entry stays open'
    Restart-Fixture $f
    Assert-Equal @(Invoke-Replay $f).Count 0 'the retry succeeds'
    Assert-Equal ($f.Writes -join ',') '0' 'and writes only what was left'

    # The Run entry's sequence: the row deletes it, mdcap turns start at sign-in on, then off.
    # Only the latest write's result is the run's. Afterwards the user turns it on with the
    # same build: that value is kept and reported, not reverted.
    function Invoke-RunSequence($Fixture, [int]$Steps) {
        $writes = @(@($absent), @($ours), @($absent))
        for ($step = 0; $step -lt $Steps; $step++) {
            Add-BatchSettingsRegistryIntent $Fixture.Entry 0 $writes[$step] $Fixture.Save
            $Fixture.Live[0] = $writes[$step][0]
            Complete-BatchSettingsRegistryWrite $Fixture.Entry 0 $Fixture.Live[0] $Fixture.Save
        }
    }
    $f = New-Fixture $installed $absent $one
    Invoke-RunSequence $f 3
    $f.Live[0] = $ours
    Restart-Fixture $f
    $problems = @(Invoke-Replay $f)
    Assert-Equal $problems.Count 1 'an earlier result of the run, set again later, is a conflict'
    Assert-Equal ($problems[0] -like 'Run\mdcap was changed outside the batch and was kept*') $true 'the report names the Run entry'
    Assert-Equal $f.Writes.Count 0 'and nothing is written'
    Assert-Equal (Test-BatchRegistryValueEqual $f.Live[0] $ours) $true 'the user''s value stays'

    # The same sequence with the live value as the last write left it: restored.
    $f = New-Fixture $installed $absent $one
    Invoke-RunSequence $f 3
    Restart-Fixture $f
    Assert-Equal @(Invoke-Replay $f).Count 0 'what the last write left is restored'
    Assert-Equal (Test-BatchRegistryValueEqual $f.Live[0] $installed) $true 'to the original'

    # Killed after the last intent, before mdcap turned start at sign-in off: the value the
    # previous write left is still the run's.
    $f = New-Fixture $installed $absent $one
    Invoke-RunSequence $f 2
    Add-BatchSettingsRegistryIntent $f.Entry 0 @($absent) $f.Save
    Restart-Fixture $f
    Assert-Equal @(Invoke-Replay $f).Count 0 'a write that never happened leaves the previous result the run''s'
    Assert-Equal ($f.Writes -join ',') '0' 'so it is restored'
    Assert-Equal (Test-BatchRegistryValueEqual $f.Live[0] $installed) $true 'to the original'

    # Killed before turning start at sign-in on: the deleted entry is the run's.
    $f = New-Fixture $installed $absent $one
    Invoke-RunSequence $f 1
    Add-BatchSettingsRegistryIntent $f.Entry 0 @($ours) $f.Save
    Restart-Fixture $f
    Assert-Equal @(Invoke-Replay $f).Count 0 'the delete before an unexecuted write is restored'
    Assert-Equal (Test-BatchRegistryValueEqual $f.Live[0] $installed) $true 'the Run entry is back'

    # A new intent while the previous write was not completed is refused, before any flush.
    $f = New-Fixture $installed $absent $one
    Add-BatchSettingsRegistryIntent $f.Entry 0 @($absent) $f.Save
    $saves = $f.Saves
    $refused = try { Add-BatchSettingsRegistryIntent $f.Entry 0 @($ours) $f.Save; $false } catch { $true }
    Assert-Equal $refused $true 'an uncompleted write blocks the next intent'
    Assert-Equal $f.Saves $saves 'and nothing is flushed'

    # A journal of the previous version lists every value the run ever wrote: it is closed
    # with a report and no write.
    $f = New-Fixture $installed $absent $one
    $f.Entry.Version = 2
    $f.Entry.Values[0].Expected = @($absent, $ours)
    $f.Live[0] = $ours
    $problems = @(Invoke-Replay $f)
    Assert-Equal ($problems[0] -like '*predates per-value write sequences*') $true 'the previous journal version is reported'
    Assert-Equal $f.Writes.Count 0 'and nothing is written from it'

    # An entry of the earlier shape (saved values only) proves nothing about what the run
    # wrote: it is closed with a report and no write.
    $f = New-Fixture $absent $absent $one
    $f.Entry = [pscustomobject]@{ Done = $false; Values = @($installed, $absent, $one) }
    $problems = @(Invoke-Replay $f)
    Assert-Equal ($problems.Count) 1 'the earlier journal shape is reported'
    Assert-Equal $f.Writes.Count 0 'and nothing is written from it'
    Assert-Equal $f.Entry.Done $true 'once'

    # The row journals before it acts, and the run-wide restore flushes each mark.
    $row = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'live-batch-r26.ps1') -Raw
    $body = $row.Substring($row.IndexOf('function Invoke-SettingsRegistryAcceptance'))
    Assert-Equal ($body.IndexOf('Add-BatchSettingsRegistryIntent $entry 0 @($absent)') -lt $body.IndexOf('[LiveBatchRegistry]::Write(0')) $true 'the Run delete is journalled first'
    Assert-Equal ($body.IndexOf('Add-BatchSettingsRegistryIntent $entry 2') -lt $body.IndexOf("@('--takeover')")) $true 'the takeover is journalled first'
    $restore = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'live-batch-restore.ps1') -Raw
    Assert-Equal ($restore.Contains('Restore-BatchSettingsRegistry $settingsRegistry.Value { Write-BatchJournal $directory $state }')) $true '-Restore flushes each mark to the run journal'
}

"Live batch unit checks passed in PowerShell $($PSVersionTable.PSVersion)."
