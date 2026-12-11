# The product recording route: the default resident, its tray and hotkeys, driven without an
# operator (live-batch-product-drive.ps1) or, with -Interactive, by one.
. (Join-Path $PSScriptRoot 'live-batch-product-drive.ps1')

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

# Quit the resident and see its recorder gone. Unattended, nobody is asked: see
# Stop-ProductRecordUnattended. With -Interactive an operator stops what is still running.
function Stop-ProductRecordResident($Process, [int]$SessionId, [string]$Resident, [string]$App, [string]$Library, [string]$ResidentLog, [switch]$Interactive, $Suspended, $Known = $null) {
    if (!$Interactive) {
        Stop-ProductRecordUnattended $Process $SessionId $Resident $App $Library $Suspended -Known $Known
        return
    }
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


# The assertions on what a take-producing case left behind: the start route in the log, the
# reserved IDs, one finished clip and one byte-identical Videos copy per take, a full decode,
# and the main window showing the newest take.
function Assert-ProductTakes($Case, [string[]]$Log, $Rows, $Created, $Copies, [string]$Root, [string]$App, [int]$SessionId, [string]$Ffprobe, [string]$Ffmpeg) {
    $name = $Case.Name
    $exportsSeen = @()
    foreach ($entry in $Created) {
        $id = $entry[1]
        if ($id -notmatch '^\d{20}-[a-f0-9]{16}$' -or
            !($Log -match "capture done: id=$id outcome=recording-started")) {
            throw "$name did not report the reserved ID $id."
        }
        $take = @($Rows | Where-Object { $_[1] -eq $id })
        $finished = @($take | Where-Object { $_[0] -eq 'finished' })
        $exported = @($take | Where-Object { $_[0] -eq 'exported' })
        $clips = @(Get-ChildItem -LiteralPath $Root -Recurse -Filter 'clip.mp4' -File |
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
        if ($copy -in $exportsSeen -or $copy -notin $Copies.FullName -or
            (Get-FileHash -LiteralPath $clip).Hash -ne (Get-FileHash -LiteralPath $copy).Hash) {
            throw "The Videos copy for $id is missing, shared with another ID, or differs from the library clip."
        }
        $exportsSeen += $copy
        Invoke-BatchCommand $Ffprobe @('-v', 'error', '-select_streams', 'v:0',
            '-show_entries', 'stream=codec_name', '-of', 'default=nw=1', $clip)
        if ((Get-Content -LiteralPath $script:lastCommandStdout -Raw) -notmatch '(?m)^codec_name=h264\r?$') {
            throw "$id has no H.264 video stream."
        }
        Invoke-BatchCommand $Ffmpeg @('-nostdin', '-v', 'error', '-xerror', '-err_detect', 'explode', '-i', $clip,
            '-map', '0:v:0', '-map', '0:a?', '-f', 'null', '-')
        "$name $id $clip -> $copy" | Add-Content -LiteralPath (Join-Path $itemPath 'verified-clips.txt') -Encoding UTF8
    }

    # The window that already shows an earlier take is reused for a later one. Its
    # command line still names the take it was opened with, so the selection is read
    # from the status file the window publishes, not from its arguments.
    $latestId = $Created[-1][1]
    $editor = Wait-ProductMainWindowSelection $SessionId $App $Root $latestId
    "pid=$($editor.ProcessId) selected=$latestId opened-with=$($editor.CommandLine)" |
        Set-Content -LiteralPath (Join-Path $itemPath "$name-editor.txt") -Encoding UTF8
}

# The log lines a case's start and stop must have left, by the case's route.
function Assert-ProductRoute($Case, [string[]]$Log) {
    $name = $Case.Name
    $starts = Get-ProductRecordStarts $Log $Case.Route $Case.Mode
    if ($starts -ne [Math]::Max(1, $Case.Count)) {
        throw "$name did not log the expected start route ($starts found)."
    }
    $stop = if ($Case.PSObject.Properties['Stop']) { $Case.Stop } else { '' }
    if ($stop -eq 'key') {
        if (!($Log -match 'hotkey: record key: stop$')) { throw 'The second key press was not logged as a Stop.' }
        $keys = @($Log | Select-String 'hotkey: (\S+)$' | ForEach-Object { $_.Matches[0].Groups[1].Value })
        if ($keys.Count -ne 2 -or $keys[0] -ne $keys[1]) { throw 'Expected the same record hotkey for Start and Stop.' }
    }
    if ($stop -eq 'menu') {
        if (!($Log -match 'menu: stop recording$')) { throw 'The tray Stop was not dispatched.' }
        if (!($Log -match 'menu: shown for \d+ ms, chose 110$')) { throw 'The native menu did not report Stop recording.' }
    }
    if ($Case.Route -eq 'menu' -and !($Log -match 'menu: shown for \d+ ms, chose 104$')) {
        throw "$name`: the native menu did not report Record."
    }
}

function Invoke-ProductRecordRoute([switch]$Interactive) {
    if ($env:MDCAP_TEST_ARGS) { throw 'Clear MDCAP_TEST_ARGS for the product route.' }
    # The run is in a real profile. It starts only where mdcap has no library and no Videos
    # copies yet, journals what it is about to create before creating it, and removes exactly
    # that at the end (live-batch-product-profile.ps1). A killed run is cleaned by -Restore.
    $local = Join-Path $env:LOCALAPPDATA 'mdcap'
    $roaming = Join-Path $env:APPDATA 'mdcap'
    $root = Join-Path $local 'library'
    $journal = Join-Path $root 'journal.txt'
    $videos = [Environment]::GetFolderPath([Environment+SpecialFolder]::MyVideos, 'DoNotVerify')
    if (!$videos) { throw 'The profile has no Videos known folder.' }
    $exports = Join-Path $videos 'Screen Recordings'
    if ((Test-Path -LiteralPath $root) -or (Test-Path -LiteralPath $exports)) {
        throw 'The product route starts only in a profile with no mdcap library and no Videos\Screen Recordings folder: it never mixes its takes with existing ones.'
    }
    $pictures = [Environment]::GetFolderPath([Environment+SpecialFolder]::MyPictures, 'DoNotVerify')
    $screens = if ($pictures) { Join-Path $pictures 'Screenshots' } else { Join-Path $local 'no-pictures-folder' }
    $screensBefore = @(if ([IO.Directory]::Exists($screens)) { [IO.Directory]::GetFiles($screens) | ForEach-Object { [IO.Path]::GetFileName($_) } })
    $ffmpeg = Get-BatchTool 'ffmpeg'
    $ffprobe = Get-BatchTool 'ffprobe'
    if (!$ffmpeg -or !$ffprobe) { throw 'The product route requires ffmpeg and ffprobe.' }

    $resident = Join-Path $targetDir 'release\mdcap.exe'
    $app = Join-Path $targetDir 'release\mdcap-app.exe'
    $residentLog = Join-Path $env:LOCALAPPDATA 'mdcap\log\resident.log'
    $keysFile = Join-Path $roaming 'keys.txt'
    $ledger = New-ProductProfileJournal $local $roaming $root $exports $screens
    $iconsBefore = @(Get-ProductIconEntries | ForEach-Object Name)
    $script:ProductJournalSink = {
        param($product)
        $state = Get-Variable -Name journalState -ValueOnly -ErrorAction SilentlyContinue
        if ($state) {
            $state | Add-Member -NotePropertyName Product -NotePropertyValue $product -Force
            Write-BatchJournal $run $state
        }
    }
    Save-ProductJournal $ledger
    if (!$Interactive -and !(Test-Path -LiteralPath $keysFile)) {
        # Without a key table there is no record-last-region key, and Windows owns Win+Shift+R
        # until the takeover: give every driven mode a key that registers. The file is in the
        # journal before it exists and is removed afterwards if its bytes are still these.
        $keyBytes = [Text.Encoding]::UTF8.GetBytes((Get-ProductDefaultKeys) + "`r`n")
        Add-ProductJournalFile $ledger 'keys' $keysFile ([string]$keyBytes.Length) (Get-ProductBytesHash $keyBytes)
        Save-ProductJournal $ledger
        [void][IO.Directory]::CreateDirectory($roaming)
        [IO.File]::WriteAllBytes($keysFile, $keyBytes)
        "wrote $keysFile" | Set-Content -LiteralPath (Join-Path $itemPath 'keys-written.txt') -Encoding UTF8
    }
    # mdcap copies nothing out of the library and changes nothing in Windows without an
    # explicit record in settings.txt. The route states the three records before the resident
    # starts: without them no Videos copy would be made, and on a profile with no trace of
    # mdcap the resident would write its new-installation choices, the key takeover and the
    # Run entry among them. The file is new to the profile snapshot above, so the cleanup
    # removes it whatever mdcap has added to it since.
    $settingsFile = Join-Path $roaming 'settings.txt'
    if (Test-Path -LiteralPath $settingsFile) {
        $gaps = @(Get-ProductSettingsGaps ([IO.File]::ReadAllText($settingsFile)))
        if ($gaps.Count) {
            throw "The product route needs these records in $settingsFile (it does not edit a settings file that is already there): $($gaps -join ', ')."
        }
    } else {
        $tableBytes = if (Test-Path -LiteralPath $keysFile) { [IO.File]::ReadAllBytes($keysFile) } else { $null }
        [void][IO.Directory]::CreateDirectory($roaming)
        [IO.File]::WriteAllBytes($settingsFile, (Get-ProductSettingsSeed $tableBytes))
        "wrote $settingsFile" | Set-Content -LiteralPath (Join-Path $itemPath 'settings-written.txt') -Encoding UTF8
    }
    $cases = @(Get-ProductRecordCases)

    $sessionId = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $process = Start-Process -FilePath $resident -PassThru -WindowStyle Hidden
    try {
        Add-ProductJournalProcess $ledger 'resident' ([uint32]$process.Id) ([long](Get-ProductProcessCreated ([uint32]$process.Id)))
        Save-ProductJournal $ledger
    } catch { Write-Warning "The resident could not be journalled. $($_.Exception.Message)" }
    # The driver is made inside the action; the cleanup reads it from here.
    $state = @{ Driver = $null }
    Invoke-ProductRecordWithCleanup {
        if ($Interactive) {
            Write-Host 'Use the checklist in docs/live-batch.md. Start and stop from the tray or physical hotkeys as prompted.'
            [void](Read-Host 'Verify the configured keys are held before continuing')
            $standby = Get-ProductRecordStandby $resident 'baseline'
        } else {
            [void](Wait-ProductStep 'the resident window' 20000 {
                @([LiveBatchInput]::WindowsTitled('mdcap-resident', 'mdcap resident') |
                    Where-Object { [LiveBatchInput]::WindowProcess($_) -eq $process.Id }).Count
            })
            $driver = New-ProductDriver $process $resident $app $root $residentLog $sessionId
            $driver.Profile = $ledger
            $state.Driver = $driver
            # Explorer keeps settings per notification icon: a key it adds for this resident
            # is journalled and removed with the rest.
            foreach ($name in @(Select-ProductNewIconKeys $iconsBefore @(Get-ProductIconEntries) $resident)) {
                $ledger.Registry = @($ledger.Registry) + [pscustomobject]@{ Name = $name; ExecutablePath = $resident }
            }
            Save-ProductJournal $ledger
            $standby = Wait-ProductStandby $driver 'baseline' 0
            $rows = @(Get-ProductStatusRows (Get-ProductStatusText $driver 'keys'))
            foreach ($mode in 'record', 'record-last-region') { $driver.Keys[$mode] = Select-ProductHotkey $rows $mode }
            try { $driver.Keys['select'] = Select-ProductHotkey $rows 'select' } catch { Write-Warning "$($_.Exception.Message) The tray's Capture region is used instead." }
            ($driver.Keys.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value.Text)" }) |
                Set-Content -LiteralPath (Join-Path $itemPath 'keys-driven.txt') -Encoding UTF8
        }
        foreach ($case in $cases) {
            $name = $case.Name
            $before = @(Get-ProductRecordJournal $journal | ForEach-Object { $_[1] })
            $oldCopies = @(Get-ChildItem -LiteralPath $exports -Filter '*.mp4' -File -ErrorAction SilentlyContinue |
                ForEach-Object FullName)
            $oldLogCount = @(Get-Content -LiteralPath $residentLog).Count
            Write-Host "[$name] $(if ($Interactive) { $case.Steps } else { $case.Drive })"
            if ($Interactive) {
                Confirm-ProductRecordCase $name
            } else {
                switch ($case.Kind) {
                    'screenshot' { [void](Invoke-ProductScreenshot $driver $case $standby) }
                    'take' { Invoke-ProductTakeCase $driver $case $standby $journal $before }
                    'cancel' { Invoke-ProductCancelCase $driver $case $standby }
                    'quick-cancel' { Invoke-ProductQuickCancelCase $driver $case }
                    'nested' { Invoke-ProductNestedCase $driver $case $standby $journal $before }
                    'open' { Invoke-ProductOpenCase $driver $case }
                    'end' { Invoke-ProductEndCase $driver $case $standby $journal $before }
                    default { throw "Unknown case kind '$($case.Kind)'." }
                }
            }

            # What this case created is journalled before anything is asserted about it.
            Update-ProductProfileJournal $ledger $screensBefore
            Save-ProductJournal $ledger
            if (!$Interactive) { Register-ProductMainWindows $driver }
            $log = @(Get-Content -LiteralPath $residentLog | Select-Object -Skip $oldLogCount)
            $log | Set-Content -LiteralPath (Join-Path $itemPath "$name-resident.log") -Encoding UTF8
            if ($case.Kind -eq 'open') { continue }

            # Every case that used the capture helper must leave a fresh one ready.
            $nextStandby = if ($Interactive) { Get-ProductRecordStandby $resident $name } else { Wait-ProductStandby $driver $name $standby 60000 }
            if ($nextStandby -eq $standby) { throw "$name did not start a fresh standby helper." }
            $oldPicker = Get-Process -Id $standby -ErrorAction SilentlyContinue
            if ($oldPicker -and $oldPicker.ProcessName -eq 'mdcap-app' -and !$oldPicker.WaitForExit(12000)) {
                throw "$name left the previous picker running."
            }
            $standby = $nextStandby
            if ($case.Kind -eq 'screenshot') { continue }

            $rows = @(Get-ProductRecordJournal $journal)
            $created = @($rows | Where-Object { $_[0] -eq 'created' -and $_[3] -eq 'recording' -and $_[1] -notin $before })
            $copies = @(Get-ChildItem -LiteralPath $exports -Filter '*.mp4' -File -ErrorAction SilentlyContinue |
                Where-Object { $_.FullName -notin $oldCopies })
            switch ($case.Kind) {
                'quick-cancel' {
                    $problems = @(Test-ProductQuickCancel $log)
                    if ($problems.Count) { throw "$name`: $($problems -join '; ')." }
                    if ($created.Count -or $copies.Count) { throw "$name left a recording behind." }
                }
                'end' {
                    # Driven: asserted in Invoke-ProductEndCase. Interactive: the log tells.
                    if ($Interactive) {
                        $ended = @($log | Select-String 'record: ended recorder pid (\d+)$' | ForEach-Object { [int]$_.Matches[0].Groups[1].Value })
                        if ($ended.Count -ne 1) { throw "$name`: expected one ended recorder in the log, found $($ended.Count)." }
                        $problems = @(Test-ProductEndRecording $log $ended[0])
                        if ($problems.Count) { throw "$name`: $($problems -join '; ')." }
                    }
                }
                'cancel' {
                    Assert-ProductRoute $case $log
                    if ($created.Count -or $copies.Count) { throw "$name left a recording behind." }
                    if (!($log -match 'capture done: id=- outcome=cancelled')) {
                        throw 'The cancelled picker did not report Done(Cancelled).'
                    }
                }
                default {
                    Assert-ProductRoute $case $log
                    if ($created.Count -ne $case.Count -or $copies.Count -ne $case.Count) {
                        throw "$name expected $($case.Count) new recordings and Videos copies. Found $($created.Count) and $($copies.Count)."
                    }
                    Assert-ProductTakes $case $log $rows $created $copies $root $app $sessionId $ffprobe $ffmpeg
                }
            }
        }
        if ($Interactive) {
            [void](Read-Host 'Complete the remaining hand checks and close the editors')
            Set-StageOutcome REVIEW 'Verified start logs, standby rearm, recording IDs, MP4 decode, Videos copies and the selection published by the main window. Stop effectiveness by source is an operator observation. Record focus, controls, playback and lifecycle hand checks.'
        } else {
            "tray menu opened by: $($driver.MenuRoute)" | Set-Content -LiteralPath (Join-Path $itemPath 'menu-route.txt') -Encoding UTF8
            if ($driver.MenuRoute -ne 'tray icon') {
                Set-StageOutcome REVIEW 'All driven cases passed. The shell hides the tray icon (overflow flyout), so the menu was opened through a second start of mdcap.exe: click the tray icon by hand once.'
            }
        }
    } {
        try {
            $suspended = if ($state.Driver) { $state.Driver.Suspended } else { $null }
            $known = if ($state.Driver) { $state.Driver.Known } else { $null }
            if ($state.Driver) {
                Stop-ProductHelperWindow $state.Driver
                try { Register-ProductMainWindows $state.Driver } catch { Write-Warning $_.Exception.Message }
            }
            Stop-ProductRecordResident $process $sessionId $resident $app $root $residentLog -Interactive:$Interactive -Suspended $suspended -Known $known
        } finally {
            $process.Dispose()
            # Whatever happened above, the profile is put back from the journal. What cannot
            # be put back stays journalled for `live-batch.ps1 -Restore`.
            try { Update-ProductProfileJournal $ledger $screensBefore } catch { Write-Warning "The profile journal could not be completed. $($_.Exception.Message)" }
            foreach ($name in @(Select-ProductNewIconKeys $iconsBefore @(Get-ProductIconEntries) $resident)) {
                if ($name -notin @($ledger.Registry | ForEach-Object Name)) {
                    $ledger.Registry = @($ledger.Registry) + [pscustomobject]@{ Name = $name; ExecutablePath = $resident }
                }
            }
            Save-ProductJournal $ledger
            # The library's own journal is kept with the evidence before the library goes.
            if ([IO.File]::Exists($journal)) {
                try { [IO.File]::Copy($journal, (Join-Path $itemPath 'library-journal.txt'), $true) } catch { Write-Warning $_.Exception.Message }
            }
            $issues = @(Restore-ProductProfile $ledger)
            $(if ($issues.Count) { $issues } else { 'the profile is as the run found it' }) |
                Set-Content -LiteralPath (Join-Path $itemPath 'profile-restore.txt') -Encoding UTF8
            if (!$issues.Count) {
                $ledger.Done = $true
                Save-ProductJournal $ledger
            } else {
                throw "The profile was not fully restored ($($issues.Count) item(s), see profile-restore.txt). Run live-batch.ps1 -Restore on this run after resolving them: $($issues[0])"
            }
        }
    }
}
