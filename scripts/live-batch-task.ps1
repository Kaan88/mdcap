param([Parameter(Mandatory)][string]$Control, [switch]$Recovery)
$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
$adminEnabled = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$groups = & (Join-Path $env:SystemRoot 'System32\whoami.exe') /groups /fo csv /nh
$integrity = [regex]::Match(($groups -join "`n"), '"S-1-16-([0-9]+)"')
$tokenMessage = "Worker SID $($identity.User.Value); administrator role enabled: $adminEnabled; integrity RID: $($integrity.Groups[1].Value)"
if ($LASTEXITCODE -ne 0 -or !$integrity.Success -or $adminEnabled -or [int]$integrity.Groups[1].Value -ge 12288) {
    [Console]::Error.WriteLine($tokenMessage + '. Refusing an elevated or unverifiable worker token.')
    exit 1
}
. (Join-Path $PSScriptRoot 'live-batch-remote-acl.ps1')
$request = Get-RemoteBatchRequest $Control
if ($request.Config.PSObject.Properties['PreflightRemote'] -and $request.Config.PreflightRemote) {
    throw 'A remote preflight request must not execute the worker.'
}
$env:TEMP = $request.Temp
$env:TMP = $request.Temp
if ((Split-Path -Parent $PSScriptRoot) -ne $request.Source) { throw 'Worker does not match its protected deployment.' }
$leaf = Split-Path -Leaf $Control
if ($leaf -notmatch '^request-(\d{8}-\d{6}-[a-f0-9]{8})$') { throw 'Invalid request directory.' }
$requestId = $Matches[1]
$kind = if ($Recovery) { 'restore-' } else { '' }
$task = "mdcap-live-batch-$kind$requestId"
$claim = Join-Path $request.State "${kind}started.lock"
$done = Join-Path $request.State "${kind}complete.txt"
$logName = if ($Recovery) { 'restore-task.log' } else { 'launcher.log' }
$log = Join-Path $request.State $logName
try {
    [IO.File]::WriteAllText((Join-Path $request.State "${kind}worker-token.txt"), $tokenMessage)
    $lock = [IO.File]::Open($claim, 'CreateNew', 'Write', 'Read')
    try {
        $pidBytes = [Text.Encoding]::ASCII.GetBytes([string]$PID)
        $lock.Write($pidBytes, 0, $pidBytes.Length)
        $lock.Flush($true)
    } finally { $lock.Dispose() }
} catch [IO.IOException] {
    if (Test-Path -LiteralPath $claim -PathType Leaf) { exit 0 }
    throw
}
$code = 1
try {
    $config = $request.Config
    $env:PATH += ";$env:USERPROFILE\.cargo\bin;$env:LOCALAPPDATA\Microsoft\WinGet\Links"
    $jobScript = Join-Path $request.Source 'scripts\live-batch.ps1'
    $global:LASTEXITCODE = 0
    if ($Recovery) {
        $path = [IO.Path]::GetFullPath([IO.File]::ReadAllText((Join-Path $request.State 'run-path.txt')).Trim())
        if ((Split-Path -Parent $path) -ne $request.State -or (Split-Path -Leaf $path) -notmatch '^\d{8}-\d{6}-\d{3}-\d+$') {
            throw 'Invalid restore run path.'
        }
        & $jobScript -Restore $path *> $log
    } else {
        $arguments = @{
            RequestControl = $Control; Offline = $true; OnAcOnly = $true
            R17Endpoint = $config.Endpoint
        }
        if ($config.Phases) { $arguments.Phase = @($config.Phases) }
        if ($config.Skipped) { $arguments.Skip = @($config.Skipped) }
        if ($config.PSObject.Properties['Only'] -and $config.Only) { $arguments.Only = @($config.Only) }
        if ($config.PSObject.Properties['ProductRecordProfile'] -and $config.ProductRecordProfile) {
            $arguments.ProductRecordProfile = $true
        }
        & $jobScript @arguments *> $log
    }
    $code = $LASTEXITCODE
} catch {
    [IO.File]::AppendAllText($log, ($_ | Out-String))
} finally {
    try {
        $pending = "$done.tmp"
        [IO.File]::WriteAllText($pending, [string]$code)
        [IO.File]::Move($pending, $done)
    } finally {
        # The task is not unregistered here. This worker runs with a limited token and may
        # not delete a task an administrator registered; the launcher's host side removes
        # it once it has read the completion file written above.
        [IO.File]::AppendAllText($log, "Task $task is removed by the launcher." + [Environment]::NewLine)
    }
}
exit $code
