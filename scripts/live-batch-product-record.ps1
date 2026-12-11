function Get-ProductRecordJournal([string]$Path) {
    if (Test-Path -LiteralPath $Path -PathType Leaf) {
        Get-Content -LiteralPath $Path -Encoding UTF8 | ForEach-Object { ,($_ -split "`t") }
    }
}

# How many recording picks the resident log shows were started by this route and mode.
# The resident writes two lines for a start (crates/mdcap/src/sys/resident.rs, pinned by its
# test `the_record_log_lines_are_the_ones_the_live_batch_reads`):
#   "<source>: record key: start"            the decision for a press ("menu" or "hotkey")
#   "record: pick dispatched (<mode>)"       the pick went to the capture helper
# A press that first has to ask an unknown recorder logs "ask the recorder first" and its
# dispatch follows when the recorder answers. A press that stops a take logs "stop" and is
# never counted as a start.
function Get-ProductRecordStarts([string[]]$Log, [string]$Route, [string]$Mode) {
    $decided = [regex]::Escape($Route) + ': record key: (start|ask the recorder first)$'
    $dispatched = 'record: pick dispatched \(' + [regex]::Escape($Mode) + '\)$'
    $presses = @($Log | Where-Object { $_ -match $decided }).Count
    $picks = @($Log | Where-Object { $_ -match $dispatched }).Count
    [Math]::Min($presses, $picks)
}

function Get-ProductRecordStandby([string]$Resident, [string]$Name) {
    $statusPath = Join-Path $itemPath "$Name-status.txt"
    Invoke-BatchCommand $Resident @('--status', $statusPath)
    $status = Get-Content -LiteralPath $statusPath -Raw
    $standby = [regex]::Match($status, '(?m)^standby_pid=([1-9]\d*)\r?$')
    if ($status -notmatch '(?m)^standby=ready\r?$' -or !$standby.Success) {
        throw "Expected a ready standby helper. See $Name-status.txt."
    }
    return [int]$standby.Groups[1].Value
}

function Get-ProductRecorders([int]$SessionId, [string]$App, [string]$Library) {
    $root = $null
    foreach ($process in Get-CimInstance Win32_Process -Filter "Name='mdcap-app.exe' AND SessionId=$SessionId" -ErrorAction Stop) {
        if ($process.SessionId -ne $SessionId) { continue }
        if (!$process.ExecutablePath) { throw "Cannot identify mdcap-app PID $($process.ProcessId)." }
        if ($process.ExecutablePath -ne $App) { continue }
        if (!$process.CommandLine) { throw "Cannot read the arguments of mdcap-app PID $($process.ProcessId)." }
        $words = [LiveBatchArguments]::Parse($process.CommandLine)
        if ($words.Count -ne 4 -or $words[1] -cne 'record' -or $words[2] -cne '--library') { continue }
        if (!$root) { $root = [LiveBatchTree]::CanonicalDirectory($Library) }
        if ([LiveBatchTree]::CanonicalDirectory($words[3]) -eq $root) { $process }
    }
}

# The main window processes of this session, executable and library. A launch that reached an
# open window has already exited, so a live `ui` process is a window's owner. Its command line
# names only what it was first opened with.
function Get-ProductMainWindows([int]$SessionId, [string]$App, [string]$Library) {
    $root = [LiveBatchTree]::CanonicalDirectory($Library)
    foreach ($process in Get-CimInstance Win32_Process -Filter "Name='mdcap-app.exe' AND SessionId=$SessionId" -ErrorAction Stop) {
        if ($process.SessionId -ne $SessionId -or $process.ExecutablePath -ne $App -or !$process.CommandLine) { continue }
        $words = [LiveBatchArguments]::Parse($process.CommandLine)
        if ($words.Count -lt 2 -or $words[1] -cne 'ui') { continue }
        $given = $null
        for ($i = 2; $i + 1 -lt $words.Count; $i += 2) {
            if ($words[$i] -ceq '--library') { $given = $words[$i + 1] }
        }
        if (!$given -or [LiveBatchTree]::CanonicalDirectory($given) -eq $root) { $process }
    }
}

# The capture a main window says it shows: the `selected=` line of its per-PID status file.
# Null while nothing is loaded (`selected=-`) or when the file is absent or being replaced.
function Get-ProductMainWindowSelection([string]$Library, [int]$ProcessId) {
    $path = Join-Path (Join-Path $Library 'log') "main-window-$ProcessId.txt"
    try { $text = [IO.File]::ReadAllText($path) } catch { return $null }
    $selected = [regex]::Match($text, '(?m)^selected=(\d{20}-[a-f0-9]{16})\r?$')
    if ($selected.Success) { $selected.Groups[1].Value }
}

# Wait until exactly one live main window owns the library and its status file names the
# expected capture. Returns that window's process. Status files of processes that are not
# live main windows are ignored.
function Wait-ProductMainWindowSelection([int]$SessionId, [string]$App, [string]$Library, [string]$Expected, [int]$TimeoutMs = 15000) {
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        $windows = @(Get-ProductMainWindows $SessionId $App $Library)
        $seen = @($windows | ForEach-Object {
            $selection = Get-ProductMainWindowSelection $Library $_.ProcessId
            "PID $($_.ProcessId) selected=$(if ($selection) { $selection } else { '-' })"
        })
        if ($windows.Count -eq 1 -and (Get-ProductMainWindowSelection $Library $windows[0].ProcessId) -ceq $Expected) {
            return $windows[0]
        }
        if ($deadline.ElapsedMilliseconds -ge $TimeoutMs) {
            $found = if ($seen.Count) { $seen -join '; ' } else { 'no main window' }
            throw "Expected one main window showing $Expected. Found $found."
        }
        Start-Sleep -Milliseconds 100
    }
}

function Stop-ProductRecordResident($Process, [int]$SessionId, [string]$Resident, [string]$App, [string]$Library, [string]$ResidentLog) {
    while ($true) {
        if (!$Process.HasExited) {
            try {
                Invoke-BatchCommand $Resident @('--quit')
                if (!$Process.WaitForExit(5000)) { throw "Resident PID $($Process.Id) has not exited." }
            } catch {
                if (!$Process.HasExited) { Write-Warning $_.Exception.Message }
            }
        }
        $recorders = @(Get-ProductRecorders $SessionId $App $Library)
        if ($Process.HasExited -and !$recorders.Count) { return }
        if ($recorders.Count) {
            Write-Host "Stop any active take in recorder PID(s) $($recorders.ProcessId -join ', ') using the recording bar, then wait for the recorder to exit."
        } else {
            Write-Host "Cancel any open picker or wait for publishing in the mdcap session for resident PID $($Process.Id)."
        }
        if (Test-Path -LiteralPath $ResidentLog -PathType Leaf) {
            $accepted = Get-Content -LiteralPath $ResidentLog -ErrorAction SilentlyContinue |
                Select-String 'capture done: id=\S+ outcome=recording-started' |
                Select-Object -Last 1
            if ($accepted) { Write-Host "Last accepted take in the resident log $($accepted.Line)" }
        }
        if ((Read-Host 'Press Enter after stopping or cancelling to retry graceful quit, or type abort if cleanup is blocked') -eq 'abort') {
            throw "Could not verify shutdown of resident PID $($Process.Id) and its default recorder."
        }
    }
}

function Confirm-ProductRecordCase([string]$Name) {
    $observed = Read-Host 'Wait for rearm and any expected copy. Leave the automatic editor open. Type failed if the requested Stop failed, otherwise press Enter'
    if ($observed -eq 'failed') { throw "$Name did not stop by the requested control." }
}

function Invoke-ProductRecordWithCleanup([scriptblock]$Action, [scriptblock]$Cleanup) {
    $failed = $false
    try { & $Action }
    catch {
        $failed = $true
        throw
    } finally {
        try { & $Cleanup }
        catch {
            if (!$failed) { throw }
            Write-Warning "Product recording cleanup failed after the first error. $($_.Exception.Message)"
        }
    }
}

function Invoke-ProductRecordRoute {
    if ($env:MDCAP_TEST_ARGS) { throw 'Clear MDCAP_TEST_ARGS for the product route.' }
    $root = Join-Path $env:LOCALAPPDATA 'mdcap\library'
    $journal = Join-Path $root 'journal.txt'
    $videos = [Environment]::GetFolderPath([Environment+SpecialFolder]::MyVideos, 'DoNotVerify')
    if (!$videos) { throw 'The disposable profile has no Videos known folder.' }
    $exports = Join-Path $videos 'Screen Recordings'
    if ((Test-Path -LiteralPath $root) -or (Test-Path -LiteralPath $exports)) {
        throw 'The product route requires a fresh disposable profile with no mdcap library or Screen Recordings directory.'
    }
    $ffmpeg = Get-BatchTool 'ffmpeg'
    $ffprobe = Get-BatchTool 'ffprobe'
    if (!$ffmpeg -or !$ffprobe) { throw 'The product route requires ffmpeg and ffprobe.' }

    $resident = Join-Path $targetDir 'release\mdcap.exe'
    $app = Join-Path $targetDir 'release\mdcap-app.exe'
    $residentLog = Join-Path $env:LOCALAPPDATA 'mdcap\log\resident.log'
    $cases = @(
        @{ Name = 'tray-region-bar'; Count = 1; Route = 'menu'; Mode = 'record'; Steps = 'Use tray Record, drag a region in the picker and accept. Stop with the bar.' }
        @{ Name = 'key-window-key'; Count = 1; Route = 'hotkey'; Mode = 'record'; Steps = 'Press the configured Record hotkey, choose a window and accept. Stop by physically pressing the same key again.' }
        @{ Name = 'tray-display-tray'; Count = 1; Route = 'menu'; Mode = 'record'; Steps = 'Use tray Record, choose a display and accept. Stop with the native tray menu.' }
        @{ Name = 'last-region'; Count = 1; Route = 'hotkey'; Mode = 'record-last-region'; Steps = 'Press the configured RecordLastRegion hotkey, confirm the screenshot region was restored, then accept and stop.' }
        @{ Name = 'cancel'; Count = 0; Route = 'menu'; Mode = 'record'; Steps = 'Use tray Record and press Escape before Accept.' }
        @{ Name = 'back-to-back'; Count = 2; Route = 'menu'; Mode = 'record'; Steps = 'Use tray Record for two takes. As soon as the first Stop finishes, start the second without waiting for the first editor or copy. Leave the second editor open.' }
    )

    $sessionId = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $process = Start-Process -FilePath $resident -PassThru -WindowStyle Hidden
    Invoke-ProductRecordWithCleanup {
        Write-Host 'Use the checklist in docs/live-batch.md. Start and stop from the tray or physical hotkeys as prompted.'
        [void](Read-Host 'Verify the configured keys are held and take the baseline region screenshot before continuing')
        $standby = Get-ProductRecordStandby $resident 'baseline'
        foreach ($case in $cases) {
            $name = $case.Name
            $before = @(Get-ProductRecordJournal $journal | ForEach-Object { $_[1] })
            $oldCopies = @(Get-ChildItem -LiteralPath $exports -Filter '*.mp4' -File -ErrorAction SilentlyContinue |
                ForEach-Object FullName)
            $oldLogCount = @(Get-Content -LiteralPath $residentLog).Count
            Write-Host "[$name] $($case.Steps)"
            Confirm-ProductRecordCase $name

            $nextStandby = Get-ProductRecordStandby $resident $name
            if ($nextStandby -eq $standby) { throw "$name did not start a fresh standby helper." }
            $oldPicker = Get-Process -Id $standby -ErrorAction SilentlyContinue
            if ($oldPicker -and $oldPicker.ProcessName -eq 'mdcap-app' -and !$oldPicker.WaitForExit(2000)) {
                throw "$name left the previous picker running."
            }
            $standby = $nextStandby
            $log = @(Get-Content -LiteralPath $residentLog | Select-Object -Skip $oldLogCount)
            $log | Set-Content -LiteralPath (Join-Path $itemPath "$name-resident.log") -Encoding UTF8
            $starts = Get-ProductRecordStarts $log $case.Route $case.Mode
            if ($starts -ne [Math]::Max(1, $case.Count)) {
                throw "$name did not log the expected start route ($starts found)."
            }
            if ($name -eq 'key-window-key' -and !($log -match 'hotkey: record key: stop$')) {
                throw 'The second key press was not logged as a Stop.'
            }
            if ($name -eq 'tray-display-tray' -and !($log -match 'menu: stop recording$')) {
                throw 'The tray Stop was not dispatched.'
            }
            if ($name -eq 'key-window-key') {
                $keys = @($log | Select-String 'hotkey: (\S+)$' | ForEach-Object { $_.Matches[0].Groups[1].Value })
                if ($keys.Count -ne 2 -or $keys[0] -ne $keys[1]) {
                    throw 'Expected the same record hotkey for Start and Stop.'
                }
            }
            if ($name -eq 'tray-display-tray' -and !($log -match 'menu: shown for \d+ ms, chose 110$')) {
                throw 'The native menu did not report Stop recording.'
            }
            $rows = @(Get-ProductRecordJournal $journal)
            $created = @($rows | Where-Object { $_[0] -eq 'created' -and $_[3] -eq 'recording' -and $_[1] -notin $before })
            $copies = @(Get-ChildItem -LiteralPath $exports -Filter '*.mp4' -File -ErrorAction SilentlyContinue |
                Where-Object { $_.FullName -notin $oldCopies })
            if ($created.Count -ne $case.Count -or $copies.Count -ne $case.Count) {
                throw "$name expected $($case.Count) new recordings and Videos copies. Found $($created.Count) and $($copies.Count)."
            }
            if (!$case.Count) {
                if (!($log -match 'capture done: id=- outcome=cancelled')) {
                    throw 'The cancelled picker did not report Done(Cancelled).'
                }
                continue
            }

            $exportsSeen = @()
            foreach ($entry in $created) {
                $id = $entry[1]
                if ($id -notmatch '^\d{20}-[a-f0-9]{16}$' -or
                    !($log -match "capture done: id=$id outcome=recording-started")) {
                    throw "$name did not report the reserved ID $id."
                }
                $take = @($rows | Where-Object { $_[1] -eq $id })
                $finished = @($take | Where-Object { $_[0] -eq 'finished' })
                $exported = @($take | Where-Object { $_[0] -eq 'exported' })
                $clips = @(Get-ChildItem -LiteralPath $root -Recurse -Filter 'clip.mp4' -File |
                    Where-Object { $_.Directory.Name -match "^\d{6}-$id$" })
                if ($finished.Count -ne 1 -or $exported.Count -ne 1 -or $clips.Count -ne 1 -or
                    @($take | Where-Object { $_[0] -eq 'deleted' }).Count) {
                    throw "$id did not have exactly one finished clip and one completed copy."
                }
                $clip = $clips[0].FullName
                if ([int64]$finished[0][2] -le 0 -or [int64]$finished[0][3] -ne $clips[0].Length) {
                    throw "$id has a zero duration or a clip size that disagrees with Finished."
                }
                $copy = $exported[0][2].Replace('\\', '\')
                if ($copy -in $exportsSeen -or $copy -notin $copies.FullName -or
                    (Get-FileHash -LiteralPath $clip).Hash -ne (Get-FileHash -LiteralPath $copy).Hash) {
                    throw "The Videos copy for $id is missing, shared with another ID, or differs from the library clip."
                }
                $exportsSeen += $copy
                Invoke-BatchCommand $ffprobe @('-v', 'error', '-select_streams', 'v:0',
                    '-show_entries', 'stream=codec_name', '-of', 'default=nw=1', $clip)
                if ((Get-Content -LiteralPath $script:lastCommandStdout -Raw) -notmatch '(?m)^codec_name=h264\r?$') {
                    throw "$id has no H.264 video stream."
                }
                Invoke-BatchCommand $ffmpeg @('-nostdin', '-v', 'error', '-xerror', '-err_detect', 'explode', '-i', $clip,
                    '-map', '0:v:0', '-map', '0:a?', '-f', 'null', '-')
                "$name $id $clip -> $copy" | Add-Content -LiteralPath (Join-Path $itemPath 'verified-clips.txt') -Encoding UTF8
            }

            # The window that already shows an earlier take is reused for a later one. Its
            # command line still names the take it was opened with, so the selection is read
            # from the status file the window publishes, not from its arguments.
            $latestId = $created[-1][1]
            $editor = Wait-ProductMainWindowSelection $sessionId $app $root $latestId
            "pid=$($editor.ProcessId) selected=$latestId opened-with=$($editor.CommandLine)" |
                Set-Content -LiteralPath (Join-Path $itemPath "$name-editor.txt") -Encoding UTF8
        }
        [void](Read-Host 'Take the post-recording screenshot, complete the remaining hand checks and close the editors')
        Set-StageOutcome REVIEW 'Verified start logs, standby rearm, recording IDs, MP4 decode, Videos copies and the selection published by the main window. Stop effectiveness by source is an operator observation. Record focus, controls, playback and lifecycle hand checks.'
    } {
        try {
            Stop-ProductRecordResident $process $sessionId $resident $app $root $residentLog
        } finally { $process.Dispose() }
    }
}
