function Invoke-R26 {
    [void](Invoke-BatchStage 'r26' 'native-10min' 10.5 { Invoke-Evidence 'native' 1200 } -Timing)
    if (Test-BatchLongTakeRequested $Only) {
        [void](Invoke-BatchStage 'r26' 'long-take' 31 { Invoke-Evidence 'long-take' 2220 } -Timing)
    }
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
    foreach ($diskMode in @('disk-start-refused', 'low-disk', 'short-scratch', 'enospc')) {
        if (!(Test-BatchStageSelected 'r26' $diskMode $Only)) { continue }
        if ($baseline.Administrator) {
            [void](Invoke-BatchStage 'r26' $diskMode 1 { Invoke-LimitedDisk $diskMode } -Timing)
        } else {
            Add-BatchRow 'r26' $diskMode SKIPPED 'A dedicated VHD requires an elevated token; no elevation was attempted' 0
        }
    }
    [void](Invoke-BatchStage 'r26' 'idle-5min' 5.5 { Measure-ResidentIdle } -Timing)
    [void](Invoke-BatchStage 'r26' 'media-probe' 4 { Test-PublishedMedia } -Timing)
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
    # Keep the refusal fixture below the 1.5 GiB gate after formatting. Give
    # mid-take cases 1 GiB of headroom over the gate, before the filler is created.
    $capacityMiB = if ($Mode -eq 'disk-start-refused') { 1536 } else { 2560 }
    if ([IO.DriveInfo]::new([IO.Path]::GetPathRoot($vhd)).AvailableFreeSpace -lt 5GB) {
        Set-StageOutcome SKIPPED 'Less than 5 GiB free on the VHD host volume'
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
            ('create vdisk file="{0}" maximum={1} type=fixed' -f $vhd, $capacityMiB),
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

function Get-PublishedTake([string]$Stage) {
    $directory = Join-Path $run "r26\$Stage"
    $manifest = Join-Path $directory 'clip-path.txt'
    if (Test-Path -LiteralPath $manifest -PathType Leaf) {
        $clip = [IO.File]::ReadAllText($manifest).Trim()
        if (Test-Path -LiteralPath $clip -PathType Leaf) {
            [pscustomobject]@{ Stage = $Stage; Clip = $clip; Expected = Join-Path $directory 'media-expectation.csv' }
        }
    }
}

function Find-EvidenceClip {
    foreach ($stage in @('native-10min', 'long-take', 'steady', 'paused', 'first-flush', 'second-flush')) {
        $take = Get-PublishedTake $stage
        if ($take) { return $take.Clip }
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

function Get-IdleThreadSample([Diagnostics.Process[]]$Processes) {
    $now = [DateTime]::UtcNow
    $threads = @{}
    foreach ($process in $Processes) {
        $process.Refresh()
        foreach ($thread in $process.Threads) {
            # A thread can exit between enumeration and reading StartTime.
            $born = try { $thread.StartTime.ToUniversalTime() } catch { $null }
            $threads["$($process.Id)/$($thread.Id)"] = [pscustomobject]@{
                ProcessId = $process.Id; ThreadId = $thread.Id; Born = $born; Switches = $null
            }
        }
    }
    $filter = ($Processes | ForEach-Object { "IDProcess=$($_.Id)" }) -join ' OR '
    $counterError = $null
    try {
        foreach ($row in Get-CimInstance Win32_PerfRawData_PerfProc_Thread -OperationTimeoutSec 5 -Filter $filter) {
            $key = "$($row.IDProcess)/$($row.IDThread)"
            if ($threads.ContainsKey($key) -and $null -ne $row.ContextSwitchesPersec) {
                $threads[$key].Switches = [long]$row.ContextSwitchesPersec
            }
        }
    } catch { $counterError = $_.Exception.Message }
    [pscustomobject]@{ Threads = $threads; Time = $now; CounterError = $counterError }
}

function Compare-IdleThreadSamples($Start, $End) {
    $keys = (@($Start.Threads.Keys) + @($End.Threads.Keys)) | Sort-Object -Unique
    foreach ($key in $keys) {
        $before = $Start.Threads[$key]
        $after = $End.Threads[$key]
        $delta = $null
        $ended = !$after -or ($before -and $before.Born -and $after.Born -and $before.Born -ne $after.Born)
        $new = $after -and $after.Born -and $after.Born -ge $Start.Time -and (!$before -or $ended)
        $coverage = if ($new) {
            $delta = $after.Switches
            if ($null -eq $delta) { 'new thread, end counter unavailable' } else { 'new thread, counted since creation' }
        } elseif (!$after) { 'start-only thread, final counter unavailable' }
        elseif (!$before -or $ended -or !$before.Born -or !$after.Born) { 'thread identity or baseline unavailable' }
        elseif ($null -eq $before.Switches -or $null -eq $after.Switches) { 'counter missing at a boundary' }
        elseif ($after.Switches -lt $before.Switches) { 'counter decreased or wrapped' }
        else {
            $delta = $after.Switches - $before.Switches
            'counted between boundaries'
        }
        $identity = if ($after) { $after } else { $before }
        [pscustomobject]@{
            PID = $identity.ProcessId; TID = $identity.ThreadId
            PresentAtStart = [bool]$before; PresentAtEnd = [bool]$after
            NewThread = [bool]$new; EndedThread = [bool]$ended
            StartSwitches = $(if ($before) { $before.Switches })
            EndSwitches = $(if ($after) { $after.Switches })
            CountedSwitches = $delta; Coverage = $coverage
        }
    }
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
                $threads[$i] = Get-IdleThreadSample $processes
            }
        }
        $samples | Export-Csv -LiteralPath (Join-Path $itemPath 'idle-samples.csv') -NoTypeInformation
        $threadRows = @(Compare-IdleThreadSamples $threads[0] $threads[60])
        $threadRows | Export-Csv -LiteralPath (Join-Path $itemPath 'idle-threads.csv') -NoTypeInformation
        $summary = [System.Collections.Generic.List[string]]::new()
        $miss = [System.Collections.Generic.List[string]]::new()
        $review = [System.Collections.Generic.List[string]]::new()
        foreach ($series in $samples | Group-Object Role) {
            $first = $series.Group[0]
            $last = $series.Group[-1]
            $cpu = $last.CpuMs - $first.CpuMs
            $peak = ($series.Group | Measure-Object PrivateBytes -Maximum).Maximum
            $processThreads = @($threadRows | Where-Object PID -eq $first.PID)
            $startCount = @($processThreads | Where-Object PresentAtStart).Count
            $endCount = @($processThreads | Where-Object PresentAtEnd).Count
            $newCount = @($processThreads | Where-Object NewThread).Count
            $endedCount = @($processThreads | Where-Object EndedThread).Count
            $counted = @($processThreads | Where-Object { $null -ne $_.CountedSwitches })
            $switches = 0L
            foreach ($threadRow in $counted) { $switches += [long]$threadRow.CountedSwitches }
            $summary.Add(('{0}: {1:F3} ms CPU, {2} peak private bytes, {3} observed context switches on {4}/{5} thread IDs; {6} at start, {7} at end, {8} new, {9} exited or replaced' -f
                $series.Name, $cpu, $peak, $switches, $counted.Count, $processThreads.Count, $startCount, $endCount, $newCount, $endedCount))
            if ($DesignHardware) {
                if ($cpu -gt 0) { $miss.Add("$($series.Name) used CPU during the 5 min idle sample") }
                if ($peak -ge 10000000) { $miss.Add("$($series.Name) reached 10 MB private memory") }
            }
            if (!$counted.Count -or $counted.Count -ne $processThreads.Count -or $endedCount) {
                $review.Add("$($series.Name) wakeup proxy is incomplete; see idle-threads.csv")
            }
        }
        foreach ($boundary in 0, 60) {
            if ($threads[$boundary].CounterError) {
                $summary.Add("Boundary $boundary counter query failed: $($threads[$boundary].CounterError)")
            }
        }
        $summary.Add('Context switches are a wakeup proxy. The observed total excludes threads born and gone entirely between the snapshots, exited threads without final counters, and threads with unavailable, reset or unverifiable counters. Zero observed switches does not imply zero wakeups. The five-minute sample covers half the ten-minute DESIGN interval.')
        [IO.File]::WriteAllLines((Join-Path $itemPath 'idle.txt'), $summary)
        Invoke-BatchCommand $resident ($argsBase + '--quit') -TimeoutSeconds 10
        if (!$command.Process.WaitForExit(10000) -or $command.Process.ExitCode -ne 0) { throw 'Resident did not exit cleanly.' }
        if ($miss.Count) { throw ($miss -join '; ') }
        if ($review.Count) { Set-StageOutcome REVIEW ($review -join '; ') }
    } finally { Stop-BatchCommand $command }
}

function Compare-PublishedMedia($Take, $Probe) {
    if (!(Test-Path -LiteralPath $Take.Expected -PathType Leaf)) {
        throw "Missing the journal-backed packet and duration evidence for $($Take.Stage)."
    }
    $expected = @(Import-Csv -LiteralPath $Take.Expected)
    if (!$expected.Count -or @($Probe.streams).Count -ne $expected.Count) {
        throw 'The published stream count differs from the recorded index.'
    }
    $first = $expected[0]
    $bytes = (Get-Item -LiteralPath $Take.Clip).Length
    if ($bytes -ne [long]$first.journal_bytes) { throw "Clip has $bytes bytes; Finished journal entry has $($first.journal_bytes)." }
    $culture = [Globalization.CultureInfo]::InvariantCulture
    $movieDuration = [decimal]::Parse([string]$Probe.format.duration, $culture)
    $journalDuration = [decimal]$first.journal_duration_ms / 1000
    # Allow for millisecond journal rounding and container/time-base rounding.
    $tolerance = [decimal]0.005
    if ([Math]::Abs($movieDuration - $journalDuration) -gt $tolerance) {
        throw "ffprobe movie duration $movieDuration s differs from journal duration $journalDuration s."
    }

    $result = @{}
    foreach ($entry in $expected) {
        $kind = $entry.stream_kind
        $streams = @($Probe.streams | Where-Object codec_type -eq $kind)
        $codec = if ($kind -eq 'video') { 'h264' } else { 'aac' }
        if ($streams.Count -ne 1 -or $streams[0].codec_name -ne $codec) {
            throw "Expected exactly one $kind stream with $codec."
        }
        $stream = $streams[0]
        $packets = [long]$stream.nb_read_packets
        if ($packets -ne [long]$entry.packets) {
            throw "$kind packet count $packets differs from the $($entry.packets) indexed packets for journal capture $($entry.capture_id)."
        }
        $start = [decimal]$entry.start_100ns / 10000000
        $end = [decimal]$entry.end_100ns / 10000000
        $indexedSpan = $end - $start
        $observedStart = [decimal]::Parse([string]$stream.start_time, $culture)
        $observedDuration = [decimal]::Parse([string]$stream.duration, $culture)
        # ffprobe may include the leading empty interval in the duration
        # (fragmented files), or begin the duration at the track start.
        $observedEnd = $observedStart + $observedDuration
        if ([Math]::Abs($observedEnd - $end) -gt $tolerance -and
            [Math]::Abs($observedDuration - $end) -le $tolerance) {
            $observedEnd = $observedDuration
        }
        $observedSpan = $observedEnd - $observedStart
        if ([Math]::Abs($observedStart - $start) -gt $tolerance -or
            [Math]::Abs($observedSpan - $indexedSpan) -gt $tolerance) {
            throw "$kind timeline (start $observedStart s, span $observedSpan s) differs from the recorded index (start $start s, span $indexedSpan s)."
        }
        $result[$kind] = [pscustomobject]@{ Packets = $packets; Duration = $observedSpan; IndexedDuration = $indexedSpan }
    }
    $av = if ($result.ContainsKey('audio')) {
        $difference = $result.video.Duration - $result.audio.Duration
        $indexed = $result.video.IndexedDuration - $result.audio.IndexedDuration
        if ([Math]::Abs($difference - $indexed) -gt $tolerance) {
            throw "Video minus audio duration $difference s differs from indexed A/V duration difference $indexed s."
        }
        "audio span $($result.audio.Duration) s, $($result.audio.Packets) packets; video-minus-audio duration $difference s (index $indexed s)"
    } else { 'A/V duration difference unavailable; the take has no audio track' }
    "$($Take.Stage) capture $($first.capture_id): $bytes bytes, $movieDuration s (journal $journalDuration s); video span $($result.video.Duration) s, $($result.video.Packets) packets; $av."
}

function Test-PublishedMedia {
    $ffmpeg = Get-BatchTool 'ffmpeg'
    $ffprobe = Get-BatchTool 'ffprobe'
    if (!$ffmpeg -or !$ffprobe) {
        Set-StageOutcome SKIPPED 'Full media verification requires ffmpeg and ffprobe'
        return
    }
    $takes = @(foreach ($stage in 'native-10min', 'long-take', 'paused') { Get-PublishedTake $stage })
    if (!$takes.Count) {
        foreach ($stage in 'steady', 'first-flush', 'second-flush') {
            $take = Get-PublishedTake $stage
            if ($take) { $takes = @($take); break }
        }
    }
    if (!$takes.Count) { Set-StageOutcome SKIPPED 'No published clip in this run'; return }

    $report = [System.Collections.Generic.List[string]]::new()
    $errors = [System.Collections.Generic.List[string]]::new()
    foreach ($take in $takes) {
        $timeout = if ($take.Stage -eq 'long-take') { 2700 } else { 1200 }
        $script:lastCommandStderr = $null
        try {
            Invoke-BatchCommand $ffmpeg @('-nostdin', '-v', 'error', '-xerror', '-err_detect', 'explode',
                '-hwaccel', 'none', '-i', $take.Clip, '-map', '0:v:0', '-map', '0:a?', '-f', 'null', '-') -TimeoutSeconds $timeout
            if ((Get-Item -LiteralPath $script:lastCommandStderr).Length -ne 0) { throw 'ffmpeg reported decode errors.' }
            $report.Add("$($take.Stage): ffmpeg decoded the whole clip.")
        } catch {
            $errors.Add("$($take.Stage) full decode: $($_.Exception.Message)")
            if ($script:lastCommandStderr -and (Test-Path -LiteralPath $script:lastCommandStderr)) {
                $errors.AddRange([string[]]@(Get-Content -LiteralPath $script:lastCommandStderr -TotalCount 12))
            }
        }
        try {
            Invoke-BatchCommand $ffprobe @('-v', 'error', '-count_packets', '-show_entries',
                'stream=codec_type,codec_name,start_time,duration,nb_read_packets:format=duration', '-of', 'json',
                $take.Clip) -TimeoutSeconds $timeout
            if ((Get-Item -LiteralPath $script:lastCommandStderr).Length -ne 0) { throw 'ffprobe reported media errors.' }
            $probe = Get-Content -LiteralPath $script:lastCommandStdout -Raw | ConvertFrom-Json
            $report.Add((Compare-PublishedMedia $take $probe))
        } catch { $errors.Add("$($take.Stage) metadata: $($_.Exception.Message)") }
    }
    [IO.File]::WriteAllLines((Join-Path $itemPath 'media-probe.txt'), ($report.ToArray() + $errors.ToArray()))
    if ($errors.Count) { throw ($errors -join ' | ') }
    Set-StageOutcome PASS "$($takes.Count) clip(s) fully decoded and checked against journal-backed evidence."
}
