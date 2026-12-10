[CmdletBinding()]
param(
    [string]$Commit = 'HEAD',
    [ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9.-]*$')][string]$ComputerName = '192.168.1.161',
    [ValidatePattern('^[a-zA-Z0-9_.-]+$')][string]$SshUser = 'kaank',
    [ValidatePattern('^[a-zA-Z0-9_.-]+\\[a-zA-Z0-9_.-]+$')][string]$RunAs = 'desktop-k1f333g\kaank',
    [ValidatePattern('^C:\\[a-zA-Z0-9_.-]+(\\[a-zA-Z0-9_.-]+)*$')][string]$RemoteRoot = 'C:\Users\kaank\mdcap-batch',
    [string]$Out = (Join-Path $env:LOCALAPPDATA 'mdcap\live-batch-remote'),
    [ValidateSet('regression', 'r26', 'gpu-held', 'r19c')][string[]]$Phase,
    [ValidateSet('regression', 'r26', 'gpu-held', 'r19c')][string[]]$Skip,
    [ValidateNotNullOrEmpty()][string[]]$Only,
    [ValidatePattern('^\d{8}-\d{6}-[a-f0-9]{8}$')][string]$Resume,
    [ValidatePattern('^\d{8}-\d{6}-[a-f0-9]{8}$')][string]$Restore,
    [switch]$Clean,
    [ValidateRange(1,365)][int]$OlderThanDays = 7,
    [ValidateRange(1, 245)][int]$TimeoutMinutes = 240,
    [switch]$DryRun
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ($RemoteRoot -match '(?:^|\\)\.\.?(?:\\|$)') { throw 'RemoteRoot must be a dedicated C: directory.' }
if (@(@($Resume, $Restore, $Clean) | Where-Object { $_ }).Count -gt 1) {
    throw 'Choose one of -Resume, -Restore, or -Clean.'
}
if ($DryRun) {
    "Remote $SshUser@$ComputerName, interactive user $RunAs, root $RemoteRoot"
    if ($Resume -or $Restore -or $Clean) { & (Join-Path $PSScriptRoot 'live-batch-parse.ps1') }
    if ($Resume) { "Resume polling request $Resume at $RemoteRoot and retrieve its logs archive."; return }
    if ($Restore) { "Delete the request task, restore request $Restore, and retrieve recovery logs."; return }
    if ($Clean) { "Remove expired batch runs and obsolete source deployments older than $OlderThanDays days."; return }
    "Archive $Commit, vendor locked dependencies, reuse C:\ source and Cargo target, and launch an on-demand interactive task."
    'Poll once per minute and retrieve a logs-only archive. Connection loss leaves the task running for -Resume.'
    $plan = @{ DryRun = $true; Offline = $true; OnAcOnly = $true }
    if ($Phase) { $plan.Phase = $Phase }
    if ($Skip) { $plan.Skip = $Skip }
    if ($Only) { $plan.Only = $Only }
    & (Join-Path $PSScriptRoot 'live-batch.ps1') @plan
    return
}

. (Join-Path $PSScriptRoot 'live-batch-poll.ps1')

function Get-WindowsOpenSshExecutable([string]$Name) {
    $inbox = Join-Path $env:SystemRoot "System32\OpenSSH\$Name.exe"
    if (Test-Path -LiteralPath $inbox -PathType Leaf) { return $inbox }
    return (Get-Command "$Name.exe" -CommandType Application -ErrorAction Stop).Source
}

$ssh = Get-WindowsOpenSshExecutable 'ssh'
$scp = Get-WindowsOpenSshExecutable 'scp'
$sshOptions = @('-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes', '-o', 'ConnectTimeout=10',
    '-o', 'ConnectionAttempts=1', '-o', 'ServerAliveInterval=15', '-o', 'ServerAliveCountMax=2')
$peer = "$SshUser@$ComputerName"
$id = if ($Resume) { $Resume } elseif ($Restore) { $Restore } else {
    '{0:yyyyMMdd-HHmmss}-{1}' -f [DateTime]::Now, [guid]::NewGuid().ToString('N').Substring(0, 8)
}
$control = "$RemoteRoot\runs\request-$id"
$remoteTar = "$control\source.tar.gz"
$localOutput = [IO.Path]::GetFullPath($Out)
$destination = Join-Path $localOutput "$ComputerName-$id"
[IO.Directory]::CreateDirectory($destination) | Out-Null
$sshLog = Join-Path $destination 'launcher-local.log'
$data = [ordered]@{
    Control = $control; Source = "$RemoteRoot\src"; Runs = "$RemoteRoot\runs"
    RunAs = $RunAs; Phases = @($Phase | Where-Object { $_ }); Skipped = @($Skip | Where-Object { $_ })
    Only = @($Only | Where-Object { $_ })
    Commit = ''; Endpoint = 'CABLE Input'; Clean = [bool]$Clean
}

function Format-RequestCommand([string]$Mode) {
    $parts = @('&', "'$($PSCommandPath.Replace("'", "''"))'", "-$Mode", "'$id'", '-ComputerName', "'$ComputerName'",
        '-SshUser', "'$SshUser'", '-RemoteRoot', "'$RemoteRoot'", '-Out', "'$($localOutput.Replace("'", "''"))'",
        '-TimeoutMinutes', $TimeoutMinutes)
    return ($parts -join ' ')
}

function Stop-ForConnectionLoss([string]$Message) {
    $failure = [IO.IOException]::new($Message)
    $failure.Data['LiveBatchSshUnavailable'] = $true
    throw $failure
}

function Test-ConnectionLoss([Exception]$Failure) {
    while ($Failure) {
        if ($Failure.Data.Contains('LiveBatchSshUnavailable')) { return $true }
        $Failure = $Failure.InnerException
    }
    return $false
}

function Write-ConnectionLog([string]$Message) {
    [IO.File]::AppendAllText($sshLog, ([DateTime]::UtcNow.ToString('o') + " $Message" + [Environment]::NewLine))
}

function ConvertTo-NativeArgument([string]$Argument) {
    # Inverse of the Windows C runtime argument splitting used by OpenSSH.
    return '"' + ($Argument -replace '(\\+)$', '$1$1' -replace '(\\*)"', '$1$1\"') + '"'
}

function Invoke-Ssh([string]$Command, [switch]$StartupPoll) {
    $launch = [Diagnostics.ProcessStartInfo]::new($ssh)
    $launch.Arguments = ((@('-n') + $sshOptions + @($peer, $Command)) | ForEach-Object { ConvertTo-NativeArgument $_ }) -join ' '
    $launch.UseShellExecute = $false
    $launch.CreateNoWindow = $true
    $launch.RedirectStandardOutput = $true
    $launch.RedirectStandardError = $true
    try { $process = [Diagnostics.Process]::Start($launch) }
    catch { Stop-ForConnectionLoss "SSH could not start. $($_.Exception.Message)" }
    try {
        try {
            $outRead = $process.StandardOutput.ReadToEndAsync()
            $errRead = $process.StandardError.ReadToEndAsync()
            if (!$process.WaitForExit(1200000)) {
                throw 'SSH command timed out.'
            }
            $output = $outRead.GetAwaiter().GetResult()
            $detail = $errRead.GetAwaiter().GetResult().Trim()
        } catch {
            Stop-ForConnectionLoss $_.Exception.Message
        }
        if ($detail) { Write-ConnectionLog $detail }
        if ($process.ExitCode -ne 0) {
            Write-ConnectionLog "SSH exit $($process.ExitCode) $output"
            # cmd can race the creation of started.lock and exit with a sharing
            # violation. Wait for the usual deadline rather than losing observation.
            if ($StartupPoll -and $process.ExitCode -eq 32) { return 'STARTING' }
            $message = "SSH exit $($process.ExitCode) for $id. $detail $output"
            if ($process.ExitCode -eq 255) { Stop-ForConnectionLoss $message }
            throw $message
        }
        return $output.TrimEnd()
    } finally {
        if (!$process.HasExited) { $process.Kill() }
        $process.Dispose()
    }
}

function Invoke-Remote([string]$Body) {
    $remoteCode = '$ErrorActionPreference = ''Stop''; try {' +
        [Environment]::NewLine + $Body + [Environment]::NewLine + '} catch { [Console]::Error.WriteLine($_); exit 1 }'
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($remoteCode))
    if ($encoded.Length -gt 7400) { throw 'SSH payload exceeds the cmd command length.' }
    # cmd expands SystemRoot on the laptop, independently of this PC's environment.
    Invoke-Ssh ('"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {0}' -f $encoded)
}

function Invoke-HostAction([string]$Action) {
    Invoke-Remote "& '$control\host.ps1' -Root '$RemoteRoot' -Request '$id' -Action '$Action' -OlderThanDays $OlderThanDays"
}

function Test-RemotePendingJournal {
    $body = @"
`$pointer = '$control\run-path.txt'
if ([IO.File]::Exists(`$pointer)) {
    `$run = [IO.Path]::GetFullPath([IO.File]::ReadAllText(`$pointer).Trim())
    if ((Split-Path -Parent `$run) -ne '$RemoteRoot\runs' -or (Split-Path -Leaf `$run) -notmatch '^\d{8}-\d{6}-\d{3}-\d+$') {
        throw 'Run pointer is outside the requested root.'
    }
    if ([IO.File]::Exists((Join-Path `$run 'restore.json'))) { 'PENDING'; return }
}
'CLEAR'
"@
    return (Invoke-Remote $body) -eq 'PENDING'
}

function Get-ScpPath([string]$Path) { "${peer}:$($Path.Replace('\', '/'))" }

function Invoke-Scp([string[]]$Arguments) {
    $old = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        $lines = @(& $scp @sshOptions @Arguments 2>&1)
        $code = $LASTEXITCODE
        if ($lines.Count) { Write-ConnectionLog ($lines -join "`n") }
        if ($code -ne 0) { throw "scp exited with code $code. See $sshLog" }
    } finally { $ErrorActionPreference = $old }
}

function Invoke-RemoteCleanup([string]$Action) {
    for ($tryNumber = 1; $tryNumber -le 3; $tryNumber++) {
        try { Invoke-HostAction $Action | Out-Null; return }
        catch {
            if ($tryNumber -eq 3 -or (Test-ConnectionLoss $_.Exception)) { throw }
            Start-Sleep -Seconds 2
        }
    }
}

function Wait-Request([string]$Kind, [int]$Minutes) {
    $started = "$control\${Kind}started.lock"
    $done = "$control\${Kind}complete.txt"
    $startDeadline = [DateTime]::UtcNow.AddMinutes(2)
    $endDeadline = [DateTime]::UtcNow.AddMinutes($Minutes)
    $observedStart = $false
    do {
        # The default SSH shell is cmd. The PID check detects a killed task
        # without waiting for the scheduler's overall execution deadline.
        $reply = Invoke-Ssh ('if exist {0} (echo DONE&type {0}) else (if exist {1} (echo STARTED&type {1}&echo.&for /f %p in ({1}) do @"%SystemRoot%\System32\tasklist.exe" /FI "PID eq %p" /FO CSV /NH) else (echo STARTING))' -f $done, $started) -StartupPoll:(!$observedStart)
        $poll = ConvertFrom-BatchPoll $reply
        switch ($poll.State) {
            Done { return [pscustomobject]@{ ExitCode = $poll.ExitCode; Failure = $null } }
            Running { $observedStart = $true }
            Exited {
                # Recheck the marker if the worker exited between the two observations.
                $result = Invoke-Ssh "if exist $done (echo DONE&type $done) else (echo KILLED)"
                $end = ConvertFrom-BatchPoll $result
                if ($end.State -eq 'Done') { return [pscustomobject]@{ ExitCode = $end.ExitCode; Failure = $null } }
                if ($result -ne 'KILLED') { throw "Could not confirm the ${Kind}task exit." }
                return [pscustomobject]@{ ExitCode = 1; Failure = "The ${Kind}task process exited without a completion marker." }
            }
            Starting {
                if ($observedStart) { throw "The ${Kind}task start marker disappeared after startup." }
                if ([DateTime]::UtcNow -ge $startDeadline) {
                    return [pscustomobject]@{ ExitCode = 1; Failure = "The ${Kind}task did not write its start marker within two minutes." }
                }
            }
            default { throw "Unrecognized ${Kind}task poll reply. $reply" }
        }
        $remaining = [Math]::Ceiling(($endDeadline - [DateTime]::UtcNow).TotalSeconds)
        if ($remaining -gt 0) { Start-Sleep -Seconds ([Math]::Min(60, $remaining)) }
    } while ([DateTime]::UtcNow -lt $endDeadline)
    throw "The ${Kind}task did not finish within $Minutes minutes."
}

function Publish-Request {
    $payload = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($data | ConvertTo-Json -Compress)))
    $body = @"
`$ErrorActionPreference = 'Stop'
`$d = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('$payload')) | ConvertFrom-Json
`$part = `$d.Control
while (`$part) {
    `$item = Get-Item -LiteralPath `$part -Force -ErrorAction SilentlyContinue
    if (`$item -and (`$item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unsafe request path: `$part" }
    `$part = [IO.Path]::GetDirectoryName(`$part)
}
if ([IO.Directory]::Exists(`$d.Control)) { throw 'Request directory already exists.' }
[void][IO.Directory]::CreateDirectory(`$d.Control)
`$d | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path `$d.Control 'config.json') -Encoding UTF8
if (`$d.Clean) { [IO.File]::WriteAllText((Join-Path `$d.Control 'clean.request'), '') }
"@
    Invoke-Remote $body | Out-Null
    Invoke-Scp @((Join-Path $PSScriptRoot 'live-batch-remote-host.ps1'), (Get-ScpPath "$control\host.ps1"))
}

function Send-Source {
    # Git Bash puts GNU tar first on PATH. It interprets C: as a remote archive host.
    $tarExe = Join-Path $env:SystemRoot 'System32\tar.exe'
    $temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    $stage = Join-Path $temp "mdcap-live-batch-$id"
    $source = Join-Path $stage 'src'
    [IO.Directory]::CreateDirectory($source) | Out-Null
    try {
        $archive = Join-Path $stage 'git.tar'
        $bundle = Join-Path $stage 'source.tar.gz'
        & git.exe -C $repo archive --format=tar "--output=$archive" $data.Commit
        if ($LASTEXITCODE -ne 0) { throw 'git archive failed.' }
        & $tarExe -xf $archive -C $source
        if ($LASTEXITCODE -ne 0) { throw 'Source archive extraction failed.' }
        $config = Join-Path $source '.cargo\config.toml'
        if (Test-Path -LiteralPath (Join-Path $source '.cargo')) { throw 'Archived source has its own .cargo directory; reconcile it with the vendor configuration.' }
        foreach ($required in 'live-batch-task.ps1', 'live-batch-restore.ps1', 'live-batch-parse.ps1') {
            if (!(Test-Path -LiteralPath (Join-Path $source "scripts\$required") -PathType Leaf)) {
                throw 'The selected commit predates the reviewed live-batch task and recovery protocol.'
            }
        }
        if ($Only -and !(Test-Path -LiteralPath (Join-Path $source 'scripts\live-batch-stages.ps1') -PathType Leaf)) {
            throw 'The selected commit does not support -Only.'
        }
        $cargoExe = (Get-Command cargo.exe -ErrorAction Stop).Source
        $vendorLog = Join-Path $stage 'vendor.stderr.log'
        $cmd = [Diagnostics.ProcessStartInfo]::new((Join-Path $env:SystemRoot 'System32\cmd.exe'))
        $cmd.UseShellExecute = $false
        $cmd.CreateNoWindow = $true
        $cmd.RedirectStandardOutput = $true
        $cmd.WorkingDirectory = $source
        $cmd.EnvironmentVariables['MDCAP_BATCH_CARGO_EXE'] = $cargoExe
        $cmd.EnvironmentVariables['MDCAP_BATCH_CARGO_LOG'] = $vendorLog
        $cmd.Arguments = '/d /v:off /s /c "("%MDCAP_BATCH_CARGO_EXE%" vendor --locked --versioned-dirs vendor 2>"%MDCAP_BATCH_CARGO_LOG%") 2>&1"'
        $vendor = [Diagnostics.Process]::Start($cmd)
        try {
            $replaceConfig = $vendor.StandardOutput.ReadToEnd()
            $vendor.WaitForExit()
            if ($vendor.ExitCode -ne 0) {
                if (Test-Path -LiteralPath $vendorLog) { Get-Content -LiteralPath $vendorLog -Tail 20 | Write-Host }
                throw 'cargo vendor failed. Check access to the pinned private dependency on this PC.'
            }
        } finally {
            $vendor.Dispose()
        }
        if ($replaceConfig -notmatch '(?m)^\[source\.vendored-sources\]\s*$') {
            throw 'Cargo did not print source-replacement configuration.'
        }
        [IO.Directory]::CreateDirectory((Split-Path -Parent $config)) | Out-Null
        [IO.File]::WriteAllText($config, $replaceConfig)
        & $tarExe -czf $bundle -C $source .
        if ($LASTEXITCODE -ne 0) { throw 'Vendored archive compression failed.' }
        Invoke-Scp @($bundle, (Get-ScpPath $remoteTar))
    } finally {
        $absolute = [IO.Path]::GetFullPath($stage)
        if ((Split-Path -Parent $absolute).TrimEnd('\') -ne $temp.TrimEnd('\') -or
            (Split-Path -Leaf $absolute) -ne "mdcap-live-batch-$id" -or
            ((Get-Item -LiteralPath $absolute -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'Unexpected temporary staging path; retained it.'
        }
        Remove-Item -LiteralPath $absolute -Recurse -Force
    }
}

$known = $false
$claimed = $false
$couldHaveTask = [bool]($Resume -or $Restore)
$finalizeTask = $false
$leavePending = $false
$needRestore = $false
$code = 1
$failure = $null
try {
    $resumeKind = ''
    if ($Resume -or $Restore) {
        $requestState = Invoke-HostAction Check
        $known = $true
        if ($Resume -and $requestState -eq 'RESTORE') { $resumeKind = 'restore-' }
    } else {
        if (!$Clean) {
            if ($Commit -notmatch '^[a-zA-Z0-9][a-zA-Z0-9_/.-]*$') { throw 'Commit must be a ref or object ID.' }
            $data.Commit = [string](& git.exe -C $repo rev-parse --verify "$Commit^{commit}")
            if ($LASTEXITCODE -ne 0 -or $data.Commit -notmatch '^[a-f0-9]{40}$') { throw "Cannot resolve $Commit." }
        }
        Publish-Request
        $known = $true
        $claimed = $true
        Invoke-HostAction Claim | Out-Null
    }
    if ($Clean) {
        Invoke-HostAction Clean | Write-Host
        $code = 0
    } elseif ($Restore) {
        # The operator explicitly requested recovery, including stopping this task.
        $finalizeTask = $true
        $needRestore = $true
    } else {
        if (!$Resume) {
            Send-Source
            Invoke-HostAction Deploy | Write-Host
            $couldHaveTask = $true
            try { Invoke-HostAction Start | Write-Host }
            catch {
                if (!(Test-ConnectionLoss $_.Exception)) { $finalizeTask = $true }
                throw
            }
        }
        Write-Host "Polling $peer request $id at $RemoteRoot."
        $result = Wait-Request $resumeKind $TimeoutMinutes
        $finalizeTask = $true
        $code = $result.ExitCode
        $failure = $result.Failure
        $needRestore = $code -ne 0 -and !$Resume
    }
} catch {
    $failure = $_.Exception.Message
    $leavePending = (Test-ConnectionLoss $_.Exception) -or ($couldHaveTask -and !$finalizeTask)
} finally {
    if ($finalizeTask -and !$leavePending) {
        $observingRecovery = $false
        try {
            Invoke-RemoteCleanup Finish
            if ($needRestore) {
                $answer = Invoke-HostAction Restore
                if ($answer -match '(?m)^RESTORING\s*$') {
                    $observingRecovery = $true
                    $recovery = Wait-Request 'restore-' 10
                    $observingRecovery = $false
                    if ($recovery.ExitCode -ne 0) {
                        throw "Interactive restore failed; see the recovery logs. $($recovery.Failure)"
                    }
                } elseif ($answer -notmatch '(?m)^RESTORED\s*$') { throw 'No restore result was returned.' }
                if ($Restore) { $code = 0 }
            }
        } catch {
            $leavePending = $observingRecovery -or (Test-ConnectionLoss $_.Exception)
            Write-ConnectionLog $_.Exception.Message
            $code = 1
            if (!$leavePending) {
                Write-Warning "Remote cleanup or restore needs attention. Run $(Format-RequestCommand 'Restore'). $($_.Exception.Message)"
            }
        } finally {
            if ($observingRecovery) { $leavePending = $true }
            if (!$leavePending) {
                try { Invoke-RemoteCleanup Finish }
                catch {
                    $leavePending = Test-ConnectionLoss $_.Exception
                    Write-ConnectionLog $_.Exception.Message
                    $code = 1
                    Write-Warning "Task deletion could not be verified. See $sshLog."
                }
            }
        }
    }
    if ($known -and !$leavePending -and (!$couldHaveTask -or $finalizeTask)) {
        try {
            if (!$Clean) {
                if ($Resume -and $code -ne 0 -and (Test-RemotePendingJournal)) {
                    Write-Warning "For pending desktop recovery, run $(Format-RequestCommand 'Restore')"
                }
                Invoke-HostAction Retrieve | Out-Null
                Invoke-Scp @((Get-ScpPath "$control\logs.zip"), $destination)
            }
        } catch {
            $leavePending = Test-ConnectionLoss $_.Exception
            Write-ConnectionLog $_.Exception.Message
            $code = 1
            Write-Warning "Logs could not be retrieved. Run $(Format-RequestCommand 'Resume'). See $sshLog."
        } finally {
            if (!$leavePending -and ($claimed -or $finalizeTask)) {
                try { Invoke-RemoteCleanup Release }
                catch {
                    $leavePending = Test-ConnectionLoss $_.Exception
                    $code = 1
                    Write-Warning "Deployment lease cleanup could not be verified. See $sshLog."
                }
            }
        }
    }
}
if ($leavePending) {
    Write-Warning 'Remote observation stopped. Resume with the command below.'
    Write-Host (Format-RequestCommand 'Resume')
}
if ($failure) {
    Write-Warning $failure
    Write-ConnectionLog $failure
}
Write-Host "Request $id exit $code. Local logs: $destination"
exit $code
