# The packages whose code is in the shipped Windows x64 executables: what Cargo resolves
# for `cargo build --release -p mdcap -p mdcap-app` (scripts/release.ps1), following normal
# dependencies only, for the release target and its default features.
#
# In: every library the executables link, every procedural macro that graph uses (the code
# a macro generates is in the binary) and the macros' own normal dependencies. Cargo's
# normal edges cover all three.
# Out: development dependencies, and the features they alone turn on in a crate the
# release shares with them, so a test-only dependency cannot change this list. Build
# script dependencies, which run on the build machine. Packages for other targets.
#
# Leaving a shipped package out would be a licence problem, so the list is never made
# shorter by hand: it is exactly Cargo's own answer, and a line Cargo prints that is not
# understood stops the script.
function Get-MdcapReleaseDependencies([string]$Cargo) {
    $shipped = @('mdcap', 'mdcap-app')
    $target = 'x86_64-pc-windows-msvc'
    $tree = & $Cargo tree --locked --offline --edges normal --target $target --prefix none --format '{p}' @($shipped | ForEach-Object { '--package'; $_ })
    if ($LASTEXITCODE -ne 0) { throw 'Cargo could not resolve the locked Windows release dependency graph.' }
    $built = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($line in $tree) {
        if (!$line) { continue }
        # "name vVERSION", then an optional source in parentheses and Cargo's own marks.
        if ($line -cnotmatch '^(\S+) v(\S+)(?: \(.*\))?$') { throw "Unexpected cargo tree line: $line" }
        [void]$built.Add("$($Matches[1]) $($Matches[2])")
    }
    foreach ($name in $shipped) {
        if (!@($built | Where-Object { $_.StartsWith("$name ", [StringComparison]::Ordinal) }).Count) {
            throw "The release dependency graph does not contain $name."
        }
    }

    $raw = & $Cargo metadata --locked --offline --format-version 1 --filter-platform $target
    if ($LASTEXITCODE -ne 0) { throw 'Cargo could not read the locked package metadata.' }
    $deps = [Collections.Generic.SortedDictionary[string,object]]::new([StringComparer]::Ordinal)
    $found = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($pkg in ($raw | ConvertFrom-Json).packages) {
        $key = "$($pkg.name) $($pkg.version)"
        if (!$built.Contains($key)) { continue }
        # One name and version from two sources cannot be told apart in the tree.
        if (!$found.Add($key)) { throw "Two locked packages are named $key." }
        if ($pkg.source) { $deps.Add("$key $($pkg.source)", $pkg) }
    }
    foreach ($key in $built) {
        if (!$found.Contains($key)) { throw "The release dependency $key is missing from the package metadata." }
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
