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
        Version = 1
        Machine = $env:COMPUTERNAME
        UserSid = $identity.User.Value
        OwnerPid = $PID
        OwnerStartUtcTicks = [string]$process.StartTime.ToUniversalTime().Ticks
        Audio = @([LiveBatchAudio]::Defaults())
        Cursor = [LiveBatchDesktop]::Cursor()
        Vhds = @()
        MdcapData = Get-BatchMdcapData
    }
    Write-BatchJournal $RunDirectory $state
    return $state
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


function Restore-BatchSettingsRegistry($Entry) {
    if (!$Entry -or $Entry.Done) { return }
    if (@($Entry.Values).Count -ne 3) { throw 'Expected three journalled Windows registry values.' }
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $lock = [Threading.Mutex]::new($false, "Global\mdcap-windows-settings-$sid")
    $held = $false
    try {
        try { $held = $lock.WaitOne(5000) } catch [Threading.AbandonedMutexException] { $held = $true }
        if (!$held) { throw 'Could not lock the mdcap registry settings for restoration.' }
        $problems = [Collections.Generic.List[string]]::new()
        for ($index = 0; $index -lt 3; $index++) {
            try {
                $value = $Entry.Values[$index]
                [LiveBatchRegistry]::Write($index, [bool]$value.Present, [uint32]$value.Kind, [string]$value.Bytes)
                $actual = [LiveBatchRegistry]::Read($index)
                if ($actual.Present -ne $value.Present -or $actual.Kind -ne $value.Kind -or $actual.Bytes -cne $value.Bytes) {
                    throw "Restored Windows registry value $index did not verify."
                }
            } catch { $problems.Add($_.Exception.Message) }
        }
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
    if ($state.Version -ne 1 -or $state.Machine -ne $env:COMPUTERNAME -or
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
    if (!$StorageOnly) {
        $settingsRegistry = $state.PSObject.Properties['SettingsRegistry']
        if ($settingsRegistry) {
            try { Restore-BatchSettingsRegistry $settingsRegistry.Value }
            catch { $issues.Add("settings registry: $($_.Exception.Message)") }
        }
        # What the product route created in this user's profile (see
        # live-batch-product-profile.ps1). A stage that cleaned up itself marked it done.
        $product = $state.PSObject.Properties['Product']
        if ($product -and $product.Value -and !$product.Value.Done) {
            try {
                foreach ($issue in @(Restore-ProductProfile $product.Value)) { $issues.Add("profile: $issue") }
            } catch { $issues.Add("profile: $($_.Exception.Message)") }
        }
        $data = $state.PSObject.Properties['MdcapData']
        if ($data) {
            try {
                $left = Restore-BatchMdcapData $data.Value
                if ($left) { $issues.Add("profile: $left") }
            } catch { $issues.Add("profile: $($_.Exception.Message)") }
        }
        $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
        if (![LiveBatchDesktop]::InteractiveSession($session) -or [LiveBatchDesktop]::InputDesktop() -ne 'Default') {
            $issues.Add('Audio and cursor restoration require the original user on an unlocked interactive desktop')
        } else {
            try {
                $defaults = [string[]]::new(3)
                if ($state.Audio.Count -ne 3) { throw 'Expected three saved audio roles' }
                for ($role = 0; $role -lt 3; $role++) {
                    if ($state.Audio[$role]) { $defaults[$role] = [string]$state.Audio[$role] }
                }
                [LiveBatchAudio]::Restore($defaults)
            } catch { $issues.Add("audio: $($_.Exception.Message)") }
            try {
                $point = New-Object 'LiveBatchDesktop+Point'
                $point.X = [int]$state.Cursor.X
                $point.Y = [int]$state.Cursor.Y
                [LiveBatchDesktop]::RestoreCursor($point)
            } catch { $issues.Add("cursor: $($_.Exception.Message)") }
        }
    }
    $detail = if ($issues.Count) { $issues -join '; ' } elseif ($StorageOnly) { 'disk cleanup complete; desktop and profile restore are pending' } else { 'disk, audio, cursor and profile restored' }
    [IO.File]::AppendAllText((Join-Path $directory 'restore-status.log'), ([DateTime]::UtcNow.ToString('o') + " $detail" + [Environment]::NewLine))
    if ($issues.Count) { throw $detail }
    if (!$StorageOnly) { [IO.File]::Move($journal, (Join-Path $directory 'restored.json')) }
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
                $pending.Add($command)
            } catch {
                $pending.Add("$command (VHD cleanup failed: $($_.Exception.Message))")
            }
        }
    }
    if ($pending.Count) {
        throw ("A prior run still has pending audio and cursor recovery. Run the following explicitly from the original user's unlocked desktop:" +
            [Environment]::NewLine + ($pending -join [Environment]::NewLine))
    }
}
