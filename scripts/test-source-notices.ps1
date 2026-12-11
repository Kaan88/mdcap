[CmdletBinding()]
param([string]$Cargo = 'cargo')

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-dependencies.ps1')
$root = Split-Path -Parent $PSScriptRoot
$lf = [string][char]10
$crlf = [char]13 + $lf
$packaged = [IO.File]::ReadAllText((Join-Path $root 'THIRD-PARTY-NOTICES.txt')).Replace($crlf, $lf)
$lines = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
foreach ($line in $packaged.Split([char]10)) { [void]$lines.Add($line.Trim()) }

# Audit individual attribution lines and full notice files independently of
# the generator's comment-block matching and notice manifest.
$attribution = '(?im)^[\t ]*(?://[/!]?|/\*+!?|\*|[;#])[\t ]*(?<line>(?:copyright\s*(?:\(c\)|\(C\)|[0-9]|the\b|\u00a9)|spdx-(?:filecopyrighttext|license-identifier)\s*:)[^\r\n]*?)\s*(?:\*/)?[\t ]*(?=\r?$)'
Push-Location $root
try {
    $jixelFound = $false
    foreach ($pkg in Get-MdcapReleaseDependencies $Cargo) {
        $dir = Split-Path -Parent $pkg.manifest_path
        foreach ($path in [IO.Directory]::EnumerateFiles($dir, '*', [IO.SearchOption]::AllDirectories)) {
            $name = [IO.Path]::GetFileName($path)
            if ($name -match '^(NOTICE|COPYRIGHT)(?:$|[._ -])') {
                $notice = [IO.File]::ReadAllText($path).Replace($crlf, $lf)
                $notice = ($notice.Split([char]10) | ForEach-Object { $_.TrimEnd() }) -join $lf
                if (!$packaged.Contains($notice.TrimEnd())) { throw "Missing full notice from $path" }
                continue
            }
            if ([IO.Path]::GetExtension($path) -notin '.rs','.c','.h','.cc','.cpp','.hpp','.inc','.inl','.s','.asm','.wgsl','.js','.mjs','.sh','.ps1','.py','.toml') { continue }
            $fileText = [IO.File]::ReadAllText($path)
            foreach ($match in [regex]::Matches($fileText, $attribution)) {
                $line = $match.Groups['line'].Value.Trim()
                if (!$lines.Contains($line)) { throw "Missing attribution in $($pkg.name) from ${path}: $line" }
            }
            if ($pkg.name -eq 'jixel' -and $name -ceq 'invisible.rs') {
                $jixelFound = $true
                $header = [Collections.Generic.List[string]]::new()
                foreach ($line in $fileText.Split([char]10)) {
                    if (!$line.StartsWith('//') -or $line.StartsWith('//!')) { break }
                    $comment = $line.Substring(2)
                    if ($comment.StartsWith(' ')) { $comment = $comment.Substring(1) }
                    $header.Add($comment.TrimEnd())
                }
                $notice = ($header -join $lf).TrimEnd()
                if (!$notice.Contains('JPEG XL Project Authors') -or !$packaged.Contains($notice)) {
                    throw 'Missing the complete JPEG XL Project Authors BSD notice from jixel/src/invisible.rs.'
                }
            }
        }
    }
    if (!$jixelFound) { throw 'Review the JPEG XL Project Authors notice for the resolved jixel version.' }
} finally {
    Pop-Location
}

$revision = 'dc78d37ae378ccb4079315b2b2731093a3ace912'
$vendored = [pscustomobject]@{
    source = "git+https://github.com/Kaan88/markdown-shared-rs?rev=$revision#$revision"
    manifest_path = (Join-Path $root 'vendor/mdshared-app-0.1.0/Cargo.toml')
}
$license = Get-MdcapToolkitLicense $vendored
if ($license.Name -cne "markdown-shared-rs-$revision.txt" -or
    !$packaged.Contains([IO.File]::ReadAllText($license.FullName).Replace($crlf, $lf).TrimEnd())) {
    throw 'Vendored toolkit packages must use the embedded license at the exact Cargo.lock Git revision.'
}
$vendored.source = $vendored.source.Replace($revision, ('0' * 40))
try { $unexpected = Get-MdcapToolkitLicense $vendored } catch [System.Management.Automation.ItemNotFoundException] { return }
throw 'A different toolkit revision must supply its own embedded license.'
