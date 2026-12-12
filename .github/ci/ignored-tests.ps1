# Runs every ignored test listed in scripts/live-batch-tests.csv once, each with a time
# limit, and writes a pass/fail/timeout table to the job summary. Informational only:
# the exit code is 0 unless the script itself breaks.
param(
    [Parameter(Mandatory)][string]$Out,
    [int]$TimeoutSeconds = 240
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$rows = @(Import-Csv -LiteralPath (Join-Path $repo 'scripts/live-batch-tests.csv') |
    Where-Object { $_.Crate -and !$_.Exclude })
New-Item -ItemType Directory -Force -Path $Out | Out-Null

function Get-Reason([string]$Text) {
    $lines = $Text -split "`r?`n"
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match 'panicked at') {
            $next = if ($i + 1 -lt $lines.Count) { $lines[$i + 1] } else { '' }
            return ($next.Trim() -replace '\|', '/')
        }
    }
    $first = $lines | Where-Object { $_ -match '^error' } | Select-Object -First 1
    if ($first) { return ($first.Trim() -replace '\|', '/') }
    ''
}

$results = foreach ($row in $rows) {
    $name = ($row.Crate + '-' + $row.Test) -replace '[^\w.-]', '_'
    $log = Join-Path $Out "$name.log"
    $arguments = @('test', '--locked', '-p', $row.Crate) + ($row.Target -split ' ') +
        @('--', '--ignored', '--exact', $row.Test, '--nocapture')
    $started = Get-Date
    $process = Start-Process cargo -ArgumentList $arguments -NoNewWindow -PassThru `
        -RedirectStandardOutput $log -RedirectStandardError "$log.err"
    $finished = $process.WaitForExit($TimeoutSeconds * 1000)
    if (!$finished) {
        & taskkill.exe /T /F /PID $process.Id | Out-Null
        $process.WaitForExit()
    }
    $seconds = [int]((Get-Date) - $started).TotalSeconds
    $text = (Get-Content -Raw -LiteralPath $log -ErrorAction SilentlyContinue) + "`n" +
        (Get-Content -Raw -LiteralPath "$log.err" -ErrorAction SilentlyContinue)
    $outcome = if (!$finished) { 'timeout' }
        elseif ($text -match 'test result: ok\. 1 passed') { 'pass' }
        elseif ($text -match 'test result: ok\. 0 passed') { 'not found' }
        else { 'fail' }
    $reason = if ($outcome -eq 'fail') { Get-Reason $text } else { '' }
    Write-Host ('{0,-9} {1,4}s  {2} {3}' -f $outcome, $seconds, $row.Crate, $row.Test)
    if ($reason) { Write-Host "          $reason" }
    [pscustomobject]@{
        Outcome = $outcome; Seconds = $seconds; Crate = $row.Crate; Test = $row.Test
        Tools = $row.Tools; Endpoints = $row.Endpoints; Reason = $reason
    }
}

$results | Export-Csv -NoTypeInformation -LiteralPath (Join-Path $Out 'results.csv')
$counts = $results | Group-Object Outcome | ForEach-Object { "$($_.Count) $($_.Name)" }
$summary = @("### Live inventory on windows-2025", '', ($counts -join ', '), '',
    '| Outcome | s | Crate | Test | Reason |', '|---|---|---|---|---|')
$summary += $results | ForEach-Object {
    "| $($_.Outcome) | $($_.Seconds) | $($_.Crate) | ``$($_.Test)`` | $($_.Reason) |"
}
if ($env:GITHUB_STEP_SUMMARY) {
    $summary | Out-File -Append -Encoding utf8 -FilePath $env:GITHUB_STEP_SUMMARY
} else {
    $summary
}
