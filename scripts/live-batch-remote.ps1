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
    [switch]$AllowPowerChange = $true,
    [ValidatePattern('^\d{8}-\d{6}-[a-f0-9]{8}$')][string]$Resume,
    [ValidateRange(1, 720)][int]$TimeoutMinutes = 150,
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if ($RemoteRoot -match '(?:^|\\)\.\.?(?:\\|$)') { throw 'RemoteRoot must be a dedicated C: directory.' }
if ($DryRun) {
    "Remote $SshUser@$ComputerName, interactive user $RunAs, root $RemoteRoot"
    if ($Resume) { "Resume polling run $Resume and retrieve its logs"; return }
    "Archive $Commit, vendor locked dependencies, upload to C:, register/run a one-shot interactive task, retrieve logs, delete task."
    $plan = @{ DryRun = $true; Offline = $true; AllowPowerChange = $AllowPowerChange }
    if ($Phase) { $plan.Phase = $Phase }
    if ($Skip) { $plan.Skip = $Skip }
    & (Join-Path $PSScriptRoot 'live-batch.ps1') @plan
    return
}

$ssh = (Get-Command ssh.exe -ErrorAction Stop).Source
$scp = (Get-Command scp.exe -ErrorAction Stop).Source
$sshOptions = @('-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes')
$peer = "$SshUser@$ComputerName"
$id = if ($Resume) { $Resume } else { '{0:yyyyMMdd-HHmmss}-{1}' -f [DateTime]::Now, [guid]::NewGuid().ToString('N').Substring(0, 8) }
$remoteSource = "$RemoteRoot\src\$id"
$control = "$RemoteRoot\runs\request-$id"
$remoteTar = "$control\source.tar.gz"
$task = "mdcap-live-batch-$id"
$data = [ordered]@{
    Control = $control; Source = $remoteSource; Runs = "$RemoteRoot\runs"; Tar = $remoteTar
    Task = $task; RunAs = $RunAs; Phases = @($Phase | Where-Object { $_ }); Skipped = @($Skip | Where-Object { $_ })
    Power = [bool]$AllowPowerChange; Commit = ''; Endpoint = 'CABLE Input'
}

function Invoke-Remote([string]$Body) {
    $payload = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes(($data | ConvertTo-Json -Compress)))
    $code = @"
`$ErrorActionPreference = 'Stop'
`$d = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('$payload')) | ConvertFrom-Json
try {
$Body
} catch { [Console]::Error.WriteLine(`$_); exit 1 }
"@
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))
    if ($encoded.Length -gt 7400) { throw 'SSH payload exceeds Windows cmd command length' }
    # Laptop OpenSSH starts cmd.exe. Only a base64 PowerShell payload crosses cmd.
    $old = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        $result = @(& $ssh @sshOptions $peer "powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand $encoded")
        if ($LASTEXITCODE -ne 0) { throw "Remote command exited with code $LASTEXITCODE. Request $id." }
        $result
    } finally { $ErrorActionPreference = $old }
}

function Get-ScpPath([string]$Path) {
    return "${peer}:$($Path.Replace('\', '/'))"
}

function Invoke-Scp([string[]]$Arguments) {
    $old = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        & $scp @sshOptions @Arguments
        if ($LASTEXITCODE -ne 0) { throw "scp exited with code $LASTEXITCODE. Request $id." }
    } finally { $ErrorActionPreference = $old }
}

if (!$Resume) {
    if ($Commit -notmatch '^[a-zA-Z0-9][a-zA-Z0-9_/.-]*$') { throw 'Commit must be a ref or object ID.' }
    $data.Commit = [string](& git.exe -C $repo rev-parse --verify "$Commit^{commit}")
    if ($LASTEXITCODE -ne 0 -or $data.Commit -notmatch '^[a-f0-9]{40}$') { throw "Cannot resolve $Commit to a commit." }
    $temp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    $stage = Join-Path $temp "mdcap-live-batch-$id"
    $source = Join-Path $stage 'src'
    [IO.Directory]::CreateDirectory($source) | Out-Null
    try {
        $archive = Join-Path $stage 'git.tar'
        $bundle = Join-Path $stage 'source.tar.gz'
        & git.exe -C $repo archive --format=tar "--output=$archive" $data.Commit
        if ($LASTEXITCODE -ne 0) { throw 'git archive failed.' }
        & tar.exe -xf $archive -C $source
        if ($LASTEXITCODE -ne 0) { throw 'Source archive extraction failed.' }
        $config = Join-Path $source '.cargo\config.toml'
        if (Test-Path -LiteralPath (Join-Path $source '.cargo')) { throw 'Archived source has its own .cargo directory; reconcile it with the vendor configuration.' }
        if (!(Test-Path -LiteralPath (Join-Path $source 'scripts\live-batch-task.ps1'))) { throw 'Selected commit does not contain the live batch launcher.' }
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
        & tar.exe -czf $bundle -C $source .
        if ($LASTEXITCODE -ne 0) { throw 'Vendored archive compression failed.' }

        Invoke-Remote @'
$null = New-Item -ItemType Directory -Path $d.Control -Force
$null = New-Item -ItemType Directory -Path $d.Source -Force
$d | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $d.Control 'config.json') -Encoding UTF8
'@
        Invoke-Scp @($bundle, (Get-ScpPath $remoteTar))
        Invoke-Remote @'
& tar.exe -xzf $d.Tar -C $d.Source
if ($LASTEXITCODE -ne 0) { throw 'Remote archive extraction failed.' }
Remove-Item -LiteralPath $d.Tar
$worker = Join-Path $d.Source 'scripts\live-batch-task.ps1'
$shim = Join-Path $d.Control 'run.ps1'
[IO.File]::WriteAllText($shim, "& '$worker' -Control '$($d.Control)'")
$action = "powershell.exe -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File $shim"
if ($action.Length -gt 261) { throw 'Task action path is too long.' }
$scheduled = (Get-Date).AddHours(2).ToString('HH:mm')
& schtasks.exe /Create /TN $d.Task /SC ONCE /ST $scheduled /IT /RU $d.RunAs /RL HIGHEST /TR $action
if ($LASTEXITCODE -ne 0) { throw 'Interactive task registration failed.' }
& schtasks.exe /Run /TN $d.Task
if ($LASTEXITCODE -ne 0) {
    & schtasks.exe /Delete /TN $d.Task /F
    & quser.exe
    throw 'Could not run the interactive task. Verify the requested user is signed in and unlocked.'
}
'@
    } finally {
        $absolute = [IO.Path]::GetFullPath($stage)
        if ((Split-Path -Parent $absolute).TrimEnd('\') -ne $temp.TrimEnd('\') -or
            (Split-Path -Leaf $absolute) -ne "mdcap-live-batch-$id") {
            throw 'Unexpected temporary staging path; retained it.'
        }
        if (Test-Path -LiteralPath $absolute -PathType Container) { Remove-Item -LiteralPath $absolute -Recurse -Force }
    }
}

Write-Host "Polling $peer request $id. If disconnected, rerun with -Resume $id."
$deadline = [DateTime]::UtcNow.AddMinutes($TimeoutMinutes)
$complete = $null
do {
    try {
        $heartbeat = @(Invoke-Remote @'
$done = Join-Path $d.Control 'complete.txt'
if (Test-Path -LiteralPath $done -PathType Leaf) {
    $pointer = Join-Path $d.Control 'run-path.txt'
    $logs = if (Test-Path -LiteralPath $pointer -PathType Leaf) { [IO.File]::ReadAllText($pointer) }
    @{ Exit = [int][IO.File]::ReadAllText($done); Logs = $logs } | ConvertTo-Json -Compress
} else {
    'RUNNING'
}
'@
        )
        if ($heartbeat.Count -eq 1 -and $heartbeat[0] -ne 'RUNNING') { $complete = $heartbeat[0] | ConvertFrom-Json }
    } catch { Write-Warning "$($_.Exception.Message) Polling will retry." }
    if ($complete) { break }
    Start-Sleep -Seconds 10
} while ([DateTime]::UtcNow -lt $deadline)

if (!$complete) { throw "No completion marker. The task was left running to preserve its cleanup. Resume with -Resume $id." }
$destination = Join-Path ([IO.Path]::GetFullPath($Out)) ("$ComputerName-$id")
[IO.Directory]::CreateDirectory($destination) | Out-Null
Invoke-Scp @((Get-ScpPath "$control\launcher.log"), $destination)
if ($complete.Logs) {
    $logs = [IO.Path]::GetFullPath([string]$complete.Logs)
    if ((Split-Path -Parent $logs) -ne $data.Runs -or (Split-Path -Leaf $logs) -notmatch '^\d{8}-\d{6}-\d{3}-\d+$') {
        throw 'The task reported a log path outside its run directory.'
    }
    Invoke-Scp @('-r', (Get-ScpPath $logs), $destination)
}
Invoke-Remote @'
& schtasks.exe /Delete /TN $d.Task /F
if ($LASTEXITCODE -ne 0) { throw 'Could not delete the completed task.' }
'@
Write-Host "Retrieved laptop evidence into $destination (task exit $($complete.Exit))."
exit ([int]$complete.Exit)
