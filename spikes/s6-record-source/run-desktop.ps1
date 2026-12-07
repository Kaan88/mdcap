param(
    [ValidateSet('check', 'full', 'reverse', 'gpu-baseline', 'hdr-synthetic')]
    [string]$Mode = 'full',
    [ValidateSet('wgc', 'dup')]
    [string]$HdrBackend = 'wgc',
    [ValidateSet('display', 'region', 'window')]
    [string[]]$Targets = @('display', 'region', 'window')
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$exe = Join-Path $root 'target/work-s0/release/s6-record-source.exe'
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$output = Join-Path $PSScriptRoot "out/desktop-$stamp"
[void][IO.Directory]::CreateDirectory($output)
Write-Output "desktop_output=$output"
& whoami | Set-Content -LiteralPath (Join-Path $output 'identity.txt')
& $exe display-info *> (Join-Path $output 'display.txt')
& nvidia-smi '--query-gpu=name,driver_version,utilization.gpu,utilization.memory,memory.used' '--format=csv' *> (Join-Path $output 'gpu-before.txt')

function Start-Probe([string[]]$Options, [string]$Name) {
    $arguments = ($Options | ForEach-Object { '"' + $_ + '"' }) -join ' '
    Start-Process -FilePath $exe -ArgumentList $arguments -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput (Join-Path $output "$Name.txt") `
        -RedirectStandardError (Join-Path $output "$Name.err.txt")
}

function Wait-Sampled($Process, $Producer, [string]$Name, [int]$Timeout) {
    $samples = [Collections.Generic.List[object]]::new()
    $until = [datetime]::UtcNow.AddSeconds($Timeout)
    try {
        while (!$Process.WaitForExit(2000)) {
            if ([datetime]::UtcNow -gt $until) { throw "Timed out waiting for $Name" }
            $gpu = Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine -OperationTimeoutSec 3 -ErrorAction SilentlyContinue
            $now = [datetime]::UtcNow.ToString('o')
            $board = & nvidia-smi '--query-gpu=utilization.gpu' '--format=csv,noheader,nounits'
            if ($board -match '^\d+$') {
                $samples.Add([pscustomobject]@{ utc = $now; actor = 'board'; engine = 'GPU'; utilization = [int]$board })
            }
            foreach ($counter in $gpu) {
                if ($counter.Name -match '^pid_(\d+)_.*_engtype_(.+)$') {
                    $gpuPid = [int]$Matches[1]
                    $engine = $Matches[2]
                    $actor = if ($gpuPid -eq $Process.Id) { 'probe' } elseif ($Producer -and $gpuPid -eq $Producer.Id) { 'motion' } else { 'other' }
                    if ($counter.UtilizationPercentage -gt 0 -or $actor -ne 'other') {
                        $samples.Add([pscustomobject]@{ utc = $now; actor = $actor; engine = $engine; utilization = $counter.UtilizationPercentage })
                    }
                }
            }
            $samples.Add([pscustomobject]@{ utc = $now; actor = 'sample'; engine = ''; utilization = 0 })
        }
    } finally {
        if (!$Process.HasExited) { $Process.Kill(); $Process.WaitForExit() }
        $samples | Export-Csv -LiteralPath (Join-Path $output "$Name.gpu.csv")
    }
    Add-Content -LiteralPath (Join-Path $output 'verdicts.txt') -Value "$Name exit=$($Process.ExitCode)"
}

function Run-Case([string]$Backend, [string]$Target, [int]$Seconds, [bool]$Hdr = $false) {
    $name = "$Backend-$Target"
    $animation = if ($Target -eq 'window') { 'motion-window' } else { 'motion' }
    $motionTrace = Join-Path $output "$name.motion.csv"
    $trace = Join-Path $output "$name.capture.csv"
    $producer = Start-Probe @($animation, ($Seconds + 6), $motionTrace) "$name.motion"
    try {
        $waitUntil = [datetime]::UtcNow.AddSeconds(25)
        while (!(Test-Path -LiteralPath $motionTrace) -and !$producer.HasExited) {
            if ([datetime]::UtcNow -gt $waitUntil) { throw "Motion setup timed out for $name" }
            Start-Sleep -Milliseconds 50
        }
        if ($producer.HasExited) { throw "Motion setup failed for $name" }
        $probe = if ($Hdr) {
            Start-Probe @('hdr', $Backend, $Seconds, $trace, 'auto') $name
        } else {
            Start-Probe @('capture', $Backend, $Target, $Seconds, $trace) $name
        }
        Wait-Sampled $probe $producer $name ($Seconds + 15)
        # Finish the producer normally so its presentation trace is flushed.
        [void]$producer.WaitForExit(10000)
    } catch {
        Add-Content -LiteralPath (Join-Path $output 'verdicts.txt') -Value "$name failed: $_"
    } finally {
        if (!$producer.HasExited) { $producer.Kill(); $producer.WaitForExit() }
    }
}

if ($Mode -eq 'check') {
    Run-Case 'wgc' 'display' 2
    Run-Case 'dup' 'display' 2
} elseif ($Mode -eq 'gpu-baseline') {
    $name = 'motion-only'
    $probe = Start-Probe @('motion', '60', (Join-Path $output "$name.motion.csv")) $name
    Wait-Sampled $probe $null $name 75
} elseif ($Mode -eq 'hdr-synthetic') {
    # The exact-rate synthetic control uses the same GPU conversion after the live trial.
    Run-Case $HdrBackend 'hdr' 60 $true
    $name = 'synthetic-hdr'
    $probe = Start-Probe @('hdr', 'synthetic', '60', (Join-Path $output "$name.capture.csv"), 'auto') $name
    Wait-Sampled $probe $null $name 75
} else {
    $backends = if ($Mode -eq 'reverse') { @('dup', 'wgc') } else { @('wgc', 'dup') }
    foreach ($target in $Targets) {
        foreach ($backend in $backends) { Run-Case $backend $target 60 }
    }
    if ($Mode -eq 'full') { Run-Case $HdrBackend 'hdr' 60 $true }
}

Get-Content -LiteralPath (Join-Path $output 'verdicts.txt')
