param(
    [Parameter(Mandatory)][string]$Root,
    [Parameter(Mandatory)][ValidatePattern('^\d{8}-\d{6}-[a-f0-9]{8}$')][string]$Request,
    [Parameter(Mandatory)][ValidateSet('Claim','Deploy','Start','Finish','CancelMain','Restore','Retrieve','Clean','Release','Check','Pending','RetireOldRoot','PollMain','PollRestore','StorageCleanup','Preflight','DiscardPreflight')][string]$Action,
    [ValidateRange(1,365)][int]$OlderThanDays = 7,
    [switch]$RetryRecovery
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$runs = Join-Path $Root 'runs'
$control = Join-Path $runs "request-$Request"
$state = Join-Path $control 'state'
$lease = Join-Path $Root 'deployment.lock'
$mainTask = "mdcap-live-batch-$Request"
$restoreTask = "mdcap-live-batch-restore-$Request"
$requestPattern = '^request-\d{8}-\d{6}-[a-f0-9]{8}$'
$runPattern = '^\d{8}-\d{6}-\d{3}-\d+$'
$storage = Join-Path $control 'storage'
$diskJournal = Join-Path $storage 'restore.json'
$configPath = Join-Path $control 'config.json'
Assert-RemoteProtected $configPath
$config = [IO.File]::ReadAllText($configPath) | ConvertFrom-Json
if ($config.Request -ne $Request -or $config.RunAs -notmatch '^[a-zA-Z0-9_.-]+\\[a-zA-Z0-9_.-]+$') { throw 'Invalid protected request configuration.' }
$preflightRequest = $config.PSObject.Properties['PreflightRemote'] -and $config.PreflightRemote
$runSid = [Security.Principal.NTAccount]::new($config.RunAs).Translate([Security.Principal.SecurityIdentifier])
$deployments = Join-Path $Root 'deployments'
$source = if ($config.Commit) { Get-RemoteDeploymentPath $Root $config.Commit }
$hostTemp = Join-Path $control 'host-temp'
Assert-RemoteProtected $hostTemp
$env:TEMP = $hostTemp
$env:TMP = $hostTemp
Add-Type -Path (Join-Path $control 'host-native.cs')

function Assert-PlainPath([string]$Path) {
    $current = [IO.Path]::GetFullPath($Path)
    while ($current) {
        $item = Get-Item -LiteralPath $current -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Reparse point: $current" }
        $current = [IO.Path]::GetDirectoryName($current)
    }
}

function Assert-RequestOwner([string]$Directory) {
    Assert-RemoteProtected $Directory
    $marker = Join-Path $Directory 'request.v2'
    Assert-RemoteProtected $marker
    if ([IO.File]::ReadAllText($marker) -cne (Split-Path -Leaf $Directory)) { throw 'Unrecognized request marker.' }
}

function Enter-DeploymentLease {
    if ([IO.File]::Exists($lease)) {
        Assert-RemoteProtected $lease
        $holder = [IO.File]::ReadAllText($lease)
        if ($holder -eq $Request) { return }
        throw "Deployment held by request $holder. Use its -Resume or -Restore with -RemoteRoot $Root."
    }
    Write-RemoteProtectedText $lease $Request
}

function Assert-Lease {
    Assert-RemoteProtected $lease
    if ([IO.File]::ReadAllText($lease) -ne $Request) { throw "Request $Request does not own the deployment." }
}

function Get-RunPath([string]$Directory = $control) {
    $output = Join-Path $Directory 'state'
    $pointer = Join-Path $output 'run-path.txt'
    if (![IO.File]::Exists($pointer)) { return }
    Assert-PlainPath $pointer
    $text = [IO.StreamReader]::new([LiveBatchTree]::ReadFile($Directory, 'state\run-path.txt'))
    try {
        if ($text.BaseStream.Length -gt 1024) { throw 'Oversized run pointer.' }
        $line = $text.ReadLine()
        if (!$line -or $line.Length -gt 1024 -or !$text.EndOfStream) { throw 'Invalid run pointer.' }
        $path = [IO.Path]::GetFullPath($line)
    } finally { $text.Dispose() }
    if ((Split-Path -Parent $path) -ne $output -or (Split-Path -Leaf $path) -notmatch $runPattern) {
        throw 'Run pointer is outside the request output directory.'
    }
    Assert-PlainPath $path
    return $path
}

function Read-RequestNumber([string]$Leaf) {
    if (!(Test-Path -LiteralPath (Join-Path $state $Leaf))) { return }
    try { $file = [LiveBatchTree]::ReadFile($control, "state\$Leaf") }
    catch {
        $native = $_.Exception.InnerException
        if ($native -is [ComponentModel.Win32Exception] -and $native.NativeErrorCode -in 2, 3, 32) { return }
        throw
    }
    try {
        if (!$file.Length) { return }
        if ($file.Length -gt 10) { throw 'Oversized task marker.' }
        $reader = [IO.StreamReader]::new($file)
        try { $value = $reader.ReadToEnd() } finally { $reader.Dispose() }
        $number = 0
        if ($value -cnotmatch '^[0-9]{1,10}\z' -or ![int]::TryParse($value, [ref]$number)) { throw 'Invalid numeric task marker.' }
        return $number
    } finally { $file.Dispose() }
}

function Get-RequestPoll([string]$Kind) {
    $exitCode = Read-RequestNumber "${Kind}complete.txt"
    if ($null -ne $exitCode) { return "DONE $exitCode" }
    $workerPid = Read-RequestNumber "${Kind}started.lock"
    if (!$workerPid) { return 'STARTING' }
    $process = Get-Process -Id $workerPid -ErrorAction SilentlyContinue
    if ($process -and $process.ProcessName -eq 'powershell') { return 'RUNNING' }
    $exitCode = Read-RequestNumber "${Kind}complete.txt"
    if ($null -ne $exitCode) { return "DONE $exitCode" }
    return 'EXITED'
}

function Get-RequestTask([string]$Name) {
    Get-ScheduledTask -TaskPath '\' -TaskName $Name -ErrorAction SilentlyContinue
}

function Remove-RequestTask([string]$Name, [switch]$StopMain) {
    if ($Name -notin @($mainTask, $restoreTask) -or ($StopMain -and $Name -ne $mainTask)) {
        throw 'Refusing to touch an unrelated task or to stop a recovery worker.'
    }
    $current = Get-RequestTask $Name
    if (!$current) { return }
    if ($current.State -in @('Running', 'Queued')) {
        if (!$StopMain) { throw "Task still active: $Name" }
        Stop-ScheduledTask -TaskPath '\' -TaskName $Name
        $deadline = [DateTime]::UtcNow.AddSeconds(25)
        do {
            $current = Get-RequestTask $Name
            if (!$current -or $current.State -notin @('Running', 'Queued')) { break }
            Start-Sleep -Milliseconds 300
        } while ([DateTime]::UtcNow -lt $deadline)
        if ($current -and $current.State -in @('Running', 'Queued')) { throw "Task remained active after stop: $Name" }
    }
    if ($current) { Unregister-ScheduledTask -TaskPath '\' -TaskName $Name -Confirm:$false }
}

function Assert-Deployment {
    if (!$source) { throw 'Request does not specify a commit.' }
    Assert-RemoteDirectoryAcl $deployments $runSid.Value
    Assert-RemoteDirectoryAcl $source $runSid.Value
    Assert-RemoteDirectoryAcl (Join-Path $source 'target') $runSid.Value -Output
    $stamp = Join-Path $source 'deployment.v2'
    Assert-RemoteProtected $stamp
    if ([IO.File]::ReadAllText($stamp) -cne "$($config.Commit)/$runSid") { throw 'Deployment commit or build account does not match.' }
    Assert-RemoteProtected (Join-Path $source 'scripts')
}

function New-RequestTemp {
    $temp = Get-RemoteBatchTempPath $Root $Request
    $parent = Split-Path -Parent $temp
    if (![IO.Directory]::Exists($parent)) { New-RemoteProtectedDirectory $parent $runSid.Value }
    Assert-RemoteDirectoryAcl $parent $runSid.Value
    if ((Test-Path -LiteralPath $temp) -or (Test-Path -LiteralPath "$temp.owner")) {
        throw "The short TEMP slot already exists: $temp"
    }
    Write-RemoteProtectedText "$temp.owner" $Request
    New-RemoteProtectedDirectory $temp $runSid.Value -Output
}

function Clear-RequestTemp([string]$RequestId = $Request) {
    $parent = Join-Path $Root 't'
    if (!(Test-Path -LiteralPath $parent)) { return }
    Assert-RemoteDirectoryAcl $parent $runSid.Value
    $temp = Get-RemoteBatchTempPath $Root $RequestId
    $marker = "$temp.owner"
    if (!(Test-Path -LiteralPath $marker)) { return }
    Assert-RemoteProtected $marker
    if ([IO.File]::ReadAllText($marker) -cne $RequestId) { return }
    if (Test-Path -LiteralPath $temp) {
        Assert-RemoteDirectoryAcl $temp $runSid.Value -Output
        [LiveBatchTree]::Remove($temp)
    }
    [IO.File]::Delete($marker)
}

function Register-RequestTask([string]$Name, [switch]$Recovery) {
    Assert-Deployment
    $worker = Join-Path $source 'scripts\live-batch-task.ps1'
    Assert-RemoteProtected $worker
    $ps = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $params = "-NoLogo -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File $worker -Control $control"
    if ($Recovery) { $params += ' -Recovery' }
    $principal = New-ScheduledTaskPrincipal -UserId $config.RunAs -LogonType Interactive -RunLevel Limited
    $limit = if ($Recovery) { New-TimeSpan -Minutes 10 } else { New-TimeSpan -Hours 4 }
    $settings = New-ScheduledTaskSettingsSet -Priority 4 -ExecutionTimeLimit $limit -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    $taskAction = New-ScheduledTaskAction -Execute $ps -Argument $params
    Register-ScheduledTask -TaskPath '\' -TaskName $Name -Action $taskAction -Principal $principal -Settings $settings | Out-Null
}

function Start-RequestTask([string]$Name, [switch]$Recovery) {
    if ($preflightRequest) { throw 'A remote preflight task cannot be started by the launcher.' }
    Register-RequestTask $Name -Recovery:$Recovery
    & (Join-Path $env:SystemRoot 'System32\schtasks.exe') /Run /TN "\$Name"
    if ($LASTEXITCODE -ne 0) { throw "Could not start interactive task $Name. Verify that $($config.RunAs) is signed in." }
}

function Initialize-RequestWorker {
    Assert-Lease
    Assert-Deployment
    if ([LiveBatchDesktop]::ACLine() -ne 'Online') { throw 'Laptop requires AC power.' }
    if ((Get-RequestTask $mainTask) -or (Test-Path -LiteralPath $state)) { throw 'Request has already been prepared.' }
    New-RemoteProtectedDirectory $state $runSid.Value -Output
    New-RequestTemp
}

function Clear-RequestStorage {
    if (![IO.File]::Exists($diskJournal)) { return }
    . (Join-Path $control 'host-restore.ps1')
    Assert-RemoteProtected $storage
    Assert-RemoteProtected $diskJournal
    $disk = [IO.File]::ReadAllText($diskJournal) | ConvertFrom-Json
    $issues = @(foreach ($entry in @($disk.Vhds)) {
        try { Clear-BatchVhd $storage $entry } catch { "$($entry.Mode): $($_.Exception.Message)" }
    })
    if ($issues.Count) { throw ($issues -join '; ') }
    [IO.File]::Delete($diskJournal)
}
function New-RequestStorage {
    if ('r26' -in $config.Skipped -or ($config.Phases.Count -and 'r26' -notin $config.Phases)) { return }
    . (Join-Path $control 'host-restore.ps1')
    . (Join-Path $control 'host-disk.ps1')
    . (Join-Path $control 'host-stages.ps1')
    if (Test-Path -LiteralPath $storage) { throw 'Request already has a storage directory.' }
    New-RemoteProtectedDirectory $storage $runSid.Value
    $disk = [pscustomobject]@{ Vhds = @() }
    $results = @(foreach ($mode in 'disk-start-refused', 'low-disk', 'short-scratch', 'enospc') {
        if (!(Test-BatchStageSelected 'r26' $mode $config.Only)) { continue }
        if ([IO.DriveInfo]::new('C:\').AvailableFreeSpace -lt 18GB) {
            [pscustomobject]@{ Mode = $mode; VolumeGuid = ''; Status = 'SKIPPED'; Reason = 'Need 18 GiB free on C: to retain the 15 GiB build reserve after VHD setup.' }
            continue
        }
        try {
            $entry = New-BatchDiskFixture $storage $mode {
                param($Fixture)
                if ($Fixture -notin $disk.Vhds) { $disk.Vhds = @($disk.Vhds) + $Fixture }
                Write-BatchJournal $storage $disk
                Set-RemoteTrustedOwner $diskJournal
            } {
                param($Spec)
                $worker = [Diagnostics.ProcessStartInfo]::new((Join-Path $env:SystemRoot 'System32\diskpart.exe'))
                $worker.Arguments = "/s $Spec"
                $worker.UseShellExecute = $false
                $worker.CreateNoWindow = $true
                $process = [Diagnostics.Process]::Start($worker)
                try {
                    if (!$process.WaitForExit(120000)) { $process.Kill(); throw 'diskpart setup timed out.' }
                    if ($process.ExitCode -ne 0) { throw "diskpart returned $($process.ExitCode)." }
                } finally { $process.Dispose() }
            }
            # State under the host root remains protected. Only the new NTFS volume
            # grants the interactive account write access via its volume GUID.
            & (Join-Path $env:SystemRoot 'System32\icacls.exe') ($entry.Mount + '\.') /grant "*${runSid}:(OI)(CI)M" | Out-Host
            if ($LASTEXITCODE -ne 0) { throw 'Could not grant the limited worker access to its VHD.' }
            $entry
        } catch { [pscustomobject]@{ Mode = $mode; VolumeGuid = ''; Status = 'ERROR'; Reason = $_.Exception.Message } }
    })
    Write-RemoteProtectedText (Join-Path $storage 'ready.json') (ConvertTo-Json -InputObject $results -Depth 5)
}

function New-LogsArchive {
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $runDirectory = Get-RunPath
    $final = Join-Path $control 'logs.zip'
    $pending = Join-Path $control 'logs.pending.zip'
    [IO.File]::Delete($pending)
    $manifest = [System.Collections.Generic.List[string]]::new()
    $manifest.Add('Bytes,Path on laptop,Disposition')
    # Reserve space for an incompressible ZIP's headers, the manifest and summaries.
    $budget = @{ Bytes = 122MB; Entries = 4096; ManifestBytes = 2MB }
    $archive = [IO.Compression.ZipFile]::Open($pending, [IO.Compression.ZipArchiveMode]::Create)
    try {
        function Add-FrozenLog([string]$Path, [string]$Entry) {
            if ($budget.Entries -le 0 -or ![IO.File]::Exists($Path)) { return $false }
            Assert-PlainPath $Path
            # Open with no write/delete sharing so length and contents stay consistent.
            $input = [LiveBatchTree]::ReadFile($control, $Path.Substring($control.Length + 1))
            try {
                if ($input.Length -gt 8MB -or $input.Length -gt $budget.Bytes) { return $false }
                $target = $archive.CreateEntry($Entry).Open()
                try { $input.CopyTo($target) } finally { $target.Dispose() }
                $budget.Entries--
                $budget.Bytes -= $input.Length
                return $true
            } finally { $input.Dispose() }
        }
        if ($runDirectory) {
            foreach ($name in 'summary.md', 'summary.csv') { [void](Add-FrozenLog (Join-Path $runDirectory $name) "run/$name") }
        }
        foreach ($name in 'launcher.log', 'restore-task.log', 'complete.txt', 'restore-complete.txt','worker-token.txt','restore-worker-token.txt') {
            [void](Add-FrozenLog (Join-Path $state $name) $name)
        }
        [void](Add-FrozenLog (Join-Path $storage 'vhd-cleanup.log') 'vhd-cleanup.log')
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
                    if ($relative -in 'summary.md', 'summary.csv') { continue }
                    $allowedLog = $file.Extension -in @('.txt','.log','.csv','.md','.json') -and
                        $file.Name -notin @('restore.json','restored.json') -and
                        ($relative -notmatch '(?i)(^|/)library/' -or $file.Name -in @('recorder.log','completion.log'))
                    $allowedImage = $file.Extension -eq '.png' -and $relative -match '^r19c/bar-and-pill/[^/]+\.png$'
                    if (($allowedLog -or $allowedImage) -and (Add-FrozenLog $file.FullName "run/$relative")) { continue }
                    if (($allowedLog -or $allowedImage -or $file.Extension -in '.mp4','.vhd','.vhdx','.png','.mkv') -and $budget.ManifestBytes -gt 0) {
                        $row = '{0},"{1}",left on laptop' -f $file.Length, $relative.Replace('"', '""')
                        $budget.ManifestBytes -= [Text.Encoding]::UTF8.GetByteCount($row) + 2
                        if ($budget.ManifestBytes -gt 0) { $manifest.Add($row) }
                    }
                }
            }
        }
        if ($budget.ManifestBytes -le 0) { $manifest.Add(',,manifest size limit reached') }
        $writer = [IO.StreamWriter]::new($archive.CreateEntry('retained-files.csv').Open())
        try { foreach ($line in $manifest) { $writer.WriteLine($line) } } finally { $writer.Dispose() }
    } finally { $archive.Dispose() }
    if ((Get-Item -LiteralPath $pending).Length -gt 128MB) {
        [IO.File]::Delete($pending)
        throw 'Logs ZIP exceeded the 128 MiB retrieval ceiling.'
    }
    if ([IO.File]::Exists($final)) { [IO.File]::Replace($pending, $final, [NullString]::Value) }
    else { [IO.File]::Move($pending, $final) }
}

Assert-RemoteBatchRoot $Root $runSid.Value
Assert-RemoteDirectoryAcl $runs $runSid.Value
Assert-RemoteDirectoryAcl $control $runSid.Value
Assert-RequestOwner $control
$mutex = [Threading.Mutex]::new($false, 'Global\mdcap-remote-live-batch-host-v2')
try {
    try { $locked = $mutex.WaitOne(30000) } catch [Threading.AbandonedMutexException] { $locked = $true }
    if (!$locked) { throw 'Another host operation is in progress. Resume this request after it completes.' }
    try {
        switch ($Action) {
            Claim {
                if (!$config.Clean -and [LiveBatchDesktop]::ACLine() -ne 'Online') { throw 'Laptop requires AC power.' }
                if (!$config.Clean -and [IO.DriveInfo]::new('C:\').AvailableFreeSpace -lt 15GB) {
                    throw 'At least 15 GiB free on laptop C: is required.'
                }
                Enter-DeploymentLease
                if (!$config.Clean) {
                    foreach ($old in Get-ChildItem -LiteralPath $runs -Directory) {
                        if ($old.Name -notmatch $requestPattern -or $old.Name -eq "request-$Request") { continue }
                        Assert-RequestOwner $old.FullName
                        $prior = Get-RunPath $old.FullName
                        if ((Test-Path -LiteralPath (Join-Path $old.FullName 'storage\restore.json')) -or
                            ($prior -and (Test-Path -LiteralPath (Join-Path $prior 'restore.json')))) {
                            throw "Pending recovery for $($old.Name.Substring(8)). Run -Restore with -RemoteRoot $Root."
                        }
                    }
                }
            }
            Deploy {
                Assert-Lease
                $tar = Join-Path $control 'source.tar.gz'
                $stamp = Join-Path $control 'archive.sha256'
                Assert-RemoteProtected $tar
                Assert-RemoteProtected $stamp
                if ((Get-FileHash -LiteralPath $tar).Hash -cne [IO.File]::ReadAllText($stamp)) { throw 'Source archive hash mismatch.' }
                if (!$source) { throw 'Invalid source revision.' }
                if (![IO.Directory]::Exists($deployments)) { New-RemoteProtectedDirectory $deployments $runSid.Value }
                Assert-RemoteDirectoryAcl $deployments $runSid.Value
                if (![IO.Directory]::Exists($source)) {
                    $staging = Join-Path $control 'staging'
                    if (Test-Path -LiteralPath $staging) { throw 'Staging directory already exists.' }
                    New-RemoteProtectedDirectory $staging $runSid.Value
                    try {
                        $bsdtar = Join-Path $env:SystemRoot 'System32\tar.exe'
                        $entries = & $bsdtar -tf $tar
                        if ($LASTEXITCODE -ne 0 -or !$entries -or @($entries | Where-Object {
                            $_ -notmatch '^\./' -or $_ -match '[:\\]|(?:^|/)\.\.(?:/|$)|^\./target(?:/|$)|^\./deployment\.v2$'
                        }).Count) { throw 'Unexpected path in source archive.' }
                        $details = & $bsdtar -tvf $tar
                        if ($LASTEXITCODE -ne 0 -or @($details | Where-Object { $_ -notmatch '^[-d]' }).Count) {
                            throw 'Only regular files and directories are allowed in source archives.'
                        }
                        & $bsdtar -xzf $tar -C $staging --no-same-owner --no-same-permissions
                        if ($LASTEXITCODE -ne 0) { throw 'Vendored source extraction failed.' }
                        foreach ($required in 'live-batch-task.ps1', 'live-batch-remote-acl.ps1', 'live-batch-disk.ps1', 'live-batch-retire.ps1') {
                            if (![IO.File]::Exists((Join-Path $staging "scripts\$required"))) {
                                throw 'Source predates the ProgramData deployment protocol.'
                            }
                        }
                        Set-RemoteTrustedOwner $staging -Tree
                        $target = Join-Path $staging 'target'
                        New-RemoteProtectedDirectory $target $runSid.Value -Output
                        Write-RemoteProtectedText (Join-Path $staging 'deployment.v2') "$($config.Commit)/$runSid"
                        [IO.Directory]::Move($staging, $source)
                    } finally {
                        if ([IO.Directory]::Exists($staging)) { [LiveBatchTree]::Remove($staging) }
                    }
                }
                Assert-Deployment
                [IO.File]::Delete($tar)
            }
            Start {
                if ($preflightRequest) { throw 'A preflight request cannot start the worker.' }
                Initialize-RequestWorker
                New-RequestStorage
                Start-RequestTask $mainTask
            }
            Preflight {
                if (!$preflightRequest) { throw 'Expected a remote preflight request.' }
                Initialize-RequestWorker
                Register-RequestTask $mainTask
                $registration = Get-RequestTask $mainTask
                if (!$registration -or $registration.State -ne 'Ready') { throw 'The preflight task was not registered in the Ready state.' }
                'Remote deployment and limited task registration verified.'
            }
            DiscardPreflight {
                if (!$preflightRequest) { throw 'Refusing to discard a live request.' }
                if ((Get-RunPath) -or [IO.File]::Exists($diskJournal)) { throw 'The preflight request unexpectedly contains live state.' }
                Remove-RequestTask $mainTask
                Clear-RequestTemp
                $discard = Join-Path $runs ".incoming-$Request"
                [IO.Directory]::Move($control, $discard)
                if ([IO.File]::Exists($lease)) {
                    Assert-RemoteProtected $lease
                    if ([IO.File]::ReadAllText($lease) -ceq $Request) { [IO.File]::Delete($lease) }
                }
                [LiveBatchTree]::Remove($discard)
                'Removed the preflight task and request.'
            }
            Check {
                if ($preflightRequest) {
                    'PREFLIGHT'
                } elseif ([IO.File]::Exists((Join-Path $state 'restore-complete.txt')) -or
                    [IO.File]::Exists((Join-Path $state 'restore-started.lock')) -or (Get-RequestTask $restoreTask)) {
                    'RESTORE'
                } else { 'MAIN' }
            }
            PollMain { Get-RequestPoll '' }
            PollRestore { Get-RequestPoll 'restore-' }
            Pending {
                $path = Get-RunPath
                if ([IO.File]::Exists($diskJournal) -or ($path -and (Test-Path -LiteralPath (Join-Path $path 'restore.json')))) {
                    'PENDING'
                } else { 'CLEAR' }
            }
            CancelMain {
                if ([IO.File]::Exists($lease)) { Assert-Lease }
                Remove-RequestTask $mainTask -StopMain
            }
            Finish {
                Remove-RequestTask $mainTask
                Remove-RequestTask $restoreTask
                # The worker ends what it started. Anything it journalled and could not end
                # is ended here, by process id and creation time, with this side's rights.
                $finished = Get-RunPath
                if ($finished) {
                    . (Join-Path $control 'host-restore.ps1')
                    Stop-BatchJournalledProcesses $finished
                }
            }
            StorageCleanup {
                if (Get-RequestTask $mainTask) { throw 'The main task must stop before storage cleanup.' }
                Clear-RequestStorage
            }
            Restore {
                Enter-DeploymentLease
                Remove-RequestTask $mainTask
                $recovery = Get-RequestTask $restoreTask
                if ($recovery -and $recovery.State -in @('Running', 'Queued')) { 'RESTORING'; break }
                $directory = Get-RunPath
                if (!$directory -or ![IO.File]::Exists((Join-Path $directory 'restore.json'))) { 'RESTORED'; break }
                if (!$RetryRecovery -and ((Test-Path -LiteralPath (Join-Path $state 'restore-started.lock')) -or
                    (Test-Path -LiteralPath (Join-Path $state 'restore-complete.txt')))) {
                    'RESTORING'; break
                }
                if ($RetryRecovery) {
                    Assert-PlainPath $state
                    Remove-RequestTask $restoreTask
                    foreach ($leaf in 'restore-started.lock', 'restore-complete.txt', 'restore-complete.txt.tmp') {
                        [LiveBatchTree]::RemoveFile($control, "state\$leaf")
                    }
                }
                Start-RequestTask $restoreTask -Recovery | Out-Host
                'RESTORING'
            }
            Retrieve { New-LogsArchive }
            RetireOldRoot {
                if (!$config.RetireOldRoot) { throw 'Retirement requires its own explicit maintenance request.' }
                . (Join-Path $control 'host-retire.ps1')
                $legacy = 'C:\Users\kaank\mdcap-batch'
                Assert-PlainPath $legacy
                if (!(Test-Path -LiteralPath $legacy)) { 'Legacy root is already absent.'; break }
                $oldIds = @(Get-LegacyBatchRequests $legacy $legacy)
                # Look up the scheduler once with terminating errors, then match only old batch tasks.
                $names = @(foreach ($id in $oldIds) { "mdcap-live-batch-$id"; "mdcap-live-batch-restore-$id" })
                $legacyArgument = [regex]::Escape($legacy + '\')
                $tasks = @(Get-ScheduledTask -TaskPath '\' | Where-Object {
                    $_.TaskName -like 'mdcap-live-batch-*' -and
                    ($_.TaskName -in $names -or @($_.Actions | Where-Object Arguments -match $legacyArgument).Count)
                })
                if ($tasks.Count) { throw 'Legacy batch tasks still exist. Finish or recover them with the original launcher.' }

                $inventory = @(Get-LegacyBatchRetirementFiles $legacy $oldIds)
                $verifiedIds = @(Get-LegacyBatchRequests $legacy $legacy)
                if (Compare-Object $oldIds $verifiedIds) { throw 'The legacy requests changed during retirement.' }
                foreach ($relative in $inventory) {
                    [LiveBatchTree]::RemoveFile('C:\Users\kaank', "mdcap-batch\$relative")
                    "Removed $relative"
                }
                Get-LegacyBatchRetained $legacy | ForEach-Object { "Retained $_" }
            }
            Clean {
                Assert-Lease
                $cutoff = (Get-Date).AddDays(-$OlderThanDays)
                foreach ($entry in Get-ChildItem -LiteralPath $runs -Directory -Force) {
                    if ($entry.LastWriteTime -ge $cutoff) { continue }
                    if ($entry.Name -match '^\.incoming-\d{8}-\d{6}-[a-f0-9]{8}$') {
                        try {
                            Assert-RemoteDirectoryAcl $entry.FullName $runSid.Value
                            # Even with a concurrent slow publisher, never remove recent staging.
                            if ($entry.LastWriteTime -lt (Get-Date).AddHours(-1)) { [LiveBatchTree]::Remove($entry.FullName) }
                        } catch { Write-Warning $_.Exception.Message }
                        continue
                    }
                    if ($entry.Name -notmatch $requestPattern) { continue }
                    try {
                        Assert-RequestOwner $entry.FullName
                        $old = $entry.Name.Substring(8)
                        if ((Get-RequestTask "mdcap-live-batch-$old") -or (Get-RequestTask "mdcap-live-batch-restore-$old") -or
                            (Test-Path -LiteralPath (Join-Path $entry.FullName 'storage\restore.json')) -or
                            (Test-Path -LiteralPath (Join-Path $entry.FullName 'retiring-legacy'))) { continue }
                        $oldRun = Get-RunPath $entry.FullName
                        if ($oldRun -and (Test-Path -LiteralPath (Join-Path $oldRun 'restore.json'))) { continue }
                        Clear-RequestTemp $old
                        [LiveBatchTree]::Remove($entry.FullName)
                    } catch { Write-Warning $_.Exception.Message }
                }
                if (![IO.Directory]::Exists($deployments)) { break }
                Assert-RemoteProtected $deployments
                $references = @(foreach ($requestDir in Get-ChildItem -LiteralPath $runs -Directory) {
                    if ($requestDir.Name -notmatch $requestPattern) { continue }
                    Assert-RequestOwner $requestDir.FullName
                    $record = Join-Path $requestDir.FullName 'config.json'
                    Assert-RemoteProtected $record
                    ([IO.File]::ReadAllText($record) | ConvertFrom-Json).Commit
                })
                foreach ($entry in Get-ChildItem -LiteralPath $deployments -Directory) {
                    if ($entry.Name -notmatch '^[a-f0-9]{40}$' -or $entry.Name -in $references -or $entry.LastWriteTime -ge $cutoff) { continue }
                    try {
                        Assert-RemoteProtected $entry.FullName
                        $identity = Join-Path $entry.FullName 'deployment.v2'
                        Assert-RemoteProtected $identity
                        if ([IO.File]::ReadAllText($identity) -notmatch ("^" + $entry.Name + '/S-1-')) { continue }
                        [LiveBatchTree]::Remove($entry.FullName)
                    } catch { Write-Warning $_.Exception.Message }
                }
            }
            Release {
                if ([IO.File]::Exists($lease) -and [IO.File]::ReadAllText($lease) -eq $Request) {
                    Assert-Lease
                    if ((Get-RequestTask $mainTask) -or (Get-RequestTask $restoreTask) -or [IO.File]::Exists($diskJournal)) {
                        throw 'A task or storage cleanup is still pending. Keeping the deployment lease.'
                    }
                    $runDirectory = Get-RunPath
                    if (!$runDirectory -or ![IO.File]::Exists((Join-Path $runDirectory 'restore.json'))) { Clear-RequestTemp }
                    [IO.File]::Delete($lease)
                }
            }
        }
    } finally { $mutex.ReleaseMutex() }
} finally { $mutex.Dispose() }
