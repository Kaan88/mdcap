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
        $hdrTest = $regression | Where-Object Scope -eq 'hdr'
        Invoke-BatchTest $hdrTest 'r26'
    } else {
        Add-BatchRow 'r26' 'hdr-display' SKIPPED 'this PC only (DESIGN reference hardware)' 0
    }
    foreach ($diskMode in @('low-disk', 'short-scratch', 'enospc')) {
        if ($baseline.Administrator) {
            [void](Invoke-BatchStage 'r26' $diskMode 1 { Invoke-LimitedDisk $diskMode } -Timing)
        } else {
            Add-BatchRow 'r26' $diskMode SKIPPED 'A dedicated VHD requires an elevated token; no elevation was attempted' 0
        }
    }
    [void](Invoke-BatchStage 'r26' 'idle-5min' 5.5 { Measure-ResidentIdle } -Timing)
    [void](Invoke-BatchStage 'r26' 'media-probe' 0.5 { Test-PublishedMedia } -Timing)
    [void](Invoke-BatchStage 'r26' 'edge-playback' 0.5 { Test-EdgePlayback } -Timing)
    [void](Invoke-BatchStage 'r26' 'windows-media-player' 0.5 { Test-WmpPlayback } -Timing)
}

function Invoke-LimitedDisk([string]$Mode) {
    $vhd = Join-Path $itemPath 'scratch.vhd'
    $diskpart = (Get-Command diskpart.exe -ErrorAction Stop).Source
    $token = [guid]::NewGuid().ToString('N')
    $label = 'MD' + $token.Substring(0, 8)
    $mount = Join-Path (Split-Path -Parent $run) ("mdcap-vhd-mount-" + $token)
    if ([IO.DriveInfo]::new([IO.Path]::GetPathRoot($vhd)).AvailableFreeSpace -lt 4GB) {
        Set-StageOutcome SKIPPED 'Less than 4 GiB free on the VHD host volume'
        return
    }
    [IO.Directory]::CreateDirectory($mount) | Out-Null
    $create = Join-Path $itemPath 'diskpart-create.txt'
    $detach = Join-Path $itemPath 'diskpart-detach.txt'
    if (($vhd + $mount) -match '["\r\n]') { throw 'VHD paths contain an unsupported character' }
    [IO.File]::WriteAllLines($create, @(
        "create vdisk file=`"$vhd`" maximum=1536 type=fixed",
        "select vdisk file=`"$vhd`"",
        'attach vdisk', 'create partition primary', "format fs=ntfs quick label=$label",
        "assign mount=`"$mount`"", 'exit'
    ))
    [IO.File]::WriteAllLines($detach, @("select vdisk file=`"$vhd`"", 'detach vdisk', 'exit'))
    try {
        Invoke-BatchCommand $diskpart @('/s', $create) -TimeoutSeconds 120
        if (!((Get-Item -LiteralPath $mount -Force).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'DiskPart did not mount a separate volume. Refusing to fill any disk.'
        }
        if (!(Test-Path -LiteralPath $vhd -PathType Leaf) -or
            [LiveBatchDisk]::VolumeLabel($mount + '\') -ne $label) {
            throw 'The mount does not identify the dedicated batch VHD. Refusing to fill any disk.'
        }
        [IO.File]::WriteAllText((Join-Path $mount 'mdcap-volume-token'), $token)
        $env:MDCAP_R26_VHD = $mount
        $env:MDCAP_R26_VHD_TOKEN = $token
        Invoke-Evidence $Mode 120
    } finally {
        Remove-Item Env:MDCAP_R26_VHD, Env:MDCAP_R26_VHD_TOKEN -ErrorAction SilentlyContinue
        $diskLog = Join-Path $mount "$Mode\recorder.log"
        if (Test-Path -LiteralPath $diskLog -PathType Leaf) {
            Copy-Item -LiteralPath $diskLog -Destination (Join-Path $itemPath 'recorder.log') -ErrorAction Continue
        }
        if (Test-Path -LiteralPath $vhd -PathType Leaf) {
            if ((Get-Item -LiteralPath $mount -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                $mountvol = (Get-Command mountvol.exe -ErrorAction Stop).Source
                try { Invoke-BatchCommand $mountvol @("$mount\", '/D') -TimeoutSeconds 30 } catch {
                    [IO.File]::WriteAllText((Join-Path $itemPath 'unmount-warning.txt'), $_.Exception.Message)
                }
                Invoke-BatchCommand $diskpart @('/s', $detach) -TimeoutSeconds 60
            } else {
                # Creation may have attached the disk before it could assign the mount point.
                try { Invoke-BatchCommand $diskpart @('/s', $detach) -TimeoutSeconds 60 } catch {
                    [IO.File]::WriteAllText((Join-Path $itemPath 'detach-warning.txt'), $_.Exception.Message)
                }
            }
            # Open exclusively before removal. An attached VHD keeps the file locked.
            $unlocked = [IO.File]::Open($vhd, 'Open', 'ReadWrite', 'None')
            $unlocked.Dispose()
            Remove-Item -LiteralPath $vhd
        }
        if (Test-Path -LiteralPath $mount -PathType Container) {
            [IO.Directory]::Delete($mount)
        }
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
    $command = Start-BatchCommand (Join-Path $repo 'target\release\mdcap-app.exe') @('ui', '--open', $id, '--library', $library) -Gui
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
    $resident = Join-Path $repo 'target\release\mdcap.exe'
    $argsBase = @('--instance', $instance)
    $command = Start-BatchCommand $resident ($argsBase + @('--keys', $keys, '--log', (Join-Path $itemPath 'resident.log'),
        '--library', (Join-Path $itemPath 'library'))) -Gui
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

function Test-EdgePlayback {
    $clip = Find-EvidenceClip
    if (!$clip) { Set-StageOutcome SKIPPED 'No published clip'; return }
    $edge = @(
        "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe",
        "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe"
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (!$edge) { Set-StageOutcome SKIPPED 'Microsoft Edge executable unavailable'; return }
    $page = Join-Path $itemPath 'player.html'
    $token = 'MDCAP-PLAYED-' + [guid]::NewGuid().ToString('N')
    $uri = [Net.WebUtility]::HtmlEncode([Uri]::new($clip).AbsoluteUri)
    [IO.File]::WriteAllText($page, @"
<!doctype html><meta charset="utf-8"><title>mdcap playback</title>
<video controls muted autoplay src="$uri"></video>
<script>
const video = document.querySelector('video');
video.ontimeupdate = () => {
    if (video.currentTime > 0.15 && video.videoWidth > 0) document.title = '$token';
};
video.onerror = () => { document.title = 'MDCAP-ERROR-' + video.error.code; };
</script>
"@)
    $command = Start-BatchCommand $edge @(
        "--user-data-dir=$(Join-Path $itemPath 'edge-profile')", '--no-first-run', '--no-default-browser-check',
        '--disable-background-networking', '--autoplay-policy=no-user-gesture-required',
        "--app=$([Uri]::new($page).AbsoluteUri)"
    ) -Gui
    try {
        $browser = Get-GuiProcess $command
        $title = Find-WindowTitle $browser "$token|MDCAP-ERROR-" 25
        [IO.File]::WriteAllText((Join-Path $itemPath 'playback.txt'), $title)
        if ($title -notmatch $token) { throw "Edge video element reported $title" }
        [void]$browser.CloseMainWindow()
    } finally { Stop-BatchCommand $command }
}

function Test-WmpPlayback {
    $clip = Find-EvidenceClip
    if (!$clip) { Set-StageOutcome SKIPPED 'No published clip'; return }
    $player = @(
        "$env:ProgramFiles\Windows Media Player\wmplayer.exe",
        "${env:ProgramFiles(x86)}\Windows Media Player\wmplayer.exe"
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (!$player) { Set-StageOutcome REVIEW 'Legacy WMP unavailable; open the clip in installed Windows Media Player by hand'; return }
    if (Get-Process -Name wmplayer -ErrorAction SilentlyContinue) {
        Set-StageOutcome REVIEW 'An existing WMP session was left alone; verify the clip by hand'
        return
    }
    $command = Start-BatchCommand $player @('/play', $clip) -Gui
    try {
        Start-Sleep -Seconds 4
        if ($command.Process.HasExited -and $command.Process.ExitCode -ne 0) { throw 'Windows Media Player launch failed' }
        [IO.File]::WriteAllText((Join-Path $itemPath 'clip.txt'), $clip)
        Set-StageOutcome REVIEW 'WMP was launched; visually confirm playback and sound if present. See media-probe for independent decode evidence.'
    } finally { Stop-BatchCommand $command }
}
