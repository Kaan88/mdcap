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

function Get-MdcapSourceFiles([string]$Directory) {
    $extensions = '.rs','.c','.h','.cc','.cpp','.hpp','.cxx','.hxx','.hh','.inc','.inl',
        '.s','.asm','.wgsl','.glsl','.js','.mjs','.ts','.sh','.ps1','.py','.toml','.cmake',
        '.ac','.am','.mk','.in','.m','.mm','.java','.kt','.gradle','.gn','.gni','.cmd','.bat',
        '.rc','.m4','.swig','.i','.rb','.pl','.lua','.go','.swift','.yml','.yaml'
    foreach ($path in [IO.Directory]::EnumerateFiles($Directory, '*', [IO.SearchOption]::AllDirectories)) {
        if ([IO.Path]::GetExtension($path) -in $extensions -or
            [IO.Path]::GetFileName($path) -in 'Makefile','Dockerfile','configure','BUILD','gradlew','Cargo.toml.orig') { $path }
    }
}
