function Invoke-R26 {
    [void](Invoke-BatchStage 'r26' 'native-10min' 10.5 { Invoke-Evidence 'native' 1200 } -Timing)
    if (Test-BatchLongTakeRequested $Only) {
        [void](Invoke-BatchStage 'r26' 'long-take' 31 { Invoke-Evidence 'long-take' 2220 } -Timing)
    }
    foreach ($point in @('first-flush', 'second-flush', 'steady', 'paused')) {
        [void](Invoke-BatchStage 'r26' $point 0.5 {
            if ($point -eq 'paused' -and !@([LiveBatchAudio]::Endpoints()).Count) {
                Set-StageOutcome SKIPPED 'The paused recovery needs an active render endpoint and AAC evidence.'
            } else { Invoke-Evidence $point 100 }
        } -Timing)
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
        if ($RequestControl -or $baseline.Administrator) {
            [void](Invoke-BatchStage 'r26' $diskMode 1 { Invoke-LimitedDisk $diskMode } -Timing)
        } else {
            Add-BatchRow 'r26' $diskMode SKIPPED 'A dedicated VHD requires an elevated token; no elevation was attempted' 0
        }
    }
    [void](Invoke-BatchStage 'r26' 'idle-10min' 10.5 { Measure-ResidentIdle } -Timing)
    [void](Invoke-BatchStage 'r26' 'media-probe' 4 { Test-PublishedMedia } -Timing)
    if (Test-BatchStageSelected 'r26' 'manual-playback' $Only) {
        $playbackClip = Find-EvidenceClip
        if ($playbackClip) {
            Add-BatchRow 'r26' 'manual-playback' REVIEW "Open on this machine in Edge and Windows Media Player: $playbackClip" 0
        } else { Add-BatchRow 'r26' 'manual-playback' SKIPPED 'No published clip' 0 }
    }
}

function Invoke-DiskEvidence($Entry, [string]$Mode) {
    try {
        $env:MDCAP_R26_VOLUME_GUID = $Entry.VolumeGuid
        $env:MDCAP_R26_VHD_TOKEN = $Entry.Token
        Invoke-Evidence $Mode 120
    } finally {
        Remove-Item Env:MDCAP_R26_VOLUME_GUID, Env:MDCAP_R26_VHD_TOKEN -ErrorAction SilentlyContinue
        $diskLog = $Entry.VolumeGuid + "$Mode\recorder.log"
        if (Test-Path -LiteralPath $diskLog -PathType Leaf) {
            Copy-Item -LiteralPath $diskLog -Destination (Join-Path $itemPath 'recorder.log')
        }
    }
}

function Get-RemoteDiskFixture([string]$Json, [string]$Mode) {
    # Windows PowerShell 5.1 emits the decoded array as one pipeline object.
    $decoded = ConvertFrom-Json -InputObject $Json
    $matches = @(foreach ($row in $decoded) {
        if ($row.Mode -eq $Mode) { $row }
    })
    if ($matches.Count -ne 1) {
        throw "Expected one remote VHD fixture for $Mode; found $($matches.Count)."
    }
    return $matches[0]
}

function Invoke-LimitedDisk([string]$Mode) {
    if ($RequestControl) {
        $fixtures = Join-Path $RequestControl 'storage\ready.json'
        $entry = Get-RemoteDiskFixture ([IO.File]::ReadAllText($fixtures)) $Mode
        if (!$entry.VolumeGuid) {
            if ($entry.Status -notin 'ERROR','SKIPPED' -or !$entry.Reason) { throw "Invalid remote VHD setup result for $Mode." }
            Set-StageOutcome $entry.Status $entry.Reason
            return
        }
        Invoke-DiskEvidence $entry $Mode
        return
    }
    if ([IO.DriveInfo]::new([IO.Path]::GetPathRoot($run)).AvailableFreeSpace -lt 5GB) {
        Set-StageOutcome SKIPPED 'Less than 5 GiB free on the VHD host volume'
        return
    }
    try {
        $entry = New-BatchDiskFixture $run $Mode {
            param($Fixture)
            if ($Fixture -notin $journalState.Vhds) { $journalState.Vhds = @($journalState.Vhds) + $Fixture }
            Write-BatchJournal $run $journalState
        } {
            param($Spec)
            Invoke-BatchCommand (Join-Path $env:SystemRoot 'System32\diskpart.exe') @('/s', $Spec) -TimeoutSeconds 120
        }
        Invoke-DiskEvidence $entry $Mode
    } finally {
        foreach ($entry in $journalState.Vhds | Where-Object Mode -eq $Mode) { Clear-BatchVhd $run $entry }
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
        foreach ($i in 0..120) {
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
            if ($i -in 0, 120) {
                $threads[$i] = Get-IdleThreadSample $processes
            }
        }
        $samples | Export-Csv -LiteralPath (Join-Path $itemPath 'idle-samples.csv') -NoTypeInformation
        $threadRows = @(Compare-IdleThreadSamples $threads[0] $threads[120])
        $threadRows | Export-Csv -LiteralPath (Join-Path $itemPath 'idle-threads.csv') -NoTypeInformation
        $summary = [System.Collections.Generic.List[string]]::new()
        $miss = [System.Collections.Generic.List[string]]::new()
        $review = [System.Collections.Generic.List[string]]::new()
        $hdrPossible = $baseline.Displays -is [string] -or !$baseline.Displays -or
            @($baseline.Displays | Where-Object { $_.Hdr -notin 'unsupported', 'off (supported)', 'advanced color off' }).Count -gt 0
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
            $early = @($series.Group | Select-Object -First 12 | ForEach-Object PrivateBytes | Sort-Object)
            $late = @($series.Group | Select-Object -Last 12 | ForEach-Object PrivateBytes | Sort-Object)
            $growth = ($late[5] + $late[6] - $early[5] - $early[6]) / 2
            $summary.Add("$($series.Name) private-byte growth (last vs first minute median) = $growth bytes.")
            if ($cpu -gt 0) { $miss.Add("$($series.Name) used CPU during the 10 min idle sample") }
            if ($growth -gt 1MB) { $miss.Add("$($series.Name) grew more than 1 MiB during the idle sample") }
            if ($series.Name -eq 'standby' -and $hdrPossible) {
                $review.Add('HDR or unknown display state: standby peak is reported separately from the 10 MB no-GPU budget')
            } elseif ($peak -ge 10000000) {
                $miss.Add("$($series.Name) reached the 10 MB no-GPU private-memory ceiling")
            }
            if (!$counted.Count -or $counted.Count -ne $processThreads.Count -or $endedCount) {
                $review.Add("$($series.Name) wakeup proxy is incomplete; see idle-threads.csv")
            }
        }
        foreach ($boundary in 0, 120) {
            if ($threads[$boundary].CounterError) {
                $summary.Add("Boundary $boundary counter query failed: $($threads[$boundary].CounterError)")
            }
        }
        $summary.Add('Context switches are a wakeup proxy. The observed total excludes threads born and gone entirely between the snapshots, exited threads without final counters, and threads with unavailable, reset or unverifiable counters. Zero observed switches does not imply zero wakeups.')
        [IO.File]::WriteAllLines((Join-Path $itemPath 'idle.txt'), $summary)
        Invoke-BatchCommand $resident ($argsBase + '--quit') -TimeoutSeconds 10
        if (!$command.Process.WaitForExit(10000) -or $command.Process.ExitCode -ne 0) { throw 'Resident did not exit cleanly.' }
        if ($miss.Count) { throw ($miss -join '; ') }
        $review.Add('Endpoint snapshots cannot establish the wakeup budget; see idle.txt')
        Set-StageOutcome REVIEW ($review -join '; ')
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
    # ffprobe rounds to microseconds. Allow sub-millisecond scale/edit rounding.
    $tolerance = [decimal]0.0005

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
        $result[$kind] = [pscustomobject]@{
            Packets = $packets; Duration = $observedSpan; IndexedDuration = $indexedSpan
            Start = $observedStart; End = $observedEnd
        }
    }
    # The journal stores ceil(latest presentation end in ms), including leading
    # empty edits. ffprobe format.duration can instead start at the first packet.
    $indexedEnd = ($expected | ForEach-Object { [long]$_.end_100ns } | Measure-Object -Maximum).Maximum
    if ([Math]::Ceiling([decimal]$indexedEnd / 10000) -ne [long]$first.journal_duration_ms) {
        throw "The index presentation end does not agree with Finished journal duration $journalDuration s."
    }
    $latest = ($result.Values | Measure-Object End -Maximum).Maximum
    $earliest = ($result.Values | Measure-Object Start -Minimum).Minimum
    if ($latest -gt $journalDuration + $tolerance -or $latest -lt $journalDuration - 0.001 - $tolerance) {
        throw "Latest ffprobe presentation end $latest s differs from journal duration $journalDuration s after millisecond rounding."
    }
    if ([Math]::Abs($movieDuration - $latest) -gt $tolerance -and
        [Math]::Abs($movieDuration - ($latest - $earliest)) -gt $tolerance) {
        throw "ffprobe format duration $movieDuration s disagrees with its stream presentation end $latest s or media span $($latest - $earliest) s."
    }
    $av = if ($result.ContainsKey('audio')) {
        $difference = $result.video.Duration - $result.audio.Duration
        $indexed = $result.video.IndexedDuration - $result.audio.IndexedDuration
        if ([Math]::Abs($difference - $indexed) -gt $tolerance) {
            throw "Video minus audio duration $difference s differs from indexed A/V duration difference $indexed s."
        }
        "audio span $($result.audio.Duration) s, $($result.audio.Packets) packets; video-minus-audio duration $difference s (index $indexed s)"
    } elseif ($Take.Stage -eq 'paused') {
        throw 'The sound-enabled paused recovery has no AAC track for A/V comparison.'
    } else { 'A/V duration difference unavailable; the take has no audio track' }
    "$($Take.Stage) capture $($first.capture_id): $bytes bytes; ffprobe format $movieDuration s, presentation end $latest s (journal $journalDuration s); video span $($result.video.Duration) s, $($result.video.Packets) packets; $av."
}

function Get-FullDecodeErrors([string[]]$Log) {
    foreach ($line in $Log) {
        if ($line.Trim() -and $line -notmatch '^\[null @ [0-9a-fx]+\] Application provided invalid, non monotonically increasing dts to muxer in stream 0: (-?\d+) >= \1\s*$') {
            $line
        }
    }
}

function Get-PublishedMediaProducers($Completed) {
    $producers = 'native-10min', 'long-take', 'first-flush', 'second-flush', 'steady', 'paused', 'hdr-display'
    foreach ($row in $Completed) {
        if ($row.Phase -eq 'r26' -and $row.Item -in $producers -and $row.Status -in 'PASS','REVIEW') { $row.Item }
    }
}

function Test-PublishedMedia {
    $report = [System.Collections.Generic.List[string]]::new()
    $errors = [System.Collections.Generic.List[string]]::new()
    $producers = @(Get-PublishedMediaProducers $rows)
    if (!$producers.Count) { Set-StageOutcome SKIPPED 'No successful media producer in this run'; return }
    $takes = @(foreach ($stage in $producers) {
        $take = Get-PublishedTake $stage
        if (!$take) { $errors.Add("$stage completed but its clip or manifest is missing.") }
        else { $take }
    })
    $ffmpeg = Get-BatchTool 'ffmpeg'
    $ffprobe = Get-BatchTool 'ffprobe'
    if (!$ffmpeg -or !$ffprobe) {
        if ($errors.Count) { throw ($errors -join ' | ') }
        Set-StageOutcome SKIPPED 'Full media verification requires ffmpeg and ffprobe'
        return
    }
    foreach ($take in $takes) {
        $timeout = if ($take.Stage -eq 'long-take') { 2700 } else { 1200 }
        $script:lastCommandStderr = $null
        try {
            $audioMap = if ($take.Stage -eq 'paused') { '0:a:0' } else { '0:a?' }
            Invoke-BatchCommand $ffmpeg @('-nostdin', '-v', 'error', '-xerror', '-err_detect', 'explode',
                '-hwaccel', 'none', '-i', $take.Clip, '-map', '0:v:0', '-map', $audioMap,
                '-fps_mode:v', 'passthrough', '-enc_time_base:v', 'demux', '-f', 'null', '-') -TimeoutSeconds $timeout
            $decodeLog = @(Get-Content -LiteralPath $script:lastCommandStderr)
            if (@(Get-FullDecodeErrors $decodeLog).Count) { throw 'ffmpeg reported decode or demux errors.' }
            $report.Add("$($take.Stage): ffmpeg decoded the whole clip.")
            if ($decodeLog.Count) { $report.Add("$($take.Stage): retained null-output DTS diagnostics in stderr.") }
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
