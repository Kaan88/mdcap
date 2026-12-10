param(
    [Parameter(Mandatory)][ValidatePattern('^C:\\[a-zA-Z0-9_.-]+(\\[a-zA-Z0-9_.-]+)*$')][string]$Root,
    [Parameter(Mandatory)][ValidatePattern('^\d{8}-\d{6}-[a-f0-9]{8}$')][string]$Request,
    [Parameter(Mandatory)][ValidateSet('Claim','Deploy','Start','Finish','Restore','Retrieve','Clean','Release','Check')][string]$Action,
    [ValidateRange(1,365)][int]$OlderThanDays = 7
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($Root -match '(?:^|\\)\.\.?(?:\\|$)') { throw 'Unsafe batch root' }
$runs = Join-Path $Root 'runs'
$control = Join-Path $runs "request-$Request"
$source = Join-Path $Root 'src'
$lease = Join-Path $Root 'deployment.lock'
$mainTask = "mdcap-live-batch-$Request"
$restoreTask = "mdcap-live-batch-restore-$Request"
$requestPattern = '^\d{8}-\d{6}-[a-f0-9]{8}$'
$runPattern = '^\d{8}-\d{6}-\d{3}-\d+$'
$configPath = Join-Path $control 'config.json'

function Assert-PlainPath([string]$Path) {
    $current = [IO.Path]::GetFullPath($Path)
    while ($current) {
        $item = Get-Item -LiteralPath $current -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Reparse point on remote batch path: $current"
        }
        $current = [IO.Path]::GetDirectoryName($current)
    }
}

function Assert-Lease {
    if (![IO.File]::Exists($lease) -or [IO.File]::ReadAllText($lease) -ne $Request) {
        throw "Request $Request does not own the shared deployment at $Root."
    }
}

function Get-RunPath {
    $pointer = Join-Path $control 'run-path.txt'
    if (![IO.File]::Exists($pointer)) { return }
    $path = [IO.Path]::GetFullPath([IO.File]::ReadAllText($pointer).Trim())
    if ((Split-Path -Parent $path) -ne $runs -or (Split-Path -Leaf $path) -notmatch $runPattern) {
        throw 'Run pointer is outside the requested root.'
    }
    Assert-PlainPath $path
    return $path
}

function Remove-PlainTree([string]$Path, [string]$Parent, [string]$Name) {
    $full = [IO.Path]::GetFullPath($Path)
    if ((Split-Path -Parent $full) -ne $Parent -or (Split-Path -Leaf $full) -ne $Name) {
        throw "Unexpected cleanup path: $full"
    }
    if (![IO.Directory]::Exists($full)) { return }
    Assert-PlainPath $full
    # Do not recurse through a leftover volume, junction, or symlink in PS 5.1.
    $pending = [System.Collections.Generic.Stack[string]]::new()
    $pending.Push($full)
    while ($pending.Count) {
        foreach ($entry in Get-ChildItem -LiteralPath ($pending.Pop()) -Force -ErrorAction Stop) {
            if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Retained $full because it contains a reparse point: $($entry.FullName)"
            }
            if ($entry.PSIsContainer) { $pending.Push($entry.FullName) }
        }
    }
    Remove-Item -LiteralPath $full -Recurse -Force
}

function Get-RequestTask([string]$Name) {
    Get-ScheduledTask -TaskPath '\' -TaskName $Name -ErrorAction SilentlyContinue
}

function Remove-RequestTask([string]$Name) {
    if ($Name -notin @($mainTask, $restoreTask)) { throw 'Refusing to touch any other scheduled task.' }
    $current = Get-RequestTask $Name
    if (!$current) { return }
    try {
        if ($current.State -in @('Running', 'Queued')) {
            Stop-ScheduledTask -TaskPath '\' -TaskName $Name
            $deadline = [DateTime]::UtcNow.AddSeconds(25)
            do {
                $current = Get-RequestTask $Name
                if (!$current -or $current.State -notin @('Running', 'Queued')) { return }
                Start-Sleep -Milliseconds 300
            } while ([DateTime]::UtcNow -lt $deadline)
            throw "Task remained active after stop: $Name"
        }
    } finally {
        if (Get-RequestTask $Name) { Unregister-ScheduledTask -TaskPath '\' -TaskName $Name -Confirm:$false }
    }
}

function Start-RequestTask([string]$Name, [switch]$Recovery) {
    $config = [IO.File]::ReadAllText($configPath) | ConvertFrom-Json
    if ($config.RunAs -notmatch '^[a-zA-Z0-9_.-]+\\[a-zA-Z0-9_.-]+$') { throw 'Invalid interactive principal.' }
    $worker = Join-Path $source 'scripts\live-batch-task.ps1'
    $ps = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $params = "-NoLogo -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File $worker -Control $control"
    if ($Recovery) { $params += ' -Recovery' }
    $principal = New-ScheduledTaskPrincipal -UserId $config.RunAs -LogonType Interactive -RunLevel Highest
    $limit = if ($Recovery) { New-TimeSpan -Minutes 10 } else { New-TimeSpan -Hours 4 }
    $settings = New-ScheduledTaskSettingsSet -Priority 4 -ExecutionTimeLimit $limit -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    $taskAction = New-ScheduledTaskAction -Execute $ps -Argument $params
    # No trigger. A request runs only after this explicit /Run.
    Register-ScheduledTask -TaskPath '\' -TaskName $Name -Action $taskAction -Principal $principal -Settings $settings | Out-Null
    & (Join-Path $env:SystemRoot 'System32\schtasks.exe') /Run /TN "\$Name"
    if ($LASTEXITCODE -ne 0) { throw "Could not start interactive task $Name. Verify that $($config.RunAs) is signed in." }
}

function New-LogsArchive {
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $runDirectory = Get-RunPath
    $final = Join-Path $control 'logs.zip'
    $pending = Join-Path $control 'logs.pending.zip'
    [IO.File]::Delete($pending)
    $manifest = [System.Collections.Generic.List[string]]::new()
    $remaining = 128MB
    $manifest.Add('Bytes,Path on laptop,Disposition')
    $archive = [IO.Compression.ZipFile]::Open($pending, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in @('launcher.log', 'restore-task.log', 'restore-ssh.log', 'complete.txt', 'restore-complete.txt')) {
            $path = Join-Path $control $name
            if ([IO.File]::Exists($path) -and (Get-Item -LiteralPath $path).Length -le 8MB) {
                [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $path, $name)
            }
        }
        if ($runDirectory) {
            $directories = [System.Collections.Generic.Stack[string]]::new()
            $directories.Push($runDirectory)
            while ($directories.Count) {
                foreach ($file in Get-ChildItem -LiteralPath ($directories.Pop()) -Force) {
                    if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) { continue }
                    $relative = $file.FullName.Substring($runDirectory.Length + 1).Replace('\', '/')
                    if ($file.PSIsContainer) {
                        if ($file.Name -notin @('tmp','edge-profile','vhd-mounts')) { $directories.Push($file.FullName) }
                        continue
                    }
                    $allowedLog = $file.Extension -in @('.txt','.log','.csv','.md','.json') -and
                        $file.Name -notin @('restore.json','restored.json') -and
                        ($relative -notmatch '(?i)(^|/)library/' -or $file.Name -in @('recorder.log','completion.log'))
                    $allowedImage = $file.Extension -eq '.png' -and $relative -match '^r19c/bar-and-pill/[^/]+\.png$'
                    if (($allowedLog -or $allowedImage) -and $file.Length -le 8MB -and $file.Length -le $remaining) {
                        [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.FullName, "run/$relative")
                        $remaining -= $file.Length
                    } elseif (($allowedLog -or $allowedImage) -or $file.Extension -in @('.mp4','.vhd','.vhdx','.png','.mkv')) {
                        $manifest.Add(('{0},"{1}",left on laptop' -f $file.Length, $relative.Replace('"', '""')))
                    }
                }
            }
        }
        $writer = [IO.StreamWriter]::new($archive.CreateEntry('retained-files.csv').Open())
        try { foreach ($line in $manifest) { $writer.WriteLine($line) } } finally { $writer.Dispose() }
    } finally { $archive.Dispose() }
    if ([IO.File]::Exists($final)) { [IO.File]::Replace($pending, $final, [NullString]::Value) }
    else { [IO.File]::Move($pending, $final) }
}

Assert-PlainPath $control
Assert-PlainPath $source
Assert-PlainPath $lease
switch ($Action) {
    Claim {
        if ([IO.DriveInfo]::new('C:\').AvailableFreeSpace -lt 15GB -and !(Test-Path -LiteralPath (Join-Path $control 'clean.request'))) {
            throw 'At least 15 GiB free on laptop C: is required.'
        }
        try { $handle = [IO.File]::Open($lease, 'CreateNew', 'Write', 'None') } catch {
            $holder = if ([IO.File]::Exists($lease)) { [IO.File]::ReadAllText($lease) } else { 'unknown' }
            throw "Shared source held by request $holder. Use its -Resume or -Restore with -RemoteRoot $Root."
        }
        try {
            $bytes = [Text.Encoding]::ASCII.GetBytes($Request)
            $handle.Write($bytes, 0, $bytes.Length)
            $handle.Flush($true)
        } finally { $handle.Dispose() }
    }
    Deploy {
        Assert-Lease
        $staging = Join-Path $control 'staging'
        $tar = Join-Path $control 'source.tar.gz'
        [IO.Directory]::CreateDirectory($staging) | Out-Null
        [IO.Directory]::CreateDirectory($source) | Out-Null
        try {
            & (Join-Path $env:SystemRoot 'System32\tar.exe') -xzf $tar -C $staging
            if ($LASTEXITCODE -ne 0) { throw 'Vendored source extraction failed.' }
            Assert-PlainPath (Join-Path $source 'target')
            foreach ($required in 'live-batch-task.ps1', 'live-batch-restore.ps1', 'live-batch-parse.ps1') {
                if (!(Test-Path -LiteralPath (Join-Path $staging "scripts\$required") -PathType Leaf)) {
                    throw 'Archive missing the reviewed batch task or recovery scripts.'
                }
            }
            # Reuse the complete vendor tree if the lockfile matches. Preserve repository
            # timestamps on identical files so a new git archive does not dirty every crate.
            $vendorStamp = Join-Path $Root 'vendor-lock.sha256'
            $lockHash = (Get-FileHash -LiteralPath (Join-Path $staging 'Cargo.lock')).Hash
            $vendorCached = [IO.File]::Exists($vendorStamp) -and [IO.File]::ReadAllText($vendorStamp) -eq $lockHash -and
                [IO.Directory]::Exists((Join-Path $source 'vendor'))
            if (!$vendorCached) { [IO.File]::Delete($vendorStamp) }
            foreach ($rootFile in Get-ChildItem -LiteralPath $staging -Force | Where-Object Name -ne 'vendor') {
                $files = if ($rootFile.PSIsContainer) { Get-ChildItem -LiteralPath $rootFile.FullName -File -Recurse -Force } else { $rootFile }
                foreach ($file in $files) {
                    $oldPath = Join-Path $source $file.FullName.Substring($staging.Length + 1)
                    Assert-PlainPath $oldPath
                    $old = Get-Item -LiteralPath $oldPath -Force -ErrorAction SilentlyContinue
                    if ($old -and !$old.PSIsContainer -and $old.Length -eq $file.Length -and
                        (Get-FileHash -LiteralPath $oldPath).Hash -eq (Get-FileHash -LiteralPath $file.FullName).Hash) {
                        [IO.File]::SetLastWriteTimeUtc($file.FullName, $old.LastWriteTimeUtc)
                    }
                }
            }
            $excluded = if ($vendorCached) { @('target', 'vendor') } else { @('target') }
            & (Join-Path $env:SystemRoot 'System32\robocopy.exe') $staging $source /MIR /XJ /SL /XD @excluded /R:2 /W:1 /NFL /NDL /NJH /NJS
            if ($LASTEXITCODE -ge 8) { throw "Source synchronization failed (robocopy $LASTEXITCODE)." }
            [IO.File]::WriteAllText($vendorStamp, $lockHash)
            [IO.File]::Delete($tar)
            if ([IO.DriveInfo]::new('C:\').AvailableFreeSpace -lt 15GB) { throw 'Staging left less than 15 GiB free on C:.' }
        } finally { Remove-PlainTree $staging $control 'staging' }
    }
    Start { Assert-Lease; Start-RequestTask $mainTask }
    Check {
        if (![IO.File]::Exists($configPath)) { throw "Request $Request was not found under $Root." }
        if ([IO.File]::Exists((Join-Path $control 'restore-complete.txt')) -or
            [IO.File]::Exists((Join-Path $control 'restore-started.lock')) -or (Get-RequestTask $restoreTask)) {
            'RESTORE'
        } else { 'MAIN' }
    }
    Finish {
        try { Remove-RequestTask $mainTask }
        finally { Remove-RequestTask $restoreTask }
    }
    Restore {
        $runDirectory = Get-RunPath
        if (!$runDirectory -or ![IO.File]::Exists((Join-Path $runDirectory 'restore.json'))) { 'RESTORED'; break }
        if ([IO.File]::Exists($lease)) { Assert-Lease }
        $batch = Join-Path $source 'scripts\live-batch.ps1'
        try { & $batch -Restore $runDirectory -StorageOnly *> (Join-Path $control 'restore-ssh.log') }
        catch { [IO.File]::AppendAllText((Join-Path $control 'restore-ssh.log'), ($_ | Out-String)) }
        foreach ($name in 'restore-started.lock', 'restore-complete.txt', 'restore-complete.txt.tmp') {
            [IO.File]::Delete((Join-Path $control $name))
        }
        Start-RequestTask $restoreTask -Recovery | Out-Host
        'RESTORING'
    }
    Retrieve { New-LogsArchive }
    Clean {
        Assert-Lease
        $cutoff = (Get-Date).AddDays(-$OlderThanDays)
        foreach ($entry in Get-ChildItem -LiteralPath $runs -Directory -Force) {
            if ($entry.LastWriteTime -ge $cutoff -or ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint)) { continue }
            if ($entry.Name -match $runPattern) {
                if (Test-Path -LiteralPath (Join-Path $entry.FullName 'restore.json')) { continue }
            } elseif ($entry.Name.StartsWith('request-') -and $entry.Name.Substring(8) -match $requestPattern) {
                $old = $entry.Name.Substring(8)
                if ((Get-RequestTask "mdcap-live-batch-$old") -or (Get-RequestTask "mdcap-live-batch-restore-$old")) { continue }
                $pointer = Join-Path $entry.FullName 'run-path.txt'
                if ([IO.File]::Exists($pointer)) {
                    $oldRun = [IO.Path]::GetFullPath([IO.File]::ReadAllText($pointer).Trim())
                    if ((Split-Path -Parent $oldRun) -ne $runs -or (Split-Path -Leaf $oldRun) -notmatch $runPattern -or
                        (Test-Path -LiteralPath (Join-Path $oldRun 'restore.json'))) { continue }
                }
            } else { continue }
            try { Remove-PlainTree $entry.FullName $runs $entry.Name }
            catch { Write-Warning $_.Exception.Message }
        }
        if ([IO.Directory]::Exists($source)) {
            foreach ($entry in Get-ChildItem -LiteralPath $source -Directory -Force) {
                if ($entry.Name -match $requestPattern -and $entry.LastWriteTime -lt $cutoff) {
                    try { Remove-PlainTree $entry.FullName $source $entry.Name }
                    catch { Write-Warning $_.Exception.Message }
                }
            }
        }
    }
    Release {
        if ([IO.File]::Exists($lease) -and [IO.File]::ReadAllText($lease) -eq $Request) {
            [IO.File]::Delete($lease)
        }
    }
}
