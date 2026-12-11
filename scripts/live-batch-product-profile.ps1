# The product route runs in a real Windows profile and must leave it as it found it.
#
# Before the run creates anything it writes a journal of what it is about to create into the
# batch's restore.json (the `Product` object). The same journal is what cleans up: at the end
# of the stage, at the end of the batch, or later through `live-batch.ps1 -Restore <run>` when
# the run was killed. Nothing is removed by pattern. The rules:
#
# - A file the run wrote or caused (keys.txt, each Videos copy, each flat screenshot copy) is
#   recorded with its length and SHA-256 and removed only while it still has both. A file that
#   changed since is left in place and reported.
# - The test library is removed whole only if the journal says it did not exist before the run
#   and its capture journal holds no capture the run did not record. Otherwise it is left.
# - mdcap's own data folders (%LOCALAPPDATA%\mdcap, %APPDATA%\mdcap) are snapshotted before the
#   run when they exist: afterwards a file that was not there is removed, a file that only grew
#   (the resident log) is cut back to its recorded bytes, and anything else that changed is left
#   and reported. A folder is removed only when the run created it and it is empty.
# - A folder that existed before is never removed, and nothing in it that the journal does not
#   name is touched.
# - Processes are ended only by the id and creation time recorded when they were first seen.

function Get-ProductFileHash([string]$Path, [long]$Length = -1) {
    $sha = [Security.Cryptography.SHA256]::Create()
    $file = [IO.File]::Open($Path, 'Open', 'Read', 'ReadWrite, Delete')
    try {
        if ($Length -lt 0) { $bytes = $sha.ComputeHash($file) }
        else {
            $buffer = New-Object byte[] 65536
            $left = $Length
            while ($left -gt 0) {
                $read = $file.Read($buffer, 0, [int][Math]::Min($buffer.Length, $left))
                if ($read -le 0) { throw "File $Path is shorter than $Length bytes." }
                [void]$sha.TransformBlock($buffer, 0, $read, $null, 0)
                $left -= $read
            }
            [void]$sha.TransformFinalBlock($buffer, 0, 0)
            $bytes = $sha.Hash
        }
        -join ($bytes | ForEach-Object { $_.ToString('x2') })
    } finally {
        $file.Dispose()
        $sha.Dispose()
    }
}

function Get-ProductBytesHash([byte[]]$Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { -join ($sha.ComputeHash($Bytes) | ForEach-Object { $_.ToString('x2') }) } finally { $sha.Dispose() }
}

function Get-ProductFileStamp([string]$Path) {
    $length = ([IO.FileInfo]$Path).Length
    [pscustomobject]@{ Path = $Path; Length = [string]$length; Hash = (Get-ProductFileHash $Path) }
}

# The files and folders under a folder, without following links or junctions.
function Get-ProductTree([string]$Root) {
    $files = [Collections.Generic.List[string]]::new()
    $folders = [Collections.Generic.List[string]]::new()
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($Root)
    while ($pending.Count) {
        $folder = $pending.Pop()
        foreach ($entry in [IO.Directory]::GetFileSystemEntries($folder)) {
            $attributes = [IO.File]::GetAttributes($entry)
            if ($attributes -band [IO.FileAttributes]::Directory) {
                $folders.Add($entry)
                if (!($attributes -band [IO.FileAttributes]::ReparsePoint)) { $pending.Push($entry) }
            } else { $files.Add($entry) }
        }
    }
    [pscustomobject]@{ Files = @($files); Folders = @($folders) }
}

function Get-ProductRootRecord([string]$Path) {
    $existed = [IO.Directory]::Exists($Path)
    $files = @(); $folders = @()
    if ($existed) {
        $tree = Get-ProductTree $Path
        $files = @($tree.Files | ForEach-Object { Get-ProductFileStamp $_ })
        $folders = @($tree.Folders)
    }
    [pscustomobject]@{ Path = $Path; Existed = $existed; Files = $files; Folders = $folders }
}

# The journal of one run, made before the run creates anything.
function New-ProductProfileJournal([string]$Local, [string]$Roaming, [string]$Library, [string]$Exports, [string]$Screenshots) {
    [pscustomobject]@{
        Version = 1
        Done = $false
        StartedUtcTicks = [string][DateTime]::UtcNow.Ticks
        Library = [pscustomobject]@{ Path = $Library; Existed = [IO.Directory]::Exists($Library) }
        Exports = [pscustomobject]@{ Path = $Exports; Existed = [IO.Directory]::Exists($Exports) }
        Screenshots = [pscustomobject]@{ Path = $Screenshots; Existed = [IO.Directory]::Exists($Screenshots) }
        Roots = @((Get-ProductRootRecord $Local), (Get-ProductRootRecord $Roaming))
        Files = @()
        CaptureIds = @()
        Registry = @()
        Processes = @()
    }
}

# Where the journal is written. The route points this at the batch's restore.json.
$script:ProductJournalSink = $null
function Save-ProductJournal($Journal) {
    if ($script:ProductJournalSink) { & $script:ProductJournalSink $Journal }
}

function Test-ProductJournalHasFile($Journal, [string]$Path) {
    [bool](@($Journal.Files | Where-Object { $_.Path -ieq $Path }).Count)
}

# Record a file by the bytes it will have (before it is written) or has (after).
function Add-ProductJournalFile($Journal, [string]$Kind, [string]$Path, [string]$Length, [string]$Hash) {
    if (Test-ProductJournalHasFile $Journal $Path) { return }
    $Journal.Files = @($Journal.Files) + [pscustomobject]@{ Kind = $Kind; Path = $Path; Length = $Length; Hash = $Hash }
}

function Add-ProductJournalProcess($Journal, [string]$Role, [uint32]$ProcessId, [long]$Created) {
    $Journal.Processes = @($Journal.Processes) + [pscustomobject]@{ Role = $Role; ProcessId = [string]$ProcessId; Created = [string]$Created }
}

# The ids of the captures a library journal holds.
function Get-ProductLibraryIds([string]$Library) {
    $path = Join-Path $Library 'journal.txt'
    if (![IO.File]::Exists($path)) { return }
    foreach ($line in [IO.File]::ReadAllLines($path)) {
        $fields = $line -split "`t"
        if ($fields.Count -ge 2 -and $fields[0] -eq 'created') { $fields[1] }
    }
}

# Bring the journal up to date with what the run has created so far: the library's capture
# ids, the Videos copies in the folder the run created, and the flat screenshot copies that
# appeared since $ScreenshotsBefore (the names that were there when the run started).
function Update-ProductProfileJournal($Journal, [string[]]$ScreenshotsBefore) {
    $ids = @($Journal.CaptureIds) + @(Get-ProductLibraryIds $Journal.Library.Path | Where-Object { $_ -notin $Journal.CaptureIds })
    $Journal.CaptureIds = @($ids | Select-Object -Unique)
    if (!$Journal.Exports.Existed -and [IO.Directory]::Exists($Journal.Exports.Path)) {
        foreach ($copy in [IO.Directory]::GetFiles($Journal.Exports.Path)) {
            if (!(Test-ProductJournalHasFile $Journal $copy)) {
                $stamp = Get-ProductFileStamp $copy
                Add-ProductJournalFile $Journal 'videos-copy' $copy $stamp.Length $stamp.Hash
            }
        }
    }
    if ([IO.Directory]::Exists($Journal.Screenshots.Path)) {
        $started = [DateTime]::new([long]$Journal.StartedUtcTicks, [DateTimeKind]::Utc)
        foreach ($copy in [IO.Directory]::GetFiles($Journal.Screenshots.Path)) {
            $name = [IO.Path]::GetFileName($copy)
            if ($name -in $ScreenshotsBefore -or (Test-ProductJournalHasFile $Journal $copy)) { continue }
            if ([IO.File]::GetCreationTimeUtc($copy) -lt $started) { continue }
            $stamp = Get-ProductFileStamp $copy
            Add-ProductJournalFile $Journal 'screenshot-copy' $copy $stamp.Length $stamp.Hash
        }
    }
}

# --- the notification-icon settings Explorer keeps per executable ---

$script:ProductIconSettings = 'HKCU:\Control Panel\NotifyIconSettings'

function Get-ProductIconEntries {
    if (!(Test-Path -LiteralPath $script:ProductIconSettings)) { return }
    foreach ($key in Get-ChildItem -LiteralPath $script:ProductIconSettings -ErrorAction SilentlyContinue) {
        $path = (Get-ItemProperty -LiteralPath $key.PSPath -ErrorAction SilentlyContinue).ExecutablePath
        [pscustomobject]@{ Name = $key.PSChildName; ExecutablePath = [string]$path }
    }
}

# The settings keys Explorer added for this resident during the run: not there before, and
# naming exactly this executable.
function Select-ProductNewIconKeys([string[]]$BeforeNames, $After, [string]$Resident) {
    @($After | Where-Object { $_.Name -notin $BeforeNames -and $_.ExecutablePath -ieq $Resident } | ForEach-Object Name)
}

function Remove-ProductIconKey([string]$Name, [string]$Resident) {
    if ($Name -notmatch '^[0-9]+$') { throw "Not a notification settings key: '$Name'." }
    $path = Join-Path $script:ProductIconSettings $Name
    if (!(Test-Path -LiteralPath $path)) { return }
    if ((Get-ItemProperty -LiteralPath $path).ExecutablePath -ine $Resident) { throw "Key $Name no longer names $Resident." }
    Remove-Item -LiteralPath $path -Recurse -Force
}

# --- restoring ---

function Remove-ProductFile([string]$Path) {
    for ($try = 1; ; $try++) {
        try { [IO.File]::Delete($Path); return }
        catch { if ($try -ge 5) { throw }; Start-Sleep -Milliseconds 200 }
    }
}

function Test-ProductUnder([string]$Path, [string]$Folder) {
    $Path.StartsWith($Folder.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)
}

# Put the profile back as the journal found it. Returns what could not be put back, in words;
# nothing in that list was removed or changed.
function Restore-ProductProfile($Journal) {
    $issues = [Collections.Generic.List[string]]::new()
    if ($Journal.Version -ne 1) { return @("the profile journal has version $($Journal.Version)") }

    foreach ($process in @($Journal.Processes)) {
        try {
            $id = [uint32]$process.ProcessId; $created = [long]$process.Created
            if (Test-ProductProcess $id $created) { Stop-ProductProcess $id $created }
        } catch { $issues.Add("$($process.Role) process $($process.ProcessId) could not be ended: $($_.Exception.Message)") }
    }

    # Files the journal names but that were left: the folder pass below must not take them.
    $leftFiles = @{}
    foreach ($file in @($Journal.Files)) {
        try {
            if (![IO.File]::Exists($file.Path)) { continue }
            $now = Get-ProductFileStamp $file.Path
            if ($now.Length -ne [string]$file.Length -or $now.Hash -ne $file.Hash) {
                $leftFiles[$file.Path.ToLowerInvariant()] = $true
                $issues.Add("$($file.Path) changed since the run wrote it; left in place")
                continue
            }
            Remove-ProductFile $file.Path
        } catch {
            $leftFiles[$file.Path.ToLowerInvariant()] = $true
            $issues.Add("$($file.Path): $($_.Exception.Message)")
        }
    }

    # The library: whole, and only when the run created it and knows every capture in it.
    $libraryLeft = $false
    $library = $Journal.Library
    if ([IO.Directory]::Exists($library.Path)) {
        if ($library.Existed) { $libraryLeft = $true }
        else {
            try {
                $unknown = @(Get-ProductLibraryIds $library.Path | Where-Object { $_ -notin @($Journal.CaptureIds) })
                if ($unknown.Count) {
                    $libraryLeft = $true
                    $issues.Add("$($library.Path) holds $($unknown.Count) capture(s) the run did not record (first: $($unknown[0])); the library and mdcap's data folders were left in place")
                } else { [LiveBatchTree]::Remove($library.Path) }
            } catch {
                $libraryLeft = $true
                $issues.Add("$($library.Path): $($_.Exception.Message)")
            }
        }
    }

    foreach ($folder in @($Journal.Exports, $Journal.Screenshots)) {
        if ($folder.Existed -or ![IO.Directory]::Exists($folder.Path)) { continue }
        try {
            $left = @([IO.Directory]::GetFileSystemEntries($folder.Path))
            if ($left.Count) { $issues.Add("$($folder.Path) holds $($left.Count) item(s) the run did not record; left in place") }
            else { [IO.Directory]::Delete($folder.Path, $false) }
        } catch { $issues.Add("$($folder.Path): $($_.Exception.Message)") }
    }

    foreach ($root in @($Journal.Roots)) {
        if (![IO.Directory]::Exists($root.Path)) { continue }
        # A library that stays may be in use: nothing around it is cleaned either.
        if ($libraryLeft -and (Test-ProductUnder $library.Path $root.Path)) { continue }
        try {
            $known = @{}
            foreach ($file in @($root.Files)) { $known[$file.Path.ToLowerInvariant()] = $file }
            $tree = Get-ProductTree $root.Path
            foreach ($path in $tree.Files) {
                if ([IO.Directory]::Exists($library.Path) -and (Test-ProductUnder $path $library.Path)) { continue }
                if ($leftFiles.ContainsKey($path.ToLowerInvariant())) { continue }
                $before = $known[$path.ToLowerInvariant()]
                try {
                    if (!$before) { Remove-ProductFile $path; continue }
                    $length = ([IO.FileInfo]$path).Length
                    $was = [long]$before.Length
                    if ($length -eq $was -and (Get-ProductFileHash $path) -eq $before.Hash) { continue }
                    if ($length -gt $was -and (Get-ProductFileHash $path $was) -eq $before.Hash) {
                        # Only appended to (a log): cut back to the bytes it had.
                        $stream = [IO.File]::Open($path, 'Open', 'Write', 'Read')
                        try { $stream.SetLength($was) } finally { $stream.Dispose() }
                        continue
                    }
                    $issues.Add("$path existed before the run and its contents changed; left as it is")
                } catch { $issues.Add("$path`: $($_.Exception.Message)") }
            }
            # Folders the run made, deepest first, when they are empty.
            $kept = @($root.Folders | ForEach-Object { $_.ToLowerInvariant() })
            foreach ($folder in @($tree.Folders | Sort-Object { $_.Length } -Descending)) {
                if ($folder.ToLowerInvariant() -in $kept -or ![IO.Directory]::Exists($folder)) { continue }
                if ([IO.Directory]::Exists($library.Path) -and
                    ($folder -ieq $library.Path -or (Test-ProductUnder $folder $library.Path))) { continue }
                if ([IO.File]::GetAttributes($folder) -band [IO.FileAttributes]::ReparsePoint) { continue }
                if (!@([IO.Directory]::GetFileSystemEntries($folder)).Count) { [IO.Directory]::Delete($folder, $false) }
            }
            if (!$root.Existed) {
                $left = @([IO.Directory]::GetFileSystemEntries($root.Path))
                if ($left.Count) { $issues.Add("$($root.Path) still holds $($left.Count) item(s); left in place") }
                else { [IO.Directory]::Delete($root.Path, $false) }
            }
        } catch { $issues.Add("$($root.Path): $($_.Exception.Message)") }
    }

    foreach ($key in @($Journal.Registry)) {
        try { Remove-ProductIconKey $key.Name $key.ExecutablePath }
        catch { $issues.Add("notification settings key $($key.Name): $($_.Exception.Message)") }
    }
    @($issues)
}
