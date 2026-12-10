param([Parameter(Mandatory)][string]$Control)
$ErrorActionPreference = 'Stop'
$claim = Join-Path $Control 'started.lock'
try {
    $lock = [IO.File]::Open($claim, 'CreateNew', 'Write', 'None')
    $lock.Dispose()
} catch [IO.IOException] {
    if (Test-Path -LiteralPath $claim -PathType Leaf) { exit 0 }
    throw
}
$code = 1
try {
    $config = Get-Content -LiteralPath (Join-Path $Control 'config.json') -Raw | ConvertFrom-Json
    $env:MDCAP_BATCH_RUN_POINTER = Join-Path $Control 'run-path.txt'
    $env:PATH += ";$env:USERPROFILE\.cargo\bin;$env:LOCALAPPDATA\Microsoft\WinGet\Links"
    $arguments = @{
        Out = $config.Runs; Offline = $true; SourceCommit = $config.Commit
        AllowPowerChange = [bool]$config.Power; R17Endpoint = $config.Endpoint
    }
    if ($config.Phases) { $arguments.Phase = @($config.Phases) }
    if ($config.Skipped) { $arguments.Skip = @($config.Skipped) }
    $jobScript = Join-Path $config.Source 'scripts\live-batch.ps1'
    $global:LASTEXITCODE = 0
    & $jobScript @arguments *> (Join-Path $Control 'launcher.log')
    $code = $LASTEXITCODE
} catch {
    [IO.File]::AppendAllText((Join-Path $Control 'launcher.log'), ($_ | Out-String))
} finally {
    $pending = Join-Path $Control 'complete.tmp'
    [IO.File]::WriteAllText($pending, [string]$code)
    [IO.File]::Move($pending, (Join-Path $Control 'complete.txt'))
}
exit $code
