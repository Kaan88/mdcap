# The profile journal's functions. The remote host side loads this file alone, for disk
# cleanup only, and never restores a profile.
$productProfile = Join-Path $PSScriptRoot 'live-batch-product-profile.ps1'
if ([IO.File]::Exists($productProfile)) { . $productProfile }

# End what the run journalled as started and is still running, each by its process id and
# creation time. The worker does this itself; the remote launcher's host side calls it again
# with administrator rights when the run is finished, for anything the limited worker could
# not end. Returns one line per process ended.
function Stop-BatchJournalledProcesses([string]$RunDirectory) {
    foreach ($name in 'restore.json', 'restored.json') {
        $journal = Join-Path $RunDirectory $name
        if (![IO.File]::Exists($journal)) { continue }
        $state = [IO.File]::ReadAllText($journal) | ConvertFrom-Json
        $product = $state.PSObject.Properties['Product']
        if (!$product -or !$product.Value) { continue }
        foreach ($process in @($product.Value.Processes)) {
            $id = [uint32]$process.ProcessId
            $created = [long]$process.Created
            if (![LiveBatchInput]::IsProcess($id, $created)) { continue }
            [LiveBatchInput]::Terminate($id, $created)
            "Ended leftover $($process.Role) process $id."
        }
    }
}

function Assert-PlainBatchPath([string]$Path) {
    # A journal scopes cleanup by name. Reject any existing reparse point on that path.
    $cursorPath = [IO.Path]::GetFullPath($Path)
    while ($cursorPath) {
        $item = Get-Item -LiteralPath $cursorPath -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Reparse point on a batch path: $cursorPath"
        }
        $cursorPath = [IO.Path]::GetDirectoryName($cursorPath)
    }
}

function Lock-BatchUserSession {
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $lock = [Threading.Mutex]::new($false, "Global\mdcap-live-batch-$sid")
    try {
        try { $held = $lock.WaitOne(0) }
        catch [Threading.AbandonedMutexException] { $held = $true }
        if (!$held) { throw 'Another live batch owns this user session.' }
        return $lock
    } catch {
        $lock.Dispose()
        throw
    }
}

function Write-BatchJournal([string]$RunDirectory, $State) {
    $path = Join-Path $RunDirectory 'restore.json'
    $pending = "$path.pending"
    $bytes = [Text.Encoding]::UTF8.GetBytes(($State | ConvertTo-Json -Depth 8))
    $file = [IO.File]::Open($pending, 'Create', 'Write', 'None')
    try {
        $file.Write($bytes, 0, $bytes.Length)
        $file.Flush($true)
    } finally { $file.Dispose() }
    [LiveBatchTree]::ReplaceFile($pending, $path)
}

# mdcap's per-user data folder. Any ordinary start of mdcap-app (a recorder in a regression
# row, for one) creates it with an empty setup.lock, the installer's launch gate. In a
# profile that had no such folder, the batch takes both away again.
function Get-BatchMdcapData {
    $path = Join-Path $env:LOCALAPPDATA 'mdcap'
    [pscustomobject]@{ Path = $path; Existed = [IO.Directory]::Exists($path) }
}

# Remove the data folder a batch run caused, and nothing a user could have put there: only
# when the journal says the folder did not exist, only an empty setup.lock, and the folder
# itself only if it is then empty. Returns what was left in place, for the restore report.
function Restore-BatchMdcapData($Entry) {
    if (!$Entry -or $Entry.Existed -or ![IO.Directory]::Exists($Entry.Path)) { return }
    Assert-PlainBatchPath $Entry.Path
    $lock = Join-Path $Entry.Path 'setup.lock'
    $item = Get-Item -LiteralPath $lock -Force -ErrorAction SilentlyContinue
    if ($item -and !$item.PSIsContainer -and $item.Length -eq 0 -and
        !($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        try { [IO.File]::Delete($lock) } catch { return "$lock is in use and was left" }
    }
    if (@([IO.Directory]::EnumerateFileSystemEntries($Entry.Path)).Count) {
        return "$($Entry.Path) was created during the run and is not empty; it was left"
    }
    [IO.Directory]::Delete($Entry.Path, $false)
}

# The first thing a run does after writing its journal: write it again. The second write
# replaces a file the worker owns in the run directory, which is what every later journal
# update and the restore itself depend on. A worker that may create but not replace there
# fails here, in the first second, and not after the stages.
function Assert-BatchJournalRewrite([string]$RunDirectory, $State) {
    try { Write-BatchJournal $RunDirectory $State }
    catch {
        throw "This account cannot replace its own journal in ${RunDirectory}: $($_.Exception.Message). Nothing was run."
    }
}

function New-BatchJournal([string]$RunDirectory) {
    $process = [Diagnostics.Process]::GetCurrentProcess()
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $state = [pscustomobject]@{
        Version = 2
        Machine = $env:COMPUTERNAME
        UserSid = $identity.User.Value
        OwnerPid = $PID
        OwnerStartUtcTicks = [string]$process.StartTime.ToUniversalTime().Ticks
        AudioSwitch = $null
        CursorMove = $null
        Vhds = @()
        MdcapData = Get-BatchMdcapData
    }
    Write-BatchJournal $RunDirectory $state
    return $state
}

function Read-BatchAudioSwitch([string]$RunDirectory, [string]$Path) {
    if (!$Path) { return }
    $full = [IO.Path]::GetFullPath($Path)
    $root = [IO.Path]::GetFullPath($RunDirectory).TrimEnd('\') + '\'
    if (!$full.StartsWith($root, [StringComparison]::OrdinalIgnoreCase) -or
        [IO.Path]::GetFileName($full) -ne 'render-switch.txt') { throw 'Invalid audio switch journal path' }
    Assert-PlainBatchPath $full
    if (![IO.File]::Exists($full)) { return }
    $pair = [IO.File]::ReadAllLines($full)
    if ($pair.Count -lt 2) { return } # An interrupted write precedes the switch.
    if ($pair.Count -ne 2 -or !$pair[0] -or !$pair[1] -or $pair[0] -eq $pair[1]) {
        throw 'Invalid audio switch endpoints'
    }
    return [pscustomobject]@{ Original = $pair[0]; Replacement = $pair[1] }
}

function Invoke-BatchRetry([scriptblock]$Action) {
    for ($attempt = 1; $attempt -le 5; $attempt++) {
        try { & $Action; return }
        catch {
            if ($attempt -eq 5) { throw }
            Start-Sleep -Seconds 2
        }
    }
}

function Get-BatchVhdPaths([string]$RunDirectory, [string]$Mode) {
    if ($Mode -notin @('disk-start-refused', 'low-disk', 'short-scratch', 'enospc')) { throw 'Unknown batch VHD mode' }
    [pscustomobject]@{
        Image = Join-Path $RunDirectory "r26\$Mode\scratch.vhd"
        Mount = Join-Path $RunDirectory "vhd-mounts\$Mode"
    }
}

function Get-BatchVhdVolumeGuid($Entry) {
    $image = Get-DiskImage -ImagePath $Entry.Image -ErrorAction Stop
    if (!$image.Attached) { throw 'The journalled image is detached.' }
    $volumes = @($image | Get-Disk -ErrorAction Stop | Get-Partition -ErrorAction Stop |
        Where-Object { ([string]$_.GptType).Trim('{}') -eq 'ebd0a0a2-b9e5-4433-87c0-68b6b72699c7' } |
        Get-Volume -ErrorAction Stop | Where-Object FileSystemLabel -eq $Entry.Label)
    if ($volumes.Count -ne 1 -or $volumes[0].Path -notmatch '^\\\\\?\\Volume\{[0-9a-f-]{36}\}\\$') {
        throw 'Could not identify a unique volume on the journalled image.'
    }
    return $volumes[0].Path
}

function Clear-BatchVhd([string]$RunDirectory, $Entry) {
    $paths = Get-BatchVhdPaths $RunDirectory $Entry.Mode
    $image = $paths.Image
    $mount = $paths.Mount
    Assert-PlainBatchPath $image
    Assert-PlainBatchPath (Split-Path -Parent $mount)
    if ($Entry.Image -ne $image -or $Entry.Mount -ne $mount -or $Entry.Label -notmatch '^MD[0-9a-f]{8}$') {
        throw "Invalid $($Entry.Mode) VHD journal paths or label"
    }
    $issues = [System.Collections.Generic.List[string]]::new()
    $logFile = Join-Path $RunDirectory 'vhd-cleanup.log'
    $mountvol = Join-Path $env:SystemRoot 'System32\mountvol.exe'
    try {
        Invoke-BatchRetry {
            $mountItem = Get-Item -LiteralPath $mount -Force -ErrorAction SilentlyContinue
            if (!$mountItem -or !($mountItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return }
            $identity = $Entry.PSObject.Properties['VolumeGuid']
            $expected = if ($identity -and $identity.Value) { $identity.Value } else { Get-BatchVhdVolumeGuid $Entry }
            $mountedVolume = [LiveBatchDisk]::VolumeGuid("$mount\")
            if ($expected -ne $mountedVolume -or
                [LiveBatchDisk]::VolumeLabel("$mount\") -ne $Entry.Label) {
                throw "Could not establish the journalled VHD's identity at $mount"
            }
            [IO.File]::AppendAllLines($logFile, [string[]]@(& $mountvol "$mount\" /D))
            if ($LASTEXITCODE -ne 0) { throw "mountvol could not remove $mount" }
        }
    } catch {
        [IO.File]::AppendAllText($logFile, "$($Entry.Mode): unmount failed; retaining image. $($_.Exception.Message)$([Environment]::NewLine)")
        throw
    }
    $detachIssue = $null
    try {
        Invoke-BatchRetry {
            if (![IO.File]::Exists($image)) { return }
            $attached = Get-DiskImage -ImagePath $image -ErrorAction Stop
            if ($attached.Attached) {
                Dismount-DiskImage -ImagePath $image -ErrorAction Stop | Out-Null
            }
            if ((Get-DiskImage -ImagePath $image -ErrorAction Stop).Attached) { throw "Still attached: $image" }
        }
    } catch { $detachIssue = $_.Exception.Message }
    try {
        Invoke-BatchRetry {
            if (![IO.File]::Exists($image)) { return }
            $exclusive = [IO.File]::Open($image, 'Open', 'ReadWrite', 'None')
            $exclusive.Dispose()
            [IO.File]::Delete($image)
        }
    } catch { $issues.Add("image removal: $($_.Exception.Message)") }
    # An incomplete image can fail Get-DiskImage. Successful exclusive
    # removal settles it just as it does an already detached image.
    if ($detachIssue -and [IO.File]::Exists($image)) { $issues.Add("detach: $detachIssue") }
    try {
        Invoke-BatchRetry {
            $mountItem = Get-Item -LiteralPath $mount -Force -ErrorAction SilentlyContinue
            if (!$mountItem) { return }
            if ($mountItem.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Still a mount point: $mount" }
            [IO.Directory]::Delete($mount, $false)
        }
    } catch { $issues.Add("mount directory removal: $($_.Exception.Message)") }
    [IO.File]::AppendAllText($logFile, "$($Entry.Mode): " + $(if ($issues.Count) { $issues -join '; ' } else { 'clean' }) + [Environment]::NewLine)
    if ($issues.Count) { throw ($issues -join '; ') }
}


# The settings row changes three real registry values of this user (the Run entry, Explorer's
# DisabledHotkeys and the Print Screen value). Its journal entry holds, for each value, the raw
# original, a sequence number counting the journalled writes, what the latest write may leave
# (recorded and flushed BEFORE that write), what the last verified write left, and whether its
# restoration is settled. Restoration writes a value only while the live value is still what
# the latest write may have left, or what the write before it left when the latest one may not
# have happened. Anything else, an older result of the run included, belongs to the user or to
# Windows and is kept.
$script:BatchSettingsRegistryNames = @('Run\mdcap', 'Explorer\Advanced\DisabledHotkeys', 'Keyboard\PrintScreenKeyForSnippingEnabled')

function ConvertTo-BatchRegistryValue($Value) {
    if (![bool]$Value.Present) { return [pscustomobject]@{ Present = $false; Kind = [uint32]0; Bytes = '' } }
    [pscustomobject]@{ Present = $true; Kind = [uint32]$Value.Kind; Bytes = [string]$Value.Bytes }
}

function Test-BatchRegistryValueEqual($Left, $Right) {
    if (!$Left -or !$Right) { return $false }
    if ([bool]$Left.Present -ne [bool]$Right.Present) { return $false }
    if (![bool]$Left.Present) { return $true }
    return ([uint32]$Left.Kind -eq [uint32]$Right.Kind) -and ([string]$Left.Bytes -ceq [string]$Right.Bytes)
}

function Format-BatchRegistryValue($Value) {
    if (!$Value -or ![bool]$Value.Present) { return 'absent' }
    "type $([uint32]$Value.Kind) bytes $([string]$Value.Bytes)"
}

# A REG_SZ as mdcap writes it: UTF-16 with one terminator.
function New-BatchRegistryText([string]$Text) {
    [pscustomobject]@{ Present = $true; Kind = [uint32]1; Bytes = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($Text + [char]0)) }
}

function Get-BatchRegistryText($Value) {
    if (!$Value -or ![bool]$Value.Present -or [uint32]$Value.Kind -ne 1) { return $null }
    [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String([string]$Value.Bytes)).TrimEnd([char]0)
}

# What the takeover leaves in DisabledHotkeys: the letters already there, with S and R added.
function Get-BatchTakeoverHotkeys($Original) {
    $text = Get-BatchRegistryText $Original
    if ($null -eq $text) { $text = '' }
    foreach ($letter in 'S', 'R') { if (!$text.Contains($letter)) { $text += $letter } }
    New-BatchRegistryText $text
}

function New-BatchSettingsRegistryJournal([scriptblock]$Read) {
    [pscustomobject]@{
        Version = 3
        Done = $false
        Values = @(0..2 | ForEach-Object {
            [pscustomobject]@{
                Index = $_
                Original = ConvertTo-BatchRegistryValue (& $Read $_)
                Sequence = 0
                Expected = @()
                Left = $null
                Restored = $false
                Outcome = ''
            }
        })
    }
}

function Get-BatchSettingsRegistryValue($Entry, [int]$Index) {
    $value = @($Entry.Values)[$Index]
    if ([int]$value.Index -ne $Index) { throw 'The settings registry journal is out of order.' }
    $value
}

# Record what the next write may leave in a value, and flush, before that write is made. Only
# the latest write's results are kept: a result an earlier write left is the run's only until
# the next write is journalled, and from then on it is a value the user could choose.
function Add-BatchSettingsRegistryIntent($Entry, [int]$Index, $Expected, [scriptblock]$Save) {
    $value = Get-BatchSettingsRegistryValue $Entry $Index
    if (@($value.Expected).Count) { throw 'The previous journalled write of this value was not completed.' }
    $known = @()
    foreach ($candidate in @($Expected)) {
        $candidate = ConvertTo-BatchRegistryValue $candidate
        if (!@($known | Where-Object { Test-BatchRegistryValueEqual $_ $candidate }).Count) { $known += $candidate }
    }
    if (!$known.Count) { throw 'A journalled write needs at least one result.' }
    $value.Sequence = [int]$value.Sequence + 1
    $value.Expected = @($known)
    $value.Restored = $false
    $value.Outcome = ''
    $Entry.Done = $false
    & $Save
}

# Record, once a write has returned and been checked, the exact value it left. The pending
# results are dropped: from now on only this value is the run's, until the next intent.
function Complete-BatchSettingsRegistryWrite($Entry, [int]$Index, $Left, [scriptblock]$Save) {
    $value = Get-BatchSettingsRegistryValue $Entry $Index
    if (![int]$value.Sequence) { throw 'A write was completed that was never journalled.' }
    $value.Left = ConvertTo-BatchRegistryValue $Left
    $value.Expected = @()
    & $Save
}

# The decisions of a restoration, over any reader and writer. Returns what it has to report.
function Restore-BatchSettingsRegistryValues($Entry, [scriptblock]$Read, [scriptblock]$Write, [scriptblock]$Save) {
    $problems = [Collections.Generic.List[string]]::new()
    if (!$Entry -or $Entry.Done) { return ,$problems }
    if (!$Entry.PSObject.Properties['Version'] -or $Entry.Version -ne 3) {
        # An entry from before per-value write sequences says what the values were, or every
        # value the run ever wrote, not what its latest write left. Nothing can be shown to
        # be the run's now, so nothing is written.
        $Entry.Done = $true
        & $Save
        $problems.Add('the settings registry journal predates per-value write sequences; no value was written. Compare Run\mdcap, DisabledHotkeys and PrintScreenKeyForSnippingEnabled with the journal by hand')
        return ,$problems
    }
    $values = @($Entry.Values)
    if ($values.Count -ne 3) { throw 'Expected three journalled Windows registry values.' }
    foreach ($value in $values) {
        if ($value.Restored) { continue }
        $name = $script:BatchSettingsRegistryNames[[int]$value.Index]
        try {
            $index = [int]$value.Index
            # What the latest write may have left, and what the write before it left, since the
            # latest one may not have happened. Before the first write that is the original.
            $expected = @($value.Expected)
            if ($null -ne $value.Left) { $expected += $value.Left }
            if (![int]$value.Sequence) {
                # No write was ever journalled for it: the run never got to this value.
                $value.Outcome = 'never touched'
            } else {
                $live = ConvertTo-BatchRegistryValue (& $Read $index)
                if (Test-BatchRegistryValueEqual $live $value.Original) {
                    $value.Outcome = 'already original'
                } elseif (@($expected | Where-Object { Test-BatchRegistryValueEqual $live $_ }).Count) {
                    & $Write $index $value.Original
                    $actual = ConvertTo-BatchRegistryValue (& $Read $index)
                    if (!(Test-BatchRegistryValueEqual $actual $value.Original)) { throw 'the restored value did not verify' }
                    $value.Outcome = 'restored'
                } else {
                    $value.Outcome = 'conflict'
                    $problems.Add("$name was changed outside the batch and was kept (now $(Format-BatchRegistryValue $live); original $(Format-BatchRegistryValue $value.Original))")
                }
            }
            # Settled, durably, before the next value: a replay never writes this one again.
            $value.Restored = $true
            & $Save
        } catch { $problems.Add("${name}: $($_.Exception.Message)") }
    }
    if (!@($values | Where-Object { !$_.Restored }).Count) {
        $Entry.Done = $true
        try { & $Save } catch { $problems.Add("settings registry journal: $($_.Exception.Message)") }
    }
    return ,$problems
}

function Restore-BatchSettingsRegistry($Entry, [scriptblock]$Save) {
    if (!$Entry -or $Entry.Done) { return }
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $lock = [Threading.Mutex]::new($false, "Global\mdcap-windows-settings-$sid")
    $held = $false
    try {
        try { $held = $lock.WaitOne(5000) } catch [Threading.AbandonedMutexException] { $held = $true }
        if (!$held) { throw 'Could not lock the mdcap registry settings for restoration.' }
        $problems = Restore-BatchSettingsRegistryValues $Entry `
            { param($index) [LiveBatchRegistry]::Read($index) } `
            { param($index, $value) [LiveBatchRegistry]::Write($index, [bool]$value.Present, [uint32]$value.Kind, [string]$value.Bytes) } `
            $Save
        if ($problems.Count) { throw ($problems -join '; ') }
    } finally {
        if ($held) { $lock.ReleaseMutex() }
        $lock.Dispose()
    }
}

function Restore-BatchRun([string]$RunDirectory, [switch]$StorageOnly, [switch]$OwnRun) {
    $directory = [IO.Path]::GetFullPath($RunDirectory)
    Assert-PlainBatchPath $directory
    $journal = Join-Path $directory 'restore.json'
    if (![IO.File]::Exists($journal)) { return }
    Assert-PlainBatchPath $journal
    $state = [IO.File]::ReadAllText($journal) | ConvertFrom-Json
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    if ($state.Version -notin @(1, 2) -or $state.Machine -ne $env:COMPUTERNAME -or
        (!$StorageOnly -and $state.UserSid -ne $identity.User.Value)) { throw "Journal owner or version does not match this session: $journal" }
    $owner = Get-Process -Id ([int]$state.OwnerPid) -ErrorAction SilentlyContinue
    if ($owner -and ([string]$owner.StartTime.ToUniversalTime().Ticks -eq $state.OwnerStartUtcTicks) -and
        (!$OwnRun -or $owner.Id -ne $PID)) {
        throw "The batch that wrote $journal is still running"
    }
    $issues = [System.Collections.Generic.List[string]]::new()
    foreach ($entry in @($state.Vhds)) {
        try { Clear-BatchVhd $directory $entry } catch { $issues.Add("VHD $($entry.Mode): $($_.Exception.Message)") }
    }
    $audioSwitch = $null
    $switchEntry = $state.PSObject.Properties['AudioSwitch']
    if ($switchEntry) {
        try { $audioSwitch = Read-BatchAudioSwitch $directory $switchEntry.Value }
        catch { $issues.Add("audio switch journal: $($_.Exception.Message)") }
    }
    $product = $state.PSObject.Properties['Product']
    $data = $state.PSObject.Properties['MdcapData']
    $cursorMove = $state.PSObject.Properties['CursorMove']
    $dataPending = $data -and $data.Value -and !$data.Value.Existed -and [IO.Directory]::Exists($data.Value.Path)
    $cursorPending = $cursorMove -and $cursorMove.Value
    $desktopPending = ($null -ne $audioSwitch) -or $cursorPending -or ($product -and $product.Value -and !$product.Value.Done) -or $dataPending
    if (!$StorageOnly) {
        $settingsRegistry = $state.PSObject.Properties['SettingsRegistry']
        if ($settingsRegistry) {
            try { Restore-BatchSettingsRegistry $settingsRegistry.Value { Write-BatchJournal $directory $state } }
            catch { $issues.Add("settings registry: $($_.Exception.Message)") }
        }
        # What the product route created in this user's profile (see
        # live-batch-product-profile.ps1). A stage that cleaned up itself marked it done.
        if ($product -and $product.Value -and !$product.Value.Done) {
            try {
                foreach ($issue in @(Restore-ProductProfile $product.Value)) { $issues.Add("profile: $issue") }
            } catch { $issues.Add("profile: $($_.Exception.Message)") }
        }
        if ($dataPending) {
            try {
                $left = Restore-BatchMdcapData $data.Value
                if ($left) { $issues.Add("profile: $left") }
            } catch { $issues.Add("profile: $($_.Exception.Message)") }
        }
    }
    if (!$StorageOnly -and ($audioSwitch -or $cursorPending)) {
        $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
        if (![LiveBatchDesktop]::InteractiveSession($session) -or [LiveBatchDesktop]::InputDesktop() -ne 'Default') {
            $issues.Add('Audio and pointer recovery require the original user on an unlocked interactive desktop')
        } else {
            if ($audioSwitch) {
                try { [LiveBatchAudio]::RestoreConsoleIf($audioSwitch.Original, $audioSwitch.Replacement) }
                catch { $issues.Add("audio: $($_.Exception.Message)") }
            }
            if ($cursorPending) {
                $move = $cursorMove.Value
                try { [LiveBatchDesktop]::RestoreCursorIf($move.X, $move.Y, $move.LastX, $move.LastY) }
                catch { $issues.Add("cursor: $($_.Exception.Message)") }
            }
        }
    }
    $detail = if ($issues.Count) { $issues -join '; ' }
        elseif ($StorageOnly -and $desktopPending) { 'disk cleanup complete; desktop or profile restore is pending' }
        elseif ($state.Version -eq 1) { 'disk cleanup complete; legacy desktop values archived without a recorded stage change' }
        else { 'cleanup complete' }
    [IO.File]::AppendAllText((Join-Path $directory 'restore-status.log'), ([DateTime]::UtcNow.ToString('o') + " $detail" + [Environment]::NewLine))
    if ($issues.Count) { throw $detail }
    if (!$StorageOnly -or !$desktopPending) { [IO.File]::Move($journal, (Join-Path $directory 'restored.json')) }
}

function Clear-StaleBatchStorage([string]$OutputRoot) {
    $pending = [System.Collections.Generic.List[string]]::new()
    $batchScript = (Join-Path $PSScriptRoot 'live-batch.ps1').Replace("'", "''")
    foreach ($previous in Get-ChildItem -LiteralPath $OutputRoot -Directory -ErrorAction Stop) {
        if ($previous.Name -notmatch '^\d{8}-\d{6}-\d{3}-\d+$' -or
            ($previous.Attributes -band [IO.FileAttributes]::ReparsePoint)) { continue }
        if ([IO.File]::Exists((Join-Path $previous.FullName 'restore.json'))) {
            $restorePath = $previous.FullName.Replace("'", "''")
            $command = "& '$batchScript' -Restore '$restorePath'"
            try {
                Restore-BatchRun $previous.FullName -StorageOnly
                if ([IO.File]::Exists((Join-Path $previous.FullName 'restore.json'))) { $pending.Add($command) }
            } catch {
                $pending.Add("$command (VHD cleanup failed: $($_.Exception.Message))")
            }
        }
    }
    if ($pending.Count) {
        throw ("A prior run still has pending desktop recovery. Run the following explicitly from the original user's unlocked desktop:" +
            [Environment]::NewLine + ($pending -join [Environment]::NewLine))
    }
}
