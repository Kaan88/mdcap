function Get-BatchTool([string]$Name) {
    $command = Get-Command "$Name.exe" -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    foreach ($dir in $bundlePaths) {
        $path = Join-Path $dir "$Name.exe"
        if (Test-Path -LiteralPath $path -PathType Leaf) { return $path }
    }
}

function Get-OptionalBatchRegistryValue([string]$Path, [string]$Name) {
    $key = Get-ItemProperty -LiteralPath $Path -ErrorAction SilentlyContinue
    if ($null -ne $key) {
        $property = $key.PSObject.Properties[$Name]
        if ($null -ne $property) { return $property.Value }
    }
}

function Get-BatchEndpointName([string]$Id) {
    $guid = ($Id -split '\.')[-1]
    $path = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\$guid\Properties"
    $name = Get-OptionalBatchRegistryValue $path '{a45c254e-df1c-4efd-8020-67d146a850e0},2'
    if ($name) { return $name }
    return $Id
}

function Get-BatchCargoLayout {
    $cargoExe = (Get-Command cargo.exe -ErrorAction Stop | Select-Object -First 1).Source
    $command = New-Object Diagnostics.ProcessStartInfo
    $command.FileName = $cargoExe
    $command.Arguments = 'metadata --format-version 1 --locked --offline --no-deps'
    $command.WorkingDirectory = $repo
    $command.UseShellExecute = $false
    $command.CreateNoWindow = $true
    $command.RedirectStandardOutput = $true
    $command.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($command)
    try {
        $output = $process.StandardOutput.ReadToEndAsync()
        $errors = $process.StandardError.ReadToEndAsync()
        if (!$process.WaitForExit(30000)) {
            $process.Kill()
            throw 'cargo metadata timed out'
        }
        if ($process.ExitCode -ne 0) { throw ('cargo metadata failed. ' + $errors.GetAwaiter().GetResult()) }
        $metadata = $output.GetAwaiter().GetResult() | ConvertFrom-Json
        $target = [IO.Path]::GetFullPath($metadata.target_directory)
        $intermediate = if ($metadata.PSObject.Properties['build_directory'] -and $metadata.build_directory) {
            [IO.Path]::GetFullPath($metadata.build_directory)
        } else { $target }
        [pscustomobject]@{ Target = $target; Intermediate = $intermediate }
    } finally { $process.Dispose() }
}

function Assert-BatchDisk([string]$Path, [string]$Purpose) {
    $root = [IO.Path]::GetPathRoot($Path)
    if ($root -notmatch '^[a-zA-Z]:\\$' -or ($OnAcOnly -and $root -eq 'E:\')) {
        throw "$Purpose must be on an available, permitted local drive. Found $Path"
    }
    $drive = [IO.DriveInfo]::new($root)
    if (!$drive.IsReady -or $drive.AvailableFreeSpace -lt 15GB) {
        throw "$Purpose requires 15 GiB free on $root"
    }
}

function Get-BatchMdcapProcesses {
    Get-Process -Name 'mdcap', 'mdcap-app', 'mdcap-fake-app' -ErrorAction SilentlyContinue |
        Select-Object ProcessName, Id, SessionId
}

function Get-BatchLockSettings {
    $policy = 'HKCU:\Software\Policies\Microsoft\Windows\Control Panel\Desktop'
    $desktop = 'HKCU:\Control Panel\Desktop'
    $result = [ordered]@{}
    foreach ($name in 'ScreenSaveActive', 'ScreenSaverIsSecure', 'ScreenSaveTimeOut') {
        $value = Get-OptionalBatchRegistryValue $policy $name
        if ($null -eq $value) {
            $value = Get-OptionalBatchRegistryValue $desktop $name
        }
        $result[$name] = $value
    }
    $result.InactivityTimeoutSecs = Get-OptionalBatchRegistryValue (
        'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
    ) 'InactivityTimeoutSecs'
    [pscustomobject]$result
}

function Get-LiveBatchPreflight {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $interactive = [LiveBatchDesktop]::InteractiveSession($session)
    $inputDesktop = [LiveBatchDesktop]::InputDesktop()
    $drivePath = if ($Out) { [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($Out)) } else { [IO.Path]::GetPathRoot($env:LOCALAPPDATA) }
    $drive = [IO.DriveInfo]::new($drivePath)
    [pscustomobject]@{
        Machine = $env:COMPUTERNAME
        User = $identity.Name
        Hardware = $hardware
        Session = $session
        Interactive = $interactive
        InputDesktop = $inputDesktop
        Unlocked = $interactive -and ($inputDesktop -eq 'Default')
        Administrator = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        ACLine = [LiveBatchDesktop]::ACLine()
        LockSettings = Get-BatchLockSettings
        MdcapProcesses = @(Get-BatchMdcapProcesses)
        CargoLayout = $(try { Get-BatchCargoLayout } catch { $_.Exception.Message })
        Displays = $(try { @([LiveBatchDesktop]::Displays()) } catch { $_.Exception.Message })
        GPU = $(try {
            @(Get-CimInstance Win32_VideoController -ErrorAction Stop | Select-Object Name, DriverVersion)
        } catch { $_.Exception.Message })
        RenderEndpoints = $(try { @([LiveBatchAudio]::Endpoints() | ForEach-Object {
            [pscustomobject]@{ Id = $_; Name = Get-BatchEndpointName $_ }
        }) } catch { $_.Exception.Message })
        DefaultRender = $(try { @([LiveBatchAudio]::Defaults()) } catch { $_.Exception.Message })
        FFmpeg = Get-BatchTool 'ffmpeg'
        FFprobe = Get-BatchTool 'ffprobe'
        Rust = $(if (Get-Command rustc.exe -ErrorAction SilentlyContinue) { @(& rustc.exe --version --verbose) })
        Cargo = $(if (Get-Command cargo.exe -ErrorAction SilentlyContinue) { @(& cargo.exe --version) })
        BuildDrive = [IO.Path]::GetPathRoot($repo)
        BuildFreeBytes = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($repo)).AvailableFreeSpace
        OutputDrive = $drive.Name
        OutputFreeBytes = $drive.AvailableFreeSpace
    }
}

function Get-BatchCpuLoad {
    try {
        (Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'" -OperationTimeoutSec 5 -ErrorAction Stop).PercentProcessorTime
    } catch { 'unavailable' }
}

function Add-BatchRow($Stage, $Item, $Status, $Reason, $Seconds, $Load = '', $LogDir = '', $EstimatedMinutes = '') {
    $rows.Add([pscustomobject][ordered]@{
        Machine = $env:COMPUTERNAME; Hardware = $hardware; Commit = $SourceCommit
        Phase = $Stage; Item = $Item; Status = $Status; Seconds = [Math]::Round($Seconds, 2)
        EstimatedMinutes = $EstimatedMinutes; HostCpuPctBefore = $Load; Reason = $Reason; Logs = $LogDir
    })
}

function Set-StageOutcome($Status, $Message) {
    $script:stageStatus = $Status
    $script:stageReason = $Message
}

function Get-BatchReviewReason([string[]]$Log) {
    foreach ($line in $Log) {
        # At the start of a line, or right after the name the test harness prints first
        # when it runs its tests one at a time.
        if ($line -cmatch '^(?:test \S+ \.\.\. )?REVIEW: (.*)$') { $Matches[1] }
    }
}

# What a stage that ran to its end is reported as, given the stdout of its commands. A
# stage that passed and printed `REVIEW: ` lines is REVIEW with those lines, never a plain
# PASS. This holds for every stage, the exact tests of the regression phase included: a
# codec row whose take fell back says so here. SKIPPED, FAIL and ERROR are left alone.
function Get-BatchStageOutcome([string]$Status, [string]$Reason, [string[]]$Log) {
    $reviews = @(if ($Status -in 'PASS', 'REVIEW') { Get-BatchReviewReason $Log })
    if (!$reviews.Count) { return [pscustomobject]@{ Status = $Status; Reason = $Reason } }
    [pscustomobject]@{ Status = 'REVIEW'; Reason = ((@($Reason) + $reviews | Where-Object { $_ }) -join '; ') }
}

function Get-VerifiedVirtualRenderEndpoint([string]$EndpointId) {
    if ($EndpointId -notmatch '^\{0\.0\.0\.00000000\}\.\{[0-9a-f-]{36}\}$') { return }
    $node = "SWD\MMDEVAPI\$EndpointId"
    for ($depth = 0; $node -and $depth -lt 8; $depth++) {
        $hardware = Get-PnpDeviceProperty -InstanceId $node -KeyName 'DEVPKEY_Device_HardwareIds' -ErrorAction SilentlyContinue
        if ($hardware -and @($hardware.Data) -contains 'VBAudioVACWDM') {
            return [pscustomobject]@{ Endpoint = $EndpointId; PnpDevice = $node; HardwareId = 'VBAudioVACWDM' }
        }
        $parent = Get-PnpDeviceProperty -InstanceId $node -KeyName 'DEVPKEY_Device_Parent' -ErrorAction SilentlyContinue
        $node = if ($parent) { [string]$parent.Data }
    }
}

function Invoke-BatchStage($Stage, $Item, [double]$Estimated, [scriptblock]$Action, [switch]$Timing, [switch]$Prerequisite) {
    if (!$Prerequisite -and !(Test-BatchStageSelected $Stage $Item $Only)) { return }
    $itemPath = Join-Path $run (Join-Path $Stage $Item)
    [IO.Directory]::CreateDirectory($itemPath) | Out-Null
    $relative = "$Stage/$Item"
    $load = if ($Timing) { Get-BatchCpuLoad } else { '' }
    $timer = [Diagnostics.Stopwatch]::StartNew()
    Set-StageOutcome PASS ''
    $script:commandIndex = 0
    Write-Host "[$Stage] $Item"
    try {
        if ($Stage -ne 'build' -and [LiveBatchDesktop]::InputDesktop() -ne 'Default') {
            throw 'The interactive desktop is locked or inaccessible.'
        }
        & $Action
        $log = @(Get-ChildItem -LiteralPath $itemPath -Filter 'command-*.stdout.log' -File |
            ForEach-Object { Get-Content -LiteralPath $_.FullName })
        $outcome = Get-BatchStageOutcome $script:stageStatus $script:stageReason $log
        Set-StageOutcome $outcome.Status $outcome.Reason
    } catch {
        $status = if ($_.Exception.Data['BatchStatus'] -eq 'ERROR') { 'ERROR' } else { 'FAIL' }
        $mode = $_.Exception.Data['BatchMode']
        $message = if ($mode) { "$mode; $($_.Exception.Message)" } else { $_.Exception.Message }
        Set-StageOutcome $status $message
        [IO.File]::WriteAllText((Join-Path $itemPath 'exception.txt'), ($_ | Out-String))
    } finally {
        $timer.Stop()
        Add-BatchRow $Stage $Item $script:stageStatus $script:stageReason $timer.Elapsed.TotalSeconds $load $relative $Estimated
        Write-Host "[$Stage] $Item $script:stageStatus $script:stageReason"
    }
    return $script:stageStatus -eq 'PASS'
}

function Start-BatchCommand {
    param([string]$Exe, [string[]]$Arguments, [switch]$Cargo, [switch]$Gui)
    $script:commandIndex++
    $prefix = Join-Path $itemPath ('command-{0:d2}' -f $script:commandIndex)
    $spec = "$prefix.json"
    if ($Cargo -and (@($Arguments | Where-Object { $_ -notmatch '^[\w.:-]+$' }).Count)) {
        throw 'Unexpected character in a Cargo argument'
    }
    [pscustomobject]@{
        Executable = $Exe; Arguments = $Arguments; Directory = $repo; Cargo = [bool]$Cargo; Gui = [bool]$Gui
        CargoStderr = "$prefix.stderr.log"
        Temp = $runTemp
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $spec -Encoding UTF8
    $job = [LiveBatchJob]::new()
    $process = $null
    try {
        $worker = Join-Path $PSScriptRoot 'live-batch-child.ps1'
        $shell = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
        $stderr = if ($Cargo) { "$prefix.worker-error.log" } else { "$prefix.stderr.log" }
        $process = Start-Process -FilePath $shell -ArgumentList (
            '-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{0}" -Spec "{1}"' -f $worker, $spec
        ) -WindowStyle Hidden -PassThru -RedirectStandardOutput "$prefix.stdout.log" -RedirectStandardError $stderr
        $job.Add($process.Handle)
        [IO.File]::WriteAllText("$spec.go", '')
        [pscustomobject]@{ Job = $job; Process = $process; Prefix = $prefix; Spec = $spec }
    } catch {
        if ($process -and !$process.HasExited) { $process.Kill() }
        $job.Dispose()
        throw
    }
}

function Stop-BatchCommand($Command) {
    $Command.Job.Dispose()
    [void]$Command.Process.WaitForExit(5000)
    $Command.Process.Dispose()
}

function Invoke-BatchCommand {
    param([string]$Exe, [string[]]$Arguments, [switch]$Cargo, [int]$TimeoutSeconds = 180)
    $command = Start-BatchCommand $Exe $Arguments -Cargo:$Cargo
    $script:lastCommandStdout = "$($command.Prefix).stdout.log"
    $script:lastCommandStderr = "$($command.Prefix).stderr.log"
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
        while (!$command.Process.WaitForExit(200)) {
            if ([DateTime]::UtcNow -ge $deadline) { throw "Timed out after $TimeoutSeconds s. See $($command.Prefix).*" }
        }
        if ($command.Process.ExitCode -ne 0) {
            throw "Exit $($command.Process.ExitCode). See $($command.Prefix).*"
        }
    } finally { Stop-BatchCommand $command }
}

function Assert-BatchExactTest([string]$Log, [string]$TestName) {
    $started = [regex]::Match($Log, '(?m)^running (\d+) tests?[ \t]*\r?$')
    if (!$started.Success -or $started.Groups[1].Value -ne '1') {
        $errorText = if ($started.Success) { "Harness selected $($started.Groups[1].Value) tests." } else { 'The test harness did not start.' }
        $exception = [InvalidOperationException]::new("$errorText Expected exactly one ignored test named $TestName. See the command logs.")
        $exception.Data['BatchStatus'] = 'ERROR'
        throw $exception
    }
}

function Invoke-BatchExactTest([string[]]$Arguments, [string]$TestName, [int]$TimeoutSeconds) {
    $script:lastCommandStdout = $null
    $commandError = $null
    try { Invoke-BatchCommand $cargo ($Arguments + @('--', '--ignored', '--exact', $TestName, '--nocapture')) -Cargo -TimeoutSeconds $TimeoutSeconds }
    catch { $commandError = $_ }
    $log = if ($script:lastCommandStdout -and (Test-Path -LiteralPath $script:lastCommandStdout -PathType Leaf)) {
        Get-Content -LiteralPath $script:lastCommandStdout -Raw
    } else { '' }
    Assert-BatchExactTest $log $TestName
    if ($commandError) { throw $commandError }
    if ($log -notmatch 'test result: ok\. 1 passed; 0 failed; 0 ignored') {
        $exception = [InvalidOperationException]::new("Cargo did not report one passing exact test named $TestName. See the command logs.")
        $exception.Data['BatchStatus'] = 'ERROR'
        throw $exception
    }
}

function Invoke-BatchTest($Test, [string]$Stage) {
    if ($null -eq $Test) {
        Add-BatchRow $Stage 'missing-test-entry' FAIL 'The expected test was not found in the inventory.' 0
        return
    }
    $repeats = @(1..([int]$Test.Repeat) | Where-Object {
        Test-BatchStageSelected $Stage (Get-BatchTestStageName $Test $_) $Only
    })
    if (!$repeats.Count) { return }
    if ($Test.Scope -eq 'hdr' -and !$DesignHardware) {
        foreach ($repeat in $repeats) {
            Add-BatchRow $Stage (Get-BatchTestStageName $Test $repeat) SKIPPED 'this PC only (requires the reference HDR desktop)' 0
        }
        return
    }
    if ($Test.Scope -eq 'laptop' -and (!$OnAcOnly -or $DesignHardware)) {
        foreach ($repeat in $repeats) {
            Add-BatchRow $Stage (Get-BatchTestStageName $Test $repeat) SKIPPED 'laptop interactive desktop only' 0
        }
        return
    }
    try {
        $tools = @($Test.Tools -split ' ' | Where-Object { $_ -and !(Get-BatchTool $_) })
        $endpoints = if ([int]$Test.Endpoints -gt 0) { @([LiveBatchAudio]::Endpoints()).Count } else { 0 }
        $reason = if ($tools.Count) { 'Missing ' + ($tools -join ', ') }
        elseif ($endpoints -lt [int]$Test.Endpoints) { "$($Test.Endpoints) active render endpoint(s) required; found $endpoints" }
        $r17 = $Test.Test -match '::live_r17_'
        $endpoint = $null
        $verified = $null
        if (!$reason -and $r17 -and $R17Endpoint) {
            $default = [LiveBatchAudio]::Defaults()[0]
            $endpoint = [LiveBatchAudio]::Endpoints() | Where-Object {
                $_ -ne $default -and (Get-BatchEndpointName $_) -eq $R17Endpoint
            } | Select-Object -First 1
            if (!$endpoint) { $reason = "Requested alternate render endpoint '$R17Endpoint' is unavailable or already the console default." }
            elseif (!$default -or (Get-BatchEndpointName $default) -ne 'Speakers') { $reason = "R17 laptop pair requires Speakers as the console default." }
            else {
                $verified = Get-VerifiedVirtualRenderEndpoint $endpoint
                if (!$verified) { $reason = "Alternate endpoint '$R17Endpoint' ($endpoint) did not resolve to the VB-CABLE hardware ID." }
            }
        }
    } catch {
        Add-BatchRow $Stage "$($Test.Crate)-$($Test.Test)-setup" FAIL $_.Exception.Message 0
        return
    }
    foreach ($repeat in $repeats) {
        $item = Get-BatchTestStageName $Test $repeat
        if ($reason) {
            Add-BatchRow $Stage $item SKIPPED $reason 0
            continue
        }
        [void](Invoke-BatchStage $Stage $item 0.5 {
            $argsList = @('test') + $cargoFlags + @('-p', $Test.Crate) + ($Test.Target -split ' ')
            if ($r17 -or $Test.Test -eq 'audio::live_m3_application_sound_continues_across_a_default_render_change') {
                if ($journalState.AudioSwitch) { throw 'An earlier audio switch still needs recovery.' }
                $journalState.AudioSwitch = Join-Path $itemPath 'render-switch.txt'
                Write-BatchJournal $run $journalState
                $previous = $env:MDCAP_R17_RENDER_ID
                $previousJournal = $env:MDCAP_RENDER_SWITCH_JOURNAL
                try {
                    $env:MDCAP_R17_RENDER_ID = if ($verified) { $verified.Endpoint }
                    $env:MDCAP_RENDER_SWITCH_JOURNAL = $journalState.AudioSwitch
                    if ($verified) {
                        $verified | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $itemPath 'r17-endpoint.json') -Encoding UTF8
                    }
                    Invoke-BatchExactTest $argsList $Test.Test 600
                } finally {
                    $env:MDCAP_R17_RENDER_ID = $previous
                    $env:MDCAP_RENDER_SWITCH_JOURNAL = $previousJournal
                    $audioSwitch = Read-BatchAudioSwitch $run $journalState.AudioSwitch
                    if ($audioSwitch) { [LiveBatchAudio]::RestoreConsoleIf($audioSwitch.Original, $audioSwitch.Replacement) }
                    $journalState.AudioSwitch = $null
                    Write-BatchJournal $run $journalState
                }
            } else {
                Invoke-BatchExactTest $argsList $Test.Test 600
            }
            $log = Get-Content -LiteralPath $script:lastCommandStdout -Raw
            $stderr = if (Test-Path -LiteralPath $script:lastCommandStderr) {
                Get-Content -LiteralPath $script:lastCommandStderr -Raw
            }
            $reportedSkip = [regex]::Match("$log`n$stderr", '(?m)^SKIP(?:PED)?[: ]+([^\r\n]+)')
            if ($reportedSkip.Success) { Set-StageOutcome SKIPPED $reportedSkip.Groups[1].Value }
        } -Timing)
    }
}

function Invoke-Evidence([string]$Mode, [int]$Seconds) {
    $env:MDCAP_R26_STAGE = $Mode
    $env:MDCAP_R26_OUT = $itemPath
    if ($DesignHardware) { $env:MDCAP_R26_DESIGN_HARDWARE = '1' }
    try {
        Invoke-BatchExactTest (@('test') + $cargoFlags + @('-p', 'mdcap-app', '--test', 'recorder_video')) 'r26::evidence' $Seconds
        $log = Get-Content -LiteralPath $script:lastCommandStdout -Raw
        $marker = [regex]::Match($log, '(?m)^R26_RESULT=(SKIPPED|REVIEW) ([^\r\n]+)')
        if ($marker.Success) { Set-StageOutcome $marker.Groups[1].Value $marker.Groups[2].Value }
        $modeEvidence = [regex]::Match($log, '(?m)^R26_MODE=([^\r\n]+)')
        if ($modeEvidence.Success) {
            $reason = @($modeEvidence.Groups[1].Value, $script:stageReason) | Where-Object { $_ }
            Set-StageOutcome $script:stageStatus ($reason -join '; ')
        }
    } catch {
        if ($script:lastCommandStdout -and (Test-Path -LiteralPath $script:lastCommandStdout -PathType Leaf)) {
            $observedMode = [regex]::Match((Get-Content -LiteralPath $script:lastCommandStdout -Raw), '(?m)^R26_MODE=([^\r\n]+)')
            if ($observedMode.Success) { $_.Exception.Data['BatchMode'] = $observedMode.Groups[1].Value }
        }
        throw
    } finally {
        Remove-Item Env:MDCAP_R26_STAGE, Env:MDCAP_R26_OUT, Env:MDCAP_R26_DESIGN_HARDWARE -ErrorAction SilentlyContinue
    }
}

function Invoke-ControlScreens {
    $env:MDCAP_R26_OUT = $itemPath
    try {
        Invoke-BatchExactTest (@('test') + $cargoFlags + @('-p', 'mdcap-app', '--bin', 'mdcap-app')) 'record::ui::live_batch::screenshots' 120
        $images = @(Get-ChildItem -LiteralPath $itemPath -Filter '*.png' -File)
        if ($images.Count -ne 4) { throw 'Expected four bar and pill PNGs in the evidence folder.' }
        $images.Name -join ", " | Set-Content -LiteralPath (Join-Path $itemPath 'images.txt') -Encoding UTF8
    } finally {
        Remove-Item Env:MDCAP_R26_OUT -ErrorAction SilentlyContinue
    }
}

function Write-BatchSummary {
    $report = [System.Collections.Generic.List[string]]::new()
    $report.Add('# mdcap live batch')
    $report.Add('')
    $report.Add("Machine **$env:COMPUTERNAME** / $hardware / commit $SourceCommit")
    $report.Add('')
    $report.Add('| Phase | Stage | Status | Seconds | Host CPU % before | Details | Logs |')
    $report.Add('|---|---|---|---:|---:|---|---|')
    foreach ($row in $rows) {
        $details = ($row.Reason -replace '\|', '/' -replace '[\r\n]+', ' ')
        $link = if ($row.Logs) { "[$($row.Item)]($($row.Logs)/)" } else { '' }
        $report.Add("| $($row.Phase) | $($row.Item) | $($row.Status) | $($row.Seconds) | $($row.HostCpuPctBefore) | $details | $link |")
    }
    $report.Add('')
    $report.Add('PASS is an automated assertion. ERROR is a batch or harness error. SKIPPED records a prerequisite or hook. REVIEW requires a hand-check or additional evidence. See docs/live-batch.md.')
    [IO.File]::WriteAllLines((Join-Path $run 'summary.md'), $report)
    $csv = @($rows | ConvertTo-Csv -NoTypeInformation)
    [IO.File]::WriteAllLines((Join-Path $run 'summary.csv'), $csv)
}

. (Join-Path $PSScriptRoot 'live-batch-r26.ps1')
. (Join-Path $PSScriptRoot 'live-batch-gpu-held.ps1')
. (Join-Path $PSScriptRoot 'live-batch-restore.ps1')
