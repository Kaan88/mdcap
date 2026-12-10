function Get-LegacyBatchRequests([string]$Directory, [string]$OriginalRoot) {
    # Validate the entire tree before allowing any removal. Never import a
    # script or follow a pointer supplied by this legacy user-writable tree.
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($Directory)
    while ($pending.Count) {
        $entry = Get-Item -LiteralPath ($pending.Pop()) -Force
        if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Legacy tree contains a reparse point: $($entry.FullName)" }
        if ($entry.PSIsContainer) {
            foreach ($child in Get-ChildItem -LiteralPath $entry.FullName -Force) { $pending.Push($child.FullName) }
        } elseif ($entry.Name -in 'restore.json','restore.json.pending' -or $entry.Extension -in '.vhd','.vhdx') {
            throw "Legacy storage or restore evidence is pending: $($entry.FullName)"
        }
    }

    $children = @(Get-ChildItem -LiteralPath $Directory -Force)
    foreach ($entry in $children) {
        if ($entry.Name -eq 'deployment.lock') { throw 'The legacy deployment has a lease. Finish or recover it with its original launcher.' }
        if (($entry.PSIsContainer -and $entry.Name -notin 'runs','src') -or
            (!$entry.PSIsContainer -and $entry.Name -ne 'vendor-lock.sha256')) {
            throw "Unrecognized item at legacy root: $($entry.Name)"
        }
    }
    $source = Join-Path $Directory 'src'
    $runs = Join-Path $Directory 'runs'
    if (!(Test-Path -LiteralPath $runs -PathType Container) -or
        !(Test-Path -LiteralPath (Join-Path $source 'Cargo.toml') -PathType Leaf) -or
        !(Test-Path -LiteralPath (Join-Path $source 'Cargo.lock') -PathType Leaf) -or
        !(Test-Path -LiteralPath (Join-Path $source 'scripts\live-batch-task.ps1') -PathType Leaf)) {
        throw 'The legacy batch source or runs directory could not be verified.'
    }
    $ids = @(foreach ($entry in Get-ChildItem -LiteralPath $runs -Force) {
        if ($entry.PSIsContainer -and $entry.Name -match '^\d{8}-\d{6}-\d{3}-\d+$') { continue }
        if (!$entry.PSIsContainer -or $entry.Name -notmatch '^request-(\d{8}-\d{6}-[a-f0-9]{8})$') {
            throw "Unrecognized item under legacy runs: $($entry.Name)"
        }
        $id = $Matches[1]
        $file = [LiveBatchTree]::ReadFile($Directory, "runs\$($entry.Name)\config.json")
        try {
            if ($file.Length -gt 64KB) { throw "Unexpected legacy request config size: $id" }
            $reader = [IO.StreamReader]::new($file)
            try { $config = $reader.ReadToEnd() | ConvertFrom-Json } finally { $reader.Dispose() }
        } finally { $file.Dispose() }
        if ($config.Control -ne "$OriginalRoot\runs\$($entry.Name)" -or $config.Source -ne "$OriginalRoot\src" -or
            $config.Runs -ne "$OriginalRoot\runs") { throw "Request $id does not identify this legacy root." }
        $id
    })
    if (!$ids.Count) { throw 'No matching legacy request records were found.' }
    $ids
}

function Get-LegacyAssociatedRun([string]$Directory, [string]$Request) {
    $pointer = "runs\request-$Request\run-path.txt"
    if (!(Test-Path -LiteralPath (Join-Path $Directory $pointer) -PathType Leaf)) { return }
    $file = [LiveBatchTree]::ReadFile($Directory, $pointer)
    try {
        if ($file.Length -gt 1024) { throw 'Oversized legacy run pointer.' }
        $reader = [IO.StreamReader]::new($file)
        try { $path = $reader.ReadToEnd().Trim() } finally { $reader.Dispose() }
        if ((Split-Path -Parent $path) -eq (Join-Path $Directory 'runs') -and
            (Split-Path -Leaf $path) -match '^\d{8}-\d{6}-\d{3}-\d+$') { "runs\$(Split-Path -Leaf $path)" }
    } finally { $file.Dispose() }
}

function Get-LegacyBatchRetirementFiles([string]$Directory, [string[]]$Requests) {
    $known = @('vendor-lock.sha256', 'src\target\CACHEDIR.TAG', 'src\target\.rustc_info.json', 'src\target\.cargo-lock')
    foreach ($id in $Requests) {
        $request = "runs\request-$id"
        foreach ($name in 'source.tar.gz','logs.zip','logs.pending.zip','launcher.log','restore-task.log','restore-ssh.log',
            'started.lock','complete.txt','restore-started.lock','restore-complete.txt') { $known += "$request\$name" }
        $run = Get-LegacyAssociatedRun $Directory $id
        if ($run) {
            foreach ($name in 'summary.md','summary.csv','preflight.json','restore-status.log','vhd-cleanup.log') { $known += "$run\$name" }
        }
    }
    foreach ($relative in $known | Sort-Object -Unique) {
        if (Test-Path -LiteralPath (Join-Path $Directory $relative) -PathType Leaf) { $relative }
    }
}

function Get-LegacyBatchRetained([string]$Directory) {
    # Report all remaining entries. Preserve source, nested fixtures and old
    # recordings because the legacy protocol did not record their ownership.
    $prefix = $Directory.Length + 1
    foreach ($name in 'src','runs') {
        foreach ($entry in Get-ChildItem -LiteralPath (Join-Path $Directory $name) -Force) {
            $entry.FullName.Substring($prefix)
            if ($entry.PSIsContainer -and $name -eq 'runs') {
                foreach ($child in Get-ChildItem -LiteralPath $entry.FullName -Force) {
                    $child.FullName.Substring($prefix)
                }
            }
        }
    }
}
