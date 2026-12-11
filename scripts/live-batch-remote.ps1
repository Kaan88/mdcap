[CmdletBinding()]
param(
    [string]$Commit = 'HEAD',
    [ValidatePattern('^[a-zA-Z0-9][a-zA-Z0-9.-]*$')][string]$ComputerName = '192.168.1.161',
    [ValidatePattern('^[a-zA-Z0-9_.-]+$')][string]$SshUser = 'kaank',
    [ValidatePattern('^[a-zA-Z0-9_.-]+\\[a-zA-Z0-9_.-]+$')][string]$RunAs = 'desktop-k1f333g\kaank',
    [ValidatePattern('^C:\\ProgramData\\mdcap-live-batch\\[a-zA-Z0-9][a-zA-Z0-9_-]*$')]
    [string]$RemoteRoot = 'C:\ProgramData\mdcap-live-batch\laptop',
    [string]$Out = (Join-Path $env:LOCALAPPDATA 'mdcap\live-batch-remote'),
    [ValidateSet('regression', 'r26', 'gpu-held', 'r19c', 'product-record')][string[]]$Phase,
    [ValidateSet('regression', 'r26', 'gpu-held', 'r19c', 'product-record')][string[]]$Skip,
    [ValidateNotNullOrEmpty()][string[]]$Only,
    [ValidatePattern('^\d{8}-\d{6}-[a-f0-9]{8}$')][string]$Resume,
    [ValidatePattern('^\d{8}-\d{6}-[a-f0-9]{8}$')][string]$Restore,
    [switch]$Clean,
    [switch]$RetireOldRoot,
    [switch]$PreflightRemote,
    [switch]$ProductRecordProfile,
    [ValidateRange(1,365)][int]$OlderThanDays = 7,
    [ValidateRange(1, 245)][int]$TimeoutMinutes = 240,
    [switch]$DryRun
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ($RemoteRoot -match '(?:^|\\)\.\.?(?:\\|$)') { throw 'RemoteRoot must be a dedicated C: directory.' }
if (@(@($Resume, $Restore, $Clean, $RetireOldRoot, $PreflightRemote) | Where-Object { $_ }).Count -gt 1) {
    throw 'Choose one of -Resume, -Restore, -Clean, -RetireOldRoot, or -PreflightRemote.'
}
if ($DryRun) {
    "Remote $SshUser@$ComputerName, interactive user $RunAs, root $RemoteRoot"
    if ($Resume -or $Restore -or $Clean -or $RetireOldRoot -or $PreflightRemote) { & (Join-Path $PSScriptRoot 'live-batch-parse.ps1') }
    if ($PreflightRemote) {
        "Preflight plan for $Commit. Verify protected root and ACLs, upload and verify the archive, deploy, register the limited task, then remove the task and request. The worker will not start."
        return
    }
    if ($RetireOldRoot) { 'Verify the inactive C:\Users\kaank\mdcap-batch layout, then remove only allowlisted batch files and report what remains.'; return }
    if ($Resume) { "Resume polling request $Resume at $RemoteRoot and retrieve its logs archive."; return }
    if ($Restore) { "Delete the request task, restore request $Restore, and retrieve recovery logs."; return }
    if ($Clean) { "Remove expired batch runs and obsolete source deployments older than $OlderThanDays days."; return }
    "Archive $Commit, vendor locked dependencies, reuse only the same commit's protected source and default Cargo target, and launch a limited interactive task."
    'Poll once per minute and retrieve a logs-only archive. Connection loss leaves the task running for -Resume.'
    $plan = @{ DryRun = $true; Offline = $true; OnAcOnly = $true }
    if ($Phase) { $plan.Phase = $Phase }
    if ($Skip) { $plan.Skip = $Skip }
    if ($Only) { $plan.Only = $Only }
    if ($ProductRecordProfile) { $plan.ProductRecordProfile = $true }
    & (Join-Path $PSScriptRoot 'live-batch.ps1') @plan
    return
}

. (Join-Path $PSScriptRoot 'live-batch-poll.ps1')
. (Join-Path $PSScriptRoot 'live-batch-support.ps1')
$aclSource = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'live-batch-remote-acl.ps1') -Raw
if (!('LiveBatchJob' -as [type])) { Add-Type -Path (Join-Path $PSScriptRoot 'live-batch-native.cs') }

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
$state = "$control\state"
$remoteTar = "$control\source.tar.gz"
$localOutput = [IO.Path]::GetFullPath($Out)
$destination = Join-Path $localOutput "$ComputerName-$id"
[IO.Directory]::CreateDirectory($destination) | Out-Null
$invocation = Join-Path $destination ('launcher-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $invocation | Out-Null
$sshLog = Join-Path $invocation 'launcher-local.log'
$script:commandIndex = 0
$data = [ordered]@{
    Request = $id
    RunAs = $RunAs; Phases = @($Phase | Where-Object { $_ }); Skipped = @($Skip | Where-Object { $_ })
    Only = @($Only | Where-Object { $_ })
    Commit = ''; Endpoint = 'CABLE Input'; Clean = [bool]$Clean; RetireOldRoot = [bool]$RetireOldRoot
    PreflightRemote = [bool]$PreflightRemote
    ProductRecordProfile = [bool]$ProductRecordProfile
}
$hostInputs = [ordered]@{
    'host.ps1' = 'live-batch-remote-host.ps1'
    'host-native.cs' = 'live-batch-native.cs'
    'host-restore.ps1' = 'live-batch-restore.ps1'
    'host-disk.ps1' = 'live-batch-disk.ps1'
    'host-stages.ps1' = 'live-batch-stages.ps1'
    'host-retire.ps1' = 'live-batch-retire.ps1'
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

function Invoke-Ssh([string]$Command) {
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

function Invoke-Remote([string]$Body, [switch]$Acl) {
    if ($Acl) { $Body = $aclSource + [Environment]::NewLine + $Body }
    $remoteCode = '$ErrorActionPreference = ''Stop''; $env:PSModulePath = Join-Path $PSHOME ''Modules''; try {' +
        [Environment]::NewLine + $Body + [Environment]::NewLine + '} catch { [Console]::Error.WriteLine($_); exit 1 }'
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($remoteCode))
    $prefix = ''
    if ($encoded.Length -gt 7400) {
        $buffer = [IO.MemoryStream]::new()
        $gzip = [IO.Compression.GZipStream]::new($buffer, [IO.Compression.CompressionMode]::Compress, $true)
        try {
            $bytes = [Text.Encoding]::UTF8.GetBytes($remoteCode)
            $gzip.Write($bytes, 0, $bytes.Length)
        } finally { $gzip.Dispose() }
        try { $packed = [Convert]::ToBase64String($buffer.ToArray()) } finally { $buffer.Dispose() }
        # Keep the compressed bytes in CMD's transient environment. Encoding
        # that base64 again as UTF-16 would exceed the CMD command-line limit.
        $prefix = 'set "MDCAP_BATCH_SSH_PAYLOAD={0}"&&' -f $packed
        $loader = @'
$m = [IO.MemoryStream]::new([Convert]::FromBase64String($env:MDCAP_BATCH_SSH_PAYLOAD))
$env:MDCAP_BATCH_SSH_PAYLOAD = $null
$z = [IO.Compression.GZipStream]::new($m,[IO.Compression.CompressionMode]::Decompress)
$r = [IO.StreamReader]::new($z)
try { $source = $r.ReadToEnd() } finally { $r.Dispose() }
& ([scriptblock]::Create($source))
'@
        $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($loader))
    }
    # cmd expands SystemRoot on the laptop, independently of this PC's environment.
    $command = $prefix + ('"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {0}' -f $encoded)
    if ($command.Length -gt 7800) { throw 'SSH payload exceeds the cmd command length.' }
    Invoke-Ssh $command
}

function Invoke-HostAction([string]$Action) {
    $retry = if ($Restore) { ' -RetryRecovery' } else { '' }
    Invoke-Remote @"
Assert-RemoteBatchRoot '$RemoteRoot'
foreach (`$path in '$RemoteRoot\runs', '$control', '$control\config.json') { Assert-RemoteProtected `$path }
`$verified = [IO.File]::ReadAllText('$control\config.json') | ConvertFrom-Json
foreach (`$name in 'host.ps1', 'host-native.cs', 'host-restore.ps1', 'host-disk.ps1', 'host-stages.ps1', 'host-retire.ps1') {
    `$file = Join-Path '$control' `$name
    Assert-RemoteProtected `$file
    if ((Get-FileHash -LiteralPath `$file).Hash -cne `$verified.HostHashes.`$name) { throw "Host input failed verification: `$name" }
}
& '$control\host.ps1' -Root '$RemoteRoot' -Request '$id' -Action '$Action' -OlderThanDays $OlderThanDays$retry
"@ -Acl
}

function Test-RemotePendingJournal {
    return (Invoke-HostAction Pending) -eq 'PENDING'
}

function Get-ScpPath([string]$Path) { "${peer}:$($Path.Replace('\', '/'))" }

function Invoke-LauncherProcess([string]$Exe, [string[]]$Arguments, [DateTime]$Deadline, [switch]$Cargo, [string]$Directory = $repo) {
    $seconds = [int][Math]::Floor(($Deadline - [DateTime]::UtcNow).TotalSeconds)
    if ($seconds -lt 1) { throw 'Local packaging/transfer deadline expired.' }
    $repo = $Directory
    $runTemp = [IO.Path]::GetTempPath()
    $itemPath = $invocation
    [IO.Directory]::CreateDirectory($itemPath) | Out-Null
    Invoke-BatchCommand $Exe $Arguments -Cargo:$Cargo -TimeoutSeconds $seconds
    Get-Content -LiteralPath $script:lastCommandStdout -Raw
}

function Invoke-Scp([string[]]$Arguments, [DateTime]$Deadline = ([DateTime]::UtcNow.AddMinutes(5))) {
    Invoke-LauncherProcess $scp ($sshOptions + $Arguments) $Deadline | Out-Null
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
    $action = if ($Kind) { 'PollRestore' } else { 'PollMain' }
    $startDeadline = [DateTime]::UtcNow.AddMinutes(2)
    $endDeadline = [DateTime]::UtcNow.AddMinutes($Minutes)
    $observedStart = $false
    do {
        $reply = Invoke-HostAction $action
        $poll = ConvertFrom-BatchPoll $reply
        switch ($poll.State) {
            Done { return [pscustomobject]@{ ExitCode = $poll.ExitCode; Failure = $null } }
            Running { $observedStart = $true }
            Exited {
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
    $incoming = "$RemoteRoot\runs\.incoming-$id"
    $hashes = [ordered]@{}
    foreach ($name in $hostInputs.Keys) {
        $hashes[$name] = (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot $hostInputs[$name])).Hash
    }
    $data.HostHashes = $hashes
    $payload = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($data | ConvertTo-Json -Compress -Depth 5)))
    Invoke-Remote @"
`$reader = [Security.Principal.NTAccount]::new('$RunAs').Translate([Security.Principal.SecurityIdentifier]).Value
Initialize-RemoteBatchRoot '$RemoteRoot' `$reader
if (![IO.Directory]::Exists('$RemoteRoot\runs')) { New-RemoteProtectedDirectory '$RemoteRoot\runs' `$reader }
Assert-RemoteDirectoryAcl '$RemoteRoot\runs' `$reader
if (Test-Path -LiteralPath '$control') { throw 'Request directory already exists.' }
New-RemoteProtectedDirectory '$incoming' `$reader
New-RemoteProtectedDirectory '$incoming\host-temp' `$reader
`$json = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('$payload'))
Write-RemoteProtectedText '$incoming\config.json' `$json
Write-RemoteProtectedText '$incoming\request.v2' 'request-$id'
"@ -Acl | Out-Null
    $deadline = [DateTime]::UtcNow.AddMinutes(5)
    foreach ($name in $hostInputs.Keys) {
        Invoke-Scp @((Join-Path $PSScriptRoot $hostInputs[$name]), (Get-ScpPath "$incoming\$name")) $deadline
    }
    Invoke-Remote @"
Assert-RemoteBatchRoot '$RemoteRoot'
Assert-RemoteProtected '$RemoteRoot\runs'
Assert-RemoteProtected '$incoming'
`$expected = ([IO.File]::ReadAllText('$incoming\config.json') | ConvertFrom-Json).HostHashes
foreach (`$name in 'host.ps1', 'host-native.cs', 'host-restore.ps1', 'host-disk.ps1', 'host-stages.ps1', 'host-retire.ps1') {
    `$file = Join-Path '$incoming' `$name
    Set-RemoteTrustedOwner `$file
    if ((Get-FileHash -LiteralPath `$file).Hash -cne `$expected.`$name) { throw "Host input failed verification: `$name" }
}
[IO.Directory]::Move('$incoming', '$control')
"@ -Acl | Out-Null
}

function Send-Source {
    $deadline = [DateTime]::UtcNow.AddMinutes(35)
    $tarExe = Join-Path $env:SystemRoot 'System32\tar.exe'
    $git = (Get-Command git.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
    $temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    Assert-PlainBatchPath $temp
    $stage = Join-Path $temp ("mdcap-live-batch-$id-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $stage | Out-Null
    $source = Join-Path $stage 'src'
    try {
        [IO.Directory]::CreateDirectory($source) | Out-Null
        $archive = Join-Path $stage 'git.tar'
        $bundle = Join-Path $stage 'source.tar.gz'
        Invoke-LauncherProcess $git @('-C', $repo, 'archive', '--format=tar', "--output=$archive", $data.Commit) $deadline | Out-Null
        Invoke-LauncherProcess $tarExe @('-xf', $archive, '-C', $source) $deadline | Out-Null
        $config = Join-Path $source '.cargo\config.toml'
        if (Test-Path -LiteralPath (Join-Path $source '.cargo\config')) { throw 'Rename the legacy Cargo config to config.toml before adding the vendor configuration.' }
        $existingConfig = if (Test-Path -LiteralPath $config -PathType Leaf) { [IO.File]::ReadAllText($config) } else { '' }
        if ($existingConfig -match '(?m)^\s*\[\s*source(?:\.|\s*\])') { throw 'Reconcile the archived Cargo source configuration with the vendor configuration.' }
        foreach ($required in 'live-batch-task.ps1', 'live-batch-remote-acl.ps1', 'live-batch-disk.ps1', 'live-batch-retire.ps1') {
            if (!(Test-Path -LiteralPath (Join-Path $source "scripts\$required") -PathType Leaf)) {
                throw 'The selected commit predates the ProgramData deployment protocol.'
            }
        }
        $cargoExe = (Get-Command cargo.exe -ErrorAction Stop | Select-Object -First 1).Source
        $replaceConfig = Invoke-LauncherProcess $cargoExe @('vendor', '--locked', '--versioned-dirs', 'vendor') $deadline -Cargo -Directory $source
        if ($replaceConfig -notmatch '(?m)^\[source\.vendored-sources\]\s*$') { throw 'Cargo did not print source-replacement configuration.' }
        [IO.Directory]::CreateDirectory((Split-Path -Parent $config)) | Out-Null
        [IO.File]::WriteAllText($config, $existingConfig + "`n" + $replaceConfig)
        Invoke-LauncherProcess $tarExe @('-czf', $bundle, '-C', $source, '.') $deadline | Out-Null
        $hash = (Get-FileHash -LiteralPath $bundle).Hash
        Invoke-Scp @($bundle, (Get-ScpPath $remoteTar)) $deadline
        Invoke-Remote @"
Assert-RemoteBatchRoot '$RemoteRoot'
Assert-RemoteProtected '$RemoteRoot\runs'
Assert-RemoteProtected '$control'
Set-RemoteTrustedOwner '$remoteTar'
Write-RemoteProtectedText '$control\archive.sha256' '$hash'
"@ -Acl | Out-Null
    } finally {
        Assert-PlainBatchPath $stage
        [LiveBatchTree]::Remove($stage)
    }
}

$known = $false
$claimed = $false
$couldHaveTask = [bool]($Resume -or $Restore)
$finalizeTask = $false
$cancelMain = $false
$leavePending = $false
$needRestore = $false
$code = 1
$failure = $null
try {
    $resumeKind = ''
    if ($Resume -or $Restore) {
        $requestState = Invoke-HostAction Check
        $known = $true
        if ($requestState -eq 'PREFLIGHT') {
            if ($Restore) { throw 'A preflight request has no desktop state to restore. Use -Resume to remove it.' }
            $PreflightRemote = $true
        }
        if ($Resume -and $requestState -eq 'RESTORE') { $resumeKind = 'restore-' }
    } else {
        if (!$Clean -and !$RetireOldRoot) {
            if ($Commit -notmatch '^[a-zA-Z0-9][a-zA-Z0-9_/.-]*$') { throw 'Commit must be a ref or object ID.' }
            $git = (Get-Command git.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
            $resolved = Invoke-LauncherProcess $git @('-C', $repo, 'rev-parse', '--verify', "$Commit^{commit}") ([DateTime]::UtcNow.AddMinutes(1))
            $data.Commit = ([string]$resolved).Trim()
            if ($data.Commit -notmatch '^[a-f0-9]{40}$') { throw "Cannot resolve $Commit." }
        }
        Publish-Request
        $known = $true
        if (!$RetireOldRoot) {
            $claimed = $true
            Invoke-HostAction Claim | Out-Null
        }
    }
    if ($RetireOldRoot) {
        Invoke-HostAction RetireOldRoot | Write-Host
        $code = 0
    } elseif ($Clean) {
        Invoke-HostAction Clean | Write-Host
        $code = 0
    } elseif ($PreflightRemote) {
        if (!$Resume) {
            Send-Source
            Invoke-HostAction Deploy | Write-Host
            Invoke-HostAction Preflight | Write-Host
        }
        $code = 0
    } elseif ($Restore) {
        # The operator explicitly requested recovery, including stopping this task.
        $finalizeTask = $true
        $cancelMain = $true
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
        $needRestore = $code -ne 0 -and !$resumeKind
        $cancelMain = [bool]($needRestore -and $result.Failure)
    }
} catch {
    $failure = $_.Exception.Message
    $leavePending = (Test-ConnectionLoss $_.Exception) -or ($couldHaveTask -and !$finalizeTask)
} finally {
    if ($PreflightRemote -and $known) {
        try { Invoke-HostAction DiscardPreflight | Write-Host }
        catch {
            Write-ConnectionLog $_.Exception.Message
            $code = 1
            Write-Warning "Could not verify cleanup of preflight request $id. $($_.Exception.Message)"
            Write-Host (Format-RequestCommand 'Resume')
        }
    }
    if ($finalizeTask -and !$leavePending) {
        $observingRecovery = $false
        try {
            if ($cancelMain) { Invoke-RemoteCleanup CancelMain }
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
                Write-Host 'Desktop recovery complete or no desktop journal was pending.'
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
                if (!$leavePending) {
                    try {
                        Invoke-RemoteCleanup StorageCleanup
                        Write-Host 'Storage cleanup complete.'
                    } catch {
                        $leavePending = Test-ConnectionLoss $_.Exception
                        $code = 1
                        Write-Warning "Storage cleanup is pending. $($_.Exception.Message)"
                    }
                }
            }
        }
    }
    if ($known -and !$RetireOldRoot -and !$PreflightRemote -and !$leavePending -and (!$couldHaveTask -or $finalizeTask)) {
        try {
            if (!$Clean) {
                if ($Resume -and $code -ne 0 -and (Test-RemotePendingJournal)) {
                    Write-Warning "For pending desktop recovery, run $(Format-RequestCommand 'Restore')"
                }
                Invoke-HostAction Retrieve | Out-Null
                $download = Join-Path $invocation 'logs.zip'
                Invoke-Scp @((Get-ScpPath "$control\logs.zip"), $download)
                if ((Get-Item -LiteralPath $download).Length -gt 128MB) {
                    throw 'The retrieved archive exceeded 128 MiB.'
                }
                Copy-Item -LiteralPath $download -Destination (Join-Path $destination 'logs.zip') -Force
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
if ($leavePending -and $PreflightRemote) {
    Write-Warning "Connection lost during remote preflight for request $id. No interactive task start was requested."
} elseif ($leavePending -and $RetireOldRoot) {
    Write-Warning 'Retirement result is unknown. Inspect the legacy root before retrying.'
} elseif ($leavePending) {
    Write-Warning 'Remote observation stopped. Resume with the command below.'
    Write-Host (Format-RequestCommand 'Resume')
}
if ($failure) {
    Write-Warning $failure
    Write-ConnectionLog $failure
}
Write-Host "Request $id exit $code. Local logs: $destination"
exit $code
