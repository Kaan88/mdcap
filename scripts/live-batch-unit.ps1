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

    $click = @(Get-ProductClickInputs 100 200 @(0, 0, 1920, 1080) 1)
    Assert-Equal (($click | ForEach-Object Kind) -join ',') 'move,wait,button,wait,button' 'a click is move, press, release'
    Assert-Equal "$($click[2].Button)$($click[2].Up) $($click[4].Button)$($click[4].Up)" '1False 1True' 'right button down then up'

    $region = Get-ProductRegion @(1920, 1080)
    Assert-Equal "$($region.From -join ',') $($region.To -join ',')" '480,270 1440,810' 'the middle half of the primary display'
    $small = $false
    try { [void](Get-ProductRegion @(600, 400)) } catch { $small = $true }
    Assert-Equal $small $true 'a display too small for a take is refused'
    $drag = @(Get-ProductDragInputs $region.From $region.To @(0, 0, 1920, 1080) 4)
    $buttons = @($drag | Where-Object Kind -eq 'button')
    Assert-Equal "$($buttons.Count) $($buttons[0].Up) $($buttons[1].Up)" '2 False True' 'one press and one release'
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
$productJournal = Join-Path $scratch 'product-journal.txt'
try {
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $imagePaths.Image))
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
    foreach ($file in @($imagePaths.Image, $journal, $productJournal, (Join-Path $fakeRun 'vhd-cleanup.log'))) {
        [IO.File]::Delete($file)
    }
    foreach ($directory in @((Split-Path -Parent $imagePaths.Image), (Join-Path $fakeRun 'r26'), $fakeRun, $scratch)) {
        if ([IO.Directory]::Exists($directory)) { [IO.Directory]::Delete($directory, $false) }
    }
}

$manual = @(Get-BatchStagePlan @('regression', 'r26') $inventory @('*repeated-open'))
Assert-Equal $manual.Count 1 'Manual evidence does not enter the ignored Rust test runner'
Assert-Equal $manual[0].Phase 'r26' 'Only selects the main window hand check'

"Live batch unit checks passed in PowerShell $($PSVersionTable.PSVersion)."
