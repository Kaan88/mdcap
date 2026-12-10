function Invoke-R26 {
    [void](Invoke-BatchStage 'r26' 'native-10min' 10.5 { Invoke-Evidence 'native' 1200 } -Timing)
    foreach ($point in @('first-flush', 'second-flush', 'steady', 'paused')) {
        [void](Invoke-BatchStage 'r26' $point 0.5 { Invoke-Evidence $point 100 } -Timing)
    }
    [void](Invoke-BatchStage 'r26' 'recovered-editor' 0.5 { Open-RecoveredEditor } -Timing)
    $windowTest = $regression | Where-Object Test -eq 'window::live_window_accept_resize_and_close_keeps_the_clip'
    Invoke-BatchTest $windowTest 'r26'
    if ($DesignHardware) {
        [void](Invoke-BatchStage 'r26' 'hdr-display' 0.5 { Invoke-Evidence 'hdr' 120 } -Timing)
    } elseif (Test-BatchStageSelected 'r26' 'hdr-display' $Only) {
        Add-BatchRow 'r26' 'hdr-display' SKIPPED 'this PC only (DESIGN reference hardware)' 0
    }
    $hdrTest = $regression | Where-Object Scope -eq 'hdr'
    Invoke-BatchTest $hdrTest 'r26'
    foreach ($diskMode in @('low-disk', 'short-scratch', 'enospc')) {
        if (!(Test-BatchStageSelected 'r26' $diskMode $Only)) { continue }
        if ($baseline.Administrator) {
            [void](Invoke-BatchStage 'r26' $diskMode 1 { Invoke-LimitedDisk $diskMode } -Timing)
        } else {
            Add-BatchRow 'r26' $diskMode SKIPPED 'A dedicated VHD requires an elevated token; no elevation was attempted' 0
        }
    }
    [void](Invoke-BatchStage 'r26' 'idle-5min' 5.5 { Measure-ResidentIdle } -Timing)
    [void](Invoke-BatchStage 'r26' 'media-probe' 0.5 { Test-PublishedMedia } -Timing)
    if (Test-BatchStageSelected 'r26' 'manual-playback' $Only) {
        $playbackClip = Find-EvidenceClip
        if ($playbackClip) {
            Add-BatchRow 'r26' 'manual-playback' REVIEW "Open on this machine in Edge and Windows Media Player: $playbackClip" 0
        } else { Add-BatchRow 'r26' 'manual-playback' SKIPPED 'No published clip' 0 }
    }
}

function Invoke-LimitedDisk([string]$Mode) {
    $paths = Get-BatchVhdPaths $run $Mode
    $vhd = $paths.Image
    $mount = $paths.Mount
    Assert-PlainBatchPath $vhd
    Assert-PlainBatchPath $mount
    $diskpart = Join-Path $env:SystemRoot 'System32\diskpart.exe'
    $token = [guid]::NewGuid().ToString('N')
    $label = 'MD' + $token.Substring(0, 8)
    if ([IO.DriveInfo]::new([IO.Path]::GetPathRoot($vhd)).AvailableFreeSpace -lt 4GB) {
        Set-StageOutcome SKIPPED 'Less than 4 GiB free on the VHD host volume'
        return
    }
    if (($vhd + $mount) -match '["\r\n]') { throw 'VHD paths contain an unsupported character' }
    $entry = [pscustomobject]@{ Mode = $Mode; Image = $vhd; Mount = $mount; Label = $label }
    $journalState.Vhds = @($journalState.Vhds) + $entry
    Write-BatchJournal $run $journalState
    $mountVerified = $false
    try {
        [IO.Directory]::CreateDirectory($mount) | Out-Null
        $create = Join-Path $itemPath 'diskpart-create.txt'
        [IO.File]::WriteAllLines($create, @(
            ('create vdisk file="{0}" maximum=1536 type=fixed' -f $vhd),
            ('select vdisk file="{0}"' -f $vhd),
            'attach vdisk', 'convert gpt', 'create partition primary',
            'gpt attributes=0x8000000000000000', "format fs=ntfs quick label=$label",
            ('assign mount="{0}"' -f $mount), 'exit'
        ))
        Invoke-BatchCommand $diskpart @('/s', $create) -TimeoutSeconds 120
        if (!((Get-Item -LiteralPath $mount -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            !(Test-Path -LiteralPath $vhd -PathType Leaf) -or [LiveBatchDisk]::VolumeLabel($mount + '\') -ne $label) {
            throw 'The mount does not identify the dedicated batch VHD. Refusing to fill any disk.'
        }
        $mountVerified = $true
        [IO.File]::WriteAllText((Join-Path $mount 'mdcap-volume-token'), $token)
        $env:MDCAP_R26_VHD = $mount
        $env:MDCAP_R26_VHD_TOKEN = $token
        Invoke-Evidence $Mode 120
    } finally {
        Remove-Item Env:MDCAP_R26_VHD, Env:MDCAP_R26_VHD_TOKEN -ErrorAction SilentlyContinue
        try {
            $diskLog = Join-Path $mount "$Mode\recorder.log"
            if ($mountVerified -and (Test-Path -LiteralPath $diskLog -PathType Leaf)) {
                Copy-Item -LiteralPath $diskLog -Destination (Join-Path $itemPath 'recorder.log')
            }
        } finally { Clear-BatchVhd $run $entry }
    }
}

function Find-EvidenceClip {
    foreach ($stage in @('native-10min', 'steady', 'paused', 'first-flush')) {
        $manifest = Join-Path $run "r26\$stage\clip-path.txt"
        if (Test-Path -LiteralPath $manifest -PathType Leaf) {
            $clip = [IO.File]::ReadAllText($manifest).Trim()
            if (Test-Path -LiteralPath $clip -PathType Leaf) { return $clip }
        }
    }
}

function Get-GuiProcess($Command) {
    $pidFile = "$($Command.Spec).pid"
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while (!(Test-Path -LiteralPath $pidFile -PathType Leaf)) {
        if ($Command.Process.HasExited -or [DateTime]::UtcNow -ge $deadline) { throw 'GUI launcher exited or timed out before reporting its PID.' }
        Start-Sleep -Milliseconds 100
    }
    Get-Process -Id ([int][IO.File]::ReadAllText($pidFile)) -ErrorAction Stop
}

function Find-WindowTitle($Process, [string]$Pattern, [int]$Seconds) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        $Process.Refresh()
        if ($Process.HasExited) { throw "GUI exited before the expected window appeared (exit $($Process.ExitCode))." }
        if ($Process.MainWindowTitle -match $Pattern) { return $Process.MainWindowTitle }
        Start-Sleep -Milliseconds 200
    }
    throw "Timed out waiting for GUI title $Pattern. Last title $($Process.MainWindowTitle)"
}

function Open-RecoveredEditor {
    $idFile = Join-Path $run 'r26\steady\capture-id.txt'
    if (!(Test-Path -LiteralPath $idFile -PathType Leaf)) {
        Set-StageOutcome SKIPPED 'The steady recovery stage produced no verified clip'
        return
    }
    $id = [IO.File]::ReadAllText($idFile).Trim()
    $library = Join-Path $run 'r26\steady\library'
    $command = Start-BatchCommand (Join-Path $targetDir 'release\mdcap-app.exe') @(
        'ui', '--open', $id, '--library', $library, '--instance', "r26-editor-$PID"
    ) -Gui
    try {
        $editor = Get-GuiProcess $command
        # The loaded recording gets a clip-specific title in State::Ready.
        $title = Find-WindowTitle $editor '^.+ - mdcap$' 20
        if (!$editor.CloseMainWindow() -or !$command.Process.WaitForExit(12000) -or $command.Process.ExitCode -ne 0) {
            throw 'Trim editor did not close cleanly after loading.'
        }
        [IO.File]::WriteAllText((Join-Path $itemPath 'editor.txt'), "Opened $id; window title $title; exit 0")
    } finally { Stop-BatchCommand $command }
}

function Measure-ResidentIdle {
    $instance = 'r26-idle-' + $PID
    $keys = Join-Path $itemPath 'empty-keys.txt'
    [IO.File]::WriteAllText($keys, '')
    $resident = Join-Path $targetDir 'release\mdcap.exe'
    $argsBase = @('--instance', $instance, '--library', (Join-Path $itemPath 'library'))
    $command = Start-BatchCommand $resident ($argsBase + @('--keys', $keys, '--log', (Join-Path $itemPath 'resident.log'))) -Gui
    try {
        $process = Get-GuiProcess $command
        $statusPath = Join-Path $itemPath 'resident-ready.txt'
        $ready = $false
        for ($attempt = 0; $attempt -lt 8 -and !$ready; $attempt++) {
            try {
                Invoke-BatchCommand $resident ($argsBase + @('--status', $statusPath)) -TimeoutSeconds 5
                $state = [IO.File]::ReadAllText($statusPath)
                $ready = $state -match '(?m)^standby=ready\s*$'
            } catch { Start-Sleep -Milliseconds 250 }
        }
        if (!$ready) { throw 'Resident never reported a ready standby child' }
        $childPid = [regex]::Match($state, '(?m)^standby_pid=(\d+)').Groups[1].Value
        if (!$childPid) { throw 'Ready status had no standby PID' }
        $standby = Get-Process -Id ([int]$childPid) -ErrorAction Stop
        $processes = @($process, $standby)
        Start-Sleep -Seconds 3
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $samples = [System.Collections.Generic.List[object]]::new()
        $threads = @{}
        foreach ($i in 0..60) {
            $remaining = [int]($i * 5000 - $clock.ElapsedMilliseconds)
            if ($remaining -gt 0) { Start-Sleep -Milliseconds $remaining }
            foreach ($p in $processes) {
                $p.Refresh()
                if ($p.HasExited) { throw "Idle process $($p.Id) exited during sampling" }
                $role = if ($p.Id -eq $process.Id) { 'resident' } else { 'standby' }
                $samples.Add([pscustomobject]@{
                    Role = $role; PID = $p.Id; Seconds = $clock.Elapsed.TotalSeconds
                    CpuMs = $p.TotalProcessorTime.TotalMilliseconds; PrivateBytes = $p.PrivateMemorySize64
                    WorkingSet = $p.WorkingSet64
                })
            }
            if ($i -in 0, 60) {
                try {
                    $threads[$i] = @(Get-CimInstance Win32_PerfRawData_PerfProc_Thread -OperationTimeoutSec 5 -Filter (
                        "IDProcess=$($process.Id) OR IDProcess=$($standby.Id)"
                    ) | Select-Object IDProcess, IDThread, ContextSwitchesPersec)
                } catch { $threads[$i] = @() }
            }
        }
        $samples | Export-Csv -LiteralPath (Join-Path $itemPath 'idle-samples.csv') -NoTypeInformation
        $summary = [System.Collections.Generic.List[string]]::new()
        $miss = [System.Collections.Generic.List[string]]::new()
        $review = [System.Collections.Generic.List[string]]::new()
        foreach ($series in $samples | Group-Object Role) {
            $first = $series.Group[0]
            $last = $series.Group[-1]
            $cpu = $last.CpuMs - $first.CpuMs
            $peak = ($series.Group | Measure-Object PrivateBytes -Maximum).Maximum
            $startThreads = @($threads[0] | Where-Object IDProcess -eq $first.PID)
            $endThreads = @($threads[60] | Where-Object IDProcess -eq $first.PID)
            $switches = 0L
            $matched = 0
            foreach ($before in $startThreads) {
                $after = $endThreads | Where-Object IDThread -eq $before.IDThread | Select-Object -First 1
                if ($after -and $after.ContextSwitchesPersec -ge $before.ContextSwitchesPersec) {
                    $switches += [long]$after.ContextSwitchesPersec - [long]$before.ContextSwitchesPersec
                    $matched++
                }
            }
            $summary.Add(('{0}: {1:F3} ms CPU, {2} peak private bytes, {3} context switches on {4}/{5}/{6} matched/start/end threads' -f
                $series.Name, $cpu, $peak, $switches, $matched, $startThreads.Count, $endThreads.Count))
            if ($DesignHardware) {
                if ($cpu -gt 0) { $miss.Add("$($series.Name) used CPU during the 5 min idle sample") }
                if ($peak -ge 10000000) { $miss.Add("$($series.Name) reached 10 MB private memory") }
            }
            if (!$matched -or $matched -ne $startThreads.Count -or $matched -ne $endThreads.Count) {
                $review.Add("$($series.Name) wakeup proxy cannot cover every thread")
            }
        }
        $summary.Add('Context switches are a wakeup proxy. The five-minute sample can detect a CPU regression but covers half the ten-minute DESIGN interval. GPU allocation, bitmaps, and font ownership need separate evidence.')
        [IO.File]::WriteAllLines((Join-Path $itemPath 'idle.txt'), $summary)
        Invoke-BatchCommand $resident ($argsBase + '--quit') -TimeoutSeconds 10
        if (!$command.Process.WaitForExit(10000) -or $command.Process.ExitCode -ne 0) { throw 'Resident did not exit cleanly.' }
        if ($miss.Count) { throw ($miss -join '; ') }
        if ($review.Count) { Set-StageOutcome REVIEW ($review -join '; ') }
    } finally { Stop-BatchCommand $command }
}

function Test-PublishedMedia {
    $ffprobe = Get-BatchTool 'ffprobe'
    if (!$ffprobe) { Set-StageOutcome SKIPPED 'ffprobe unavailable'; return }
    $clip = Find-EvidenceClip
    if (!$clip) { Set-StageOutcome SKIPPED 'No published clip'; return }
    Invoke-BatchCommand $ffprobe @('-v', 'error', '-select_streams', 'v:0', '-read_intervals', '%+3',
        '-count_frames', '-show_entries', 'stream=codec_name,width,height,nb_read_frames:format=duration',
        '-of', 'json', $clip)
    $data = Get-Content -LiteralPath $script:lastCommandStdout -Raw | ConvertFrom-Json
    if (!(Test-Path -LiteralPath $script:lastCommandStderr) -or
        (Get-Item -LiteralPath $script:lastCommandStderr).Length -ne 0 -or
        @($data.streams).Count -ne 1 -or $data.streams[0].codec_name -ne 'h264' -or
        [int]$data.streams[0].nb_read_frames -lt 1 -or [double]$data.format.duration -le 0) {
        throw 'ffprobe found no decodable H.264 samples or reported a decode error.'
    }
}
