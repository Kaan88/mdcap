function Get-MdcapReleaseDependencies([string]$Cargo) {
    $raw = & $Cargo metadata --locked --offline --format-version 1 --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw 'Cargo could not resolve the locked Windows release dependency graph.' }
    $metadata = $raw | ConvertFrom-Json
    $packages = @{}
    $nodes = @{}
    foreach ($pkg in $metadata.packages) { $packages[$pkg.id] = $pkg }
    foreach ($node in $metadata.resolve.nodes) { $nodes[$node.id] = $node }

    $queue = [Collections.Generic.Queue[string]]::new()
    foreach ($pkg in $metadata.packages | Where-Object { $_.name -in @('mdcap', 'mdcap-app') -and !$_.source }) {
        $queue.Enqueue($pkg.id)
    }
    $seen = [Collections.Generic.HashSet[string]]::new()
    while ($queue.Count) {
        $id = $queue.Dequeue()
        if (!$seen.Add($id)) { continue }
        foreach ($edge in $nodes[$id].deps) {
            if (@($edge.dep_kinds | Where-Object { $null -eq $_.kind }).Count) { $queue.Enqueue($edge.pkg) }
        }
    }
    $deps = [Collections.Generic.SortedDictionary[string,object]]::new([StringComparer]::Ordinal)
    foreach ($id in $seen) {
        $pkg = $packages[$id]
        if ($pkg.source) { $deps.Add("$($pkg.name) $($pkg.version) $($pkg.source)", $pkg) }
    }
    $deps.Values
}

function Get-MdcapToolkitLicense($Package) {
    if ($Package.source -notlike 'git+https://github.com/Kaan88/markdown-shared-rs?*') { return }
    if ($Package.source -cnotmatch '^git\+https://github\.com/Kaan88/markdown-shared-rs\?rev=([a-f0-9]{40})#\1$') {
        throw "The toolkit source must specify its full pinned Git revision: $($Package.source)"
    }
    $revision = $Matches[1]
    $path = Join-Path $PSScriptRoot "../packaging/licenses/markdown-shared-rs-$revision.txt"
    Get-Item -LiteralPath $path
}

function Get-MdcapCrateFiles([string]$Directory) {
    [string[]]$files = @(foreach ($path in [IO.Directory]::EnumerateFiles($Directory, '*', [IO.SearchOption]::AllDirectories)) {
        $relative = $path.Substring($Directory.Length + 1)
        # Cargo and Git housekeeping are not part of the published source or data.
        if ($relative -notmatch '^(?:\.git(?:[\\/]|$)|\.cargo-(?:checksum\.json|ok)$|\.cargo_vcs_info\.json$)') { $path }
    })
    [Array]::Sort($files, [StringComparer]::Ordinal)
    $files
}

function Test-MdcapLicenseFile([string]$Path) {
    [IO.Path]::GetFileName($Path) -match '^(?:LICENSE|LICENCE|UNLICENSE|COPYING|NOTICE|COPYRIGHT|AUTHORS|CONTRIBUTORS|CREDITS|ACKNOWLEDG(?:E)?MENTS|THANKS|PATENTS|THIRD[-_ ]PARTY)'
}

function Read-MdcapCrateFile([string]$Path) {
    # Read every file, treating binary control bytes and invalid UTF-8 as text boundaries.
    # ReadAllText also recognizes UTF-8, UTF-16 and UTF-32 byte order marks.
    [IO.File]::ReadAllText($Path)
}
