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
