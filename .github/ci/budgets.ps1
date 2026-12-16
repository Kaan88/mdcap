# Measures two budgets from DESIGN.md (Budgets) on release executables:
#   - the size of mdcap.exe and mdcap-app.exe together (target: under 6 MB);
#   - processor time and private memory of an idle resident and its standby child over
#     -IdleSeconds (target: zero processor time over ten idle minutes, no growth).
# The resident runs as a named test instance with its own library, keys and log, so it
# leaves a real installation alone. Writes a table to the job summary and budgets.json to
# -Out. -MaxTotalBytes and -MaxIdleProcessorMs turn a number into a failure; 0 and -1
# (the defaults) only report.
param(
    [Parameter(Mandatory)][string]$Resident,
    [Parameter(Mandatory)][string]$App,
    [Parameter(Mandatory)][string]$Out,
    [int]$IdleSeconds = 600,
    [int]$SettleSeconds = 30,
    [long]$MaxTotalBytes = 0,
    [int]$MaxIdleProcessorMs = -1
)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Out = (Resolve-Path -LiteralPath $Out).Path
$Resident = (Resolve-Path -LiteralPath $Resident).Path
$App = (Resolve-Path -LiteralPath $App).Path
$failures = [System.Collections.Generic.List[string]]::new()

# --- Size -------------------------------------------------------------------------------
$sizes = [ordered]@{}
foreach ($exe in $Resident, $App) { $sizes[(Split-Path -Leaf $exe)] = (Get-Item -LiteralPath $exe).Length }
$total = ($sizes.Values | Measure-Object -Sum).Sum
if ($MaxTotalBytes -gt 0 -and $total -gt $MaxTotalBytes) {
    $failures.Add("The executables are $total bytes together, over the limit of $MaxTotalBytes.")
}

# --- Idle -------------------------------------------------------------------------------
function Get-Tree([int]$Root) {
    $all = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, Name, CommandLine)
    $ids = [System.Collections.Generic.List[int]]::new()
    $ids.Add($Root)
    for ($i = 0; $i -lt $ids.Count; $i++) {
        foreach ($p in $all) { if ($p.ParentProcessId -eq $ids[$i] -and $p.ProcessId -ne $ids[$i]) { $ids.Add([int]$p.ProcessId) } }
    }
    @($all | Where-Object { $ids.Contains([int]$_.ProcessId) })
}

function Get-Sample([int]$Root) {
    $sample = @{}
    foreach ($p in Get-Tree $Root) {
        $process = Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue
        if (!$process) { continue }
        $sample["$($p.ProcessId)"] = [pscustomobject]@{
            Name        = $p.Name
            CommandLine = "$($p.CommandLine)"
            ProcessorMs = [math]::Round($process.TotalProcessorTime.TotalMilliseconds, 1)
            PrivateKiB  = [math]::Round($process.PrivateMemorySize64 / 1KB)
        }
    }
    $sample
}

$instance = 'ci-budgets'
$work = Join-Path $Out 'resident'
$library = Join-Path $work 'library'
New-Item -ItemType Directory -Force -Path $library | Out-Null
$common = @('--instance', $instance, '--keys', (Join-Path $work 'keys.txt'), '--log', (Join-Path $work 'resident.log'),
    '--app', $App)
$process = Start-Process -FilePath $Resident -ArgumentList ($common + @('--library', $library)) -PassThru
$idle = $null
try {
    # Wait for the standby child, then let start-up work (recovery, the first standby's
    # preparation) finish before the idle window begins.
    $deadline = (Get-Date).AddSeconds(60)
    do {
        Start-Sleep -Milliseconds 500
        if ($process.HasExited) { throw "The resident exited with code $($process.ExitCode) during start-up." }
        $standby = @(Get-Tree $process.Id | Where-Object { $_.ProcessId -ne $process.Id })
    } until ($standby.Count -gt 0 -or (Get-Date) -gt $deadline)
    if (!$standby.Count) { $failures.Add('No standby child started within 60 seconds.') }
    Start-Sleep -Seconds $SettleSeconds
    $before = Get-Sample $process.Id
    Write-Host "Idle for $IdleSeconds s from $(Get-Date -Format o)"
    Start-Sleep -Seconds $IdleSeconds
    $after = Get-Sample $process.Id
    if ($process.HasExited) { $failures.Add("The resident exited with code $($process.ExitCode) while idle.") }

    $idle = foreach ($id in @($before.Keys) + @($after.Keys) | Sort-Object { [int]$_ } -Unique) {
        $b = $before[$id]; $a = $after[$id]
        $known = if ($a) { $a } else { $b }
        $role = if ([int]$id -eq $process.Id) { 'resident' } elseif ($known.CommandLine -match '--standby') { 'standby child' } else { 'child' }
        [pscustomobject]@{
            Pid             = [int]$id
            Role            = $role
            Name            = $known.Name
            # A process that started or exited inside the window is itself idle work.
            State           = if ($a -and $b) { 'idle throughout' } elseif ($a) { 'started while idle' } else { 'exited while idle' }
            ProcessorMs     = if ($a -and $b) { [math]::Round($a.ProcessorMs - $b.ProcessorMs, 1) } elseif ($a) { $a.ProcessorMs } else { $null }
            PrivateKiBStart = if ($b) { $b.PrivateKiB } else { $null }
            PrivateKiBEnd   = if ($a) { $a.PrivateKiB } else { $null }
        }
    }
    $used = ($idle | Measure-Object -Property ProcessorMs -Sum).Sum
    if ($MaxIdleProcessorMs -ge 0 -and $used -gt $MaxIdleProcessorMs) {
        $failures.Add("The idle resident and its children used $used ms of processor time, over $MaxIdleProcessorMs ms.")
    }
    foreach ($row in $idle | Where-Object State -ne 'idle throughout') {
        $failures.Add("Process $($row.Pid) ($($row.Role)) $($row.State).")
    }
} finally {
    $tree = @(Get-Tree $process.Id | ForEach-Object { [int]$_.ProcessId })
    & $Resident --instance $instance --quit | Out-Null
    if (!$process.WaitForExit(30000)) { $failures.Add('The resident did not quit within 30 seconds.') }
    foreach ($id in $tree) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
}

# --- Report -----------------------------------------------------------------------------
$mb = { param($bytes) '{0:N2} MB' -f ($bytes / 1MB) }
$lines = @('## Budgets', '', '| Executable | Size |', '|---|---|')
foreach ($name in $sizes.Keys) { $lines += "| $name | $(& $mb $sizes[$name]) ($($sizes[$name]) bytes) |" }
$lines += "| together | $(& $mb $total) ($total bytes); target under 6 MB |"
$lines += '', "Idle for $IdleSeconds s after $SettleSeconds s of settling (target: zero processor time, no growth):", ''
$lines += '| Process | Role | State | Processor time | Private memory |', '|---|---|---|---|---|'
foreach ($row in $idle) {
    $lines += "| $($row.Name) $($row.Pid) | $($row.Role) | $($row.State) | $($row.ProcessorMs) ms | $($row.PrivateKiBStart) to $($row.PrivateKiBEnd) KiB |"
}
if ($failures.Count) { $lines += '', '**Failed:**', ''; $lines += $failures | ForEach-Object { "- $_" } }
$text = $lines -join "`n"
Write-Host $text
if ($env:GITHUB_STEP_SUMMARY) { Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value $text -Encoding utf8 }
[ordered]@{ sizes = $sizes; total = $total; idleSeconds = $IdleSeconds; idle = @($idle); failures = @($failures) } |
    ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $Out 'budgets.json') -Encoding utf8
if ($failures.Count) { exit 1 }
exit 0
