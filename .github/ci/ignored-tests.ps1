# Runs ignored tests one at a time, each with a time limit, and writes a
# pass/skipped/fail/timeout table to the job summary. The default inventory is the live
# batch list, scripts/live-batch-tests.csv, and the run is informational (exit code 0).
# With -Strict (for .github/ci/runner-tests.csv) anything but a pass fails the job: a test
# that prints SKIP there has lost what made it worth running on the runner.
param(
    [Parameter(Mandatory)][string]$Out,
    [string]$Inventory = 'scripts/live-batch-tests.csv',
    [switch]$Strict,
    [int]$TimeoutSeconds = 240
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$rows = @(Import-Csv -LiteralPath (Join-Path $repo $Inventory) |
    Where-Object { $_.Crate -and !$_.Exclude -and $_.Scope -ne 'product-record' })
if (!$rows.Count) { throw "No tests in $Inventory." }
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Out = (Resolve-Path -LiteralPath $Out).Path

# A test reports a missing prerequisite with a line that starts SKIP, SKIPPED or
# R26_RESULT=SKIPPED. With --nocapture, stdout can follow libtest's "test name ... " prefix.
$skipLine = '(?m)(?:^|\.\.\. )(?:R26_RESULT=)?SKIP(?:PED)?[: ]'
$passed = '(?m)^test result: ok\. 1 passed; 0 failed'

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

# Each `cargo test -p` selection can resolve features differently from a workspace
# build, so build every (crate, target) once before the timed runs. A build error is
# left to the timed run, which records it as that test's reason.
$builds = $rows | ForEach-Object { "$($_.Crate)`t$($_.Target)" } | Sort-Object -Unique
foreach ($build in $builds) {
    $crate, $target = $build -split "`t"
    Write-Host "building $crate $target"
    Push-Location $repo
    # cargo writes progress to stderr; that must not stop the script.
    $ErrorActionPreference = 'Continue'
    $PSNativeCommandUseErrorActionPreference = $false
    try {
        & cargo test --locked -p $crate @($target -split ' ') --no-run 2>&1 |
            Out-File -Append -Encoding utf8 -FilePath (Join-Path $Out 'build.log')
    } finally {
        Pop-Location
        $ErrorActionPreference = 'Stop'
    }
}

$results = foreach ($row in $rows) {
    $name = ($row.Crate + '-' + $row.Test) -replace '[^\w.-]', '_'
    $log = Join-Path $Out "$name.log"
    $arguments = @('test', '--locked', '-p', $row.Crate) + ($row.Target -split ' ') +
        @('--', '--ignored', '--exact', $row.Test, '--nocapture')
    $started = Get-Date
    $process = Start-Process cargo -ArgumentList $arguments -NoNewWindow -PassThru `
        -WorkingDirectory $repo -RedirectStandardOutput $log -RedirectStandardError "$log.err"
    # Touching Handle now keeps ExitCode readable after the process exits.
    try { $null = $process.Handle } catch { }
    $finished = $process.WaitForExit($TimeoutSeconds * 1000)
    if (!$finished) {
        & taskkill.exe /T /F /PID $process.Id | Out-Null
        $process.WaitForExit()
    }
    $seconds = [int]((Get-Date) - $started).TotalSeconds
    $text = (Get-Content -Raw -LiteralPath $log -ErrorAction SilentlyContinue) + "`n" +
        (Get-Content -Raw -LiteralPath "$log.err" -ErrorAction SilentlyContinue)
    $outcome = if (!$finished) { 'timeout' }
        elseif ($process.ExitCode -eq 0 -and $text -match $passed -and $text -cmatch $skipLine) { 'skipped' }
        elseif ($process.ExitCode -eq 0 -and $text -match $passed) { 'pass' }
        elseif ($text -match 'test result: ok\. 0 passed') { 'not found' }
        else { 'fail' }
    $reason = switch ($outcome) {
        'fail' { Get-Reason $text }
        'skipped' { (($text -split "`r?`n" | Where-Object { $_ -cmatch $skipLine } |
            Select-Object -First 1) -replace '\|', '/').Trim() }
        default { '' }
    }
    Write-Host ('{0,-9} {1,4}s  {2} {3}' -f $outcome, $seconds, $row.Crate, $row.Test)
    if ($reason) { Write-Host "          $reason" }
    [pscustomobject]@{
        Outcome = $outcome; Seconds = $seconds; Crate = $row.Crate; Test = $row.Test
        Tools = $row.Tools; Endpoints = $row.Endpoints; Reason = $reason
    }
}

$results | Export-Csv -NoTypeInformation -LiteralPath (Join-Path $Out 'results.csv')
$counts = $results | Group-Object Outcome | ForEach-Object { "$($_.Count) $($_.Name)" }
$summary = @("### $Inventory on windows-2025", '', ($counts -join ', '), '',
    '| Outcome | s | Crate | Test | Reason |', '|---|---|---|---|---|')
$summary += $results | ForEach-Object {
    "| $($_.Outcome) | $($_.Seconds) | $($_.Crate) | ``$($_.Test)`` | $($_.Reason) |"
}
if ($env:GITHUB_STEP_SUMMARY) {
    $summary | Out-File -Append -Encoding utf8 -FilePath $env:GITHUB_STEP_SUMMARY
} else {
    $summary
}
$bad = @($results | Where-Object Outcome -ne 'pass')
if ($Strict -and $bad.Count) {
    throw "$($bad.Count) of $($results.Count) runner tests did not pass: $(($bad | ForEach-Object Test) -join ', ')"
}
# The runner's pwsh wrapper exits with $LASTEXITCODE; a build or taskkill must not set it.
$global:LASTEXITCODE = 0
