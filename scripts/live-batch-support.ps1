function Get-BatchTool([string]$Name) {
    $command = Get-Command "$Name.exe" -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    foreach ($dir in $bundlePaths) {
        $path = Join-Path $dir "$Name.exe"
        if (Test-Path -LiteralPath $path -PathType Leaf) { return $path }
    }
}

function Get-BatchEndpointName([string]$Id) {
    $guid = ($Id -split '\.')[-1]
    $path = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\$guid\Properties"
    try {
        Get-ItemPropertyValue -LiteralPath $path -Name '{a45c254e-df1c-4efd-8020-67d146a850e0},2' -ErrorAction Stop
    } catch { $Id }
}

function Get-BatchPowerSetting([string]$Scheme, [string]$Group, [string]$Setting) {
    $settingIds = @{
        VIDEOIDLE = '3c0bc021-c8a8-4e07-a973-6b14cbcb2b7e'
        STANDBYIDLE = '29f6c1db-86da-48c5-9fdb-f2b67b1f44da'
        LIDACTION = '5ca83367-6e45-459f-a27b-476b1d01c936'
    }
    $lines = @(& powercfg.exe /qh $Scheme $Group)
    if ($LASTEXITCODE -ne 0) { throw "powercfg query failed for $Setting" }
    $section = [System.Collections.Generic.List[string]]::new()
    $found = $false
    foreach ($line in $lines) {
        if ($line -match '[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}') {
            if ($found) { break }
            $found = $Matches[0] -eq $settingIds[$Setting]
        } elseif ($found) {
            $section.Add($line)
        }
    }
    # The two final hexadecimal indices are AC and DC in that order, including
    # when the preceding English labels are localized.
    $indices = [regex]::Matches(($section -join "`n"), '0x([0-9a-f]{8})\s*$', 'IgnoreCase, Multiline')
    if ($indices.Count -lt 2) { throw "Could not read AC/DC indices for $Setting" }
    [pscustomobject]@{
        AC = [Convert]::ToUInt32($indices[$indices.Count - 2].Groups[1].Value, 16)
        DC = [Convert]::ToUInt32($indices[$indices.Count - 1].Groups[1].Value, 16)
    }
}

function Get-BatchPowerState {
    $active = @(& powercfg.exe /getactivescheme)
    $id = [regex]::Match(($active -join ' '), '[0-9a-fA-F-]{36}').Value
    if ($LASTEXITCODE -ne 0 -or !$id) { throw 'Cannot read active power scheme' }
    [pscustomobject]@{
        Scheme = $id
        Name = $active -join ' '
        Display = Get-BatchPowerSetting $id SUB_VIDEO VIDEOIDLE
        Sleep = Get-BatchPowerSetting $id SUB_SLEEP STANDBYIDLE
        Lid = $(try { Get-BatchPowerSetting $id SUB_BUTTONS LIDACTION } catch { $_.Exception.Message })
    }
}

function Set-BatchPowerState($State, [switch]$Never) {
    $display = if ($Never) { 0 } else { $State.Display.AC }
    $sleep = if ($Never) { 0 } else { $State.Sleep.AC }
    $errors = [System.Collections.Generic.List[string]]::new()
    foreach ($setting in @(
        @('SUB_VIDEO', 'VIDEOIDLE', $display),
        @('SUB_SLEEP', 'STANDBYIDLE', $sleep)
    )) {
        & powercfg.exe /setacvalueindex $State.Scheme @setting | Out-Null
        if ($LASTEXITCODE -ne 0) { $errors.Add("powercfg failed for $($setting[1])") }
    }
    # Reapply the original plan to make the revised indices effective on the active plan.
    & powercfg.exe /setactive $State.Scheme | Out-Null
    if ($LASTEXITCODE -ne 0) { $errors.Add('powercfg failed to apply the original scheme') }
    $actual = Get-BatchPowerState
    if ($actual.Scheme -ne $State.Scheme -or $actual.Display.AC -ne $display -or $actual.Sleep.AC -ne $sleep) {
        $errors.Add('The read-back scheme or AC settings differ from the requested values')
    }
    if ($errors.Count) { throw ($errors -join '; ') }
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
        Power = $(try { Get-BatchPowerState } catch { $_.Exception.Message })
        Displays = $(try { @([LiveBatchDesktop]::Displays()) } catch { $_.Exception.Message })
        GPU = $(try {
            @(Get-CimInstance Win32_VideoController -ErrorAction Stop | Select-Object Name, DriverVersion)
        } catch { $_.Exception.Message })
        RenderEndpoints = @([LiveBatchAudio]::Endpoints() | ForEach-Object {
            [pscustomobject]@{ Id = $_; Name = Get-BatchEndpointName $_ }
        })
        DefaultRender = @([LiveBatchAudio]::Defaults())
        FFmpeg = Get-BatchTool 'ffmpeg'
        FFprobe = Get-BatchTool 'ffprobe'
        Rust = if (Get-Command rustc.exe -ErrorAction SilentlyContinue) { @(& rustc.exe --version --verbose) }
        Cargo = if (Get-Command cargo.exe -ErrorAction SilentlyContinue) { @(& cargo.exe --version) }
        BuildDrive = [IO.Path]::GetPathRoot($repo)
        BuildFreeBytes = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($repo)).AvailableFreeSpace
        OutputDrive = $drive.Name
        OutputFreeBytes = $drive.AvailableFreeSpace
        AllowPowerChange = [bool]$AllowPowerChange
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

function Invoke-BatchStage($Stage, $Item, [double]$Estimated, [scriptblock]$Action, [switch]$Timing) {
    $itemPath = Join-Path $run (Join-Path $Stage $Item)
    [IO.Directory]::CreateDirectory($itemPath) | Out-Null
    $relative = "$Stage/$Item"
    $load = if ($Timing) { Get-BatchCpuLoad } else { '' }
    $timer = [Diagnostics.Stopwatch]::StartNew()
    Set-StageOutcome PASS ''
    $script:commandIndex = 0
    Write-Host "[$Stage] $Item"
    try {
        & $Action
    } catch {
        Set-StageOutcome FAIL $_.Exception.Message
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
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
        while (!$command.Process.WaitForExit(200)) {
            if ([DateTime]::UtcNow -ge $deadline) { throw "Timed out after $TimeoutSeconds s. See $($command.Prefix).*" }
        }
        if ($command.Process.ExitCode -ne 0) {
            throw "Exit $($command.Process.ExitCode). See $($command.Prefix).*"
        }
        $script:lastCommandStdout = "$($command.Prefix).stdout.log"
        $script:lastCommandStderr = "$($command.Prefix).stderr.log"
    } finally { Stop-BatchCommand $command }
}

function Invoke-BatchTest($Test, [string]$Stage) {
    $tools = @($Test.Tools -split ' ' | Where-Object { $_ -and !(Get-BatchTool $_) })
    $endpoints = if ([int]$Test.Endpoints -gt 0) { @([LiveBatchAudio]::Endpoints()).Count } else { 0 }
    $reason = if ($tools.Count) { 'Missing ' + ($tools -join ', ') }
    elseif ($endpoints -lt [int]$Test.Endpoints) { "$($Test.Endpoints) active render endpoint(s) required; found $endpoints" }
    if ($Test.Scope -eq 'hdr' -and !$DesignHardware) { $reason = 'this PC only (requires the reference HDR desktop)' }
    $r17 = $Test.Test -match '::live_r17_'
    $endpoint = $null
    if (!$reason -and $r17 -and $R17Endpoint) {
        $default = [LiveBatchAudio]::Defaults()[0]
        $endpoint = [LiveBatchAudio]::Endpoints() | Where-Object {
            $_ -ne $default -and (Get-BatchEndpointName $_) -eq $R17Endpoint
        } | Select-Object -First 1
        if (!$endpoint) { $reason = "Requested alternate render endpoint '$R17Endpoint' is unavailable or already the console default." }
        elseif (!$default -or (Get-BatchEndpointName $default) -ne 'Speakers') { $reason = "R17 laptop pair requires Speakers as the console default." }
    }
    for ($repeat = 1; $repeat -le [int]$Test.Repeat; $repeat++) {
        $item = $Test.Crate + '-' + ($Test.Test -replace '::', '-') + "-$repeat"
        if ($reason) {
            Add-BatchRow $Stage $item SKIPPED $reason 0
            continue
        }
        [void](Invoke-BatchStage $Stage $item 0.5 {
            $argsList = @('test') + $cargoFlags + @('-p', $Test.Crate) + ($Test.Target -split ' ') +
                @('--', '--ignored', '--exact', $Test.Test, '--nocapture')
            if ($r17) {
                $defaults = [LiveBatchAudio]::Defaults()
                $previous = $env:MDCAP_R17_RENDER_ID
                try {
                    $env:MDCAP_R17_RENDER_ID = $endpoint
                    Invoke-BatchCommand $cargo $argsList -Cargo -TimeoutSeconds 600
                } finally {
                    $env:MDCAP_R17_RENDER_ID = $previous
                    [LiveBatchAudio]::Restore($defaults)
                }
            } else {
                Invoke-BatchCommand $cargo $argsList -Cargo -TimeoutSeconds 600
            }
            $log = Get-Content -LiteralPath $script:lastCommandStdout -Raw
            if ($log -notmatch ('(?m)^test ' + [regex]::Escape($Test.Test) + ' \.\.\. ok\s*$')) {
                # Nocapture can put output between the test name and its trailing "ok".
                if ($log -notmatch '(?m)^running 1 test\s*$' -or $log -notmatch 'test result: ok\. 1 passed; 0 failed; 0 ignored') {
                    throw 'Cargo did not report one passing exact test.'
                }
            }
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
        Invoke-BatchCommand $cargo (@('test') + $cargoFlags + @('-p', 'mdcap-app', '--test', 'recorder_video',
            '--', '--ignored', '--exact', 'r26::evidence', '--nocapture')) -Cargo -TimeoutSeconds $Seconds
        $log = Get-Content -LiteralPath $script:lastCommandStdout -Raw
        if ($log -notmatch 'test result: ok\. 1 passed; 0 failed; 0 ignored') {
            throw 'Cargo did not report one passing exact R26 evidence test.'
        }
        $marker = [regex]::Match($log, '(?m)^R26_RESULT=(SKIPPED|REVIEW) ([^\r\n]+)')
        if ($marker.Success) { Set-StageOutcome $marker.Groups[1].Value $marker.Groups[2].Value }
    } finally {
        Remove-Item Env:MDCAP_R26_STAGE, Env:MDCAP_R26_OUT, Env:MDCAP_R26_DESIGN_HARDWARE -ErrorAction SilentlyContinue
    }
}

function Invoke-ControlScreens {
    $env:MDCAP_R26_OUT = $itemPath
    try {
        Invoke-BatchCommand $cargo (@('test') + $cargoFlags + @('-p', 'mdcap-app', '--bin', 'mdcap-app',
            '--', '--ignored', '--exact', 'record::ui::live_batch::screenshots', '--nocapture')) -Cargo -TimeoutSeconds 120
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
    $report.Add('PASS is an automated assertion. SKIPPED records a prerequisite or hook. REVIEW requires a hand-check or additional evidence. See docs/live-batch.md.')
    [IO.File]::WriteAllLines((Join-Path $run 'summary.md'), $report)
    $csv = @($rows | ConvertTo-Csv -NoTypeInformation)
    [IO.File]::WriteAllLines((Join-Path $run 'summary.csv'), $csv)
}

. (Join-Path $PSScriptRoot 'live-batch-r26.ps1')
. (Join-Path $PSScriptRoot 'live-batch-gpu-held.ps1')
