[CmdletBinding()]
param([string]$Cargo = 'cargo')

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release-dependencies.ps1')
$root = Split-Path -Parent $PSScriptRoot
$lf = [string][char]10
$crlf = [char]13 + $lf
$packaged = [IO.File]::ReadAllText((Join-Path $root 'THIRD-PARTY-NOTICES.txt')).Replace($crlf, $lf)
# Compare marker-bearing source lines regardless of comment style or placement.
# Quoted source strings or other non-notice uses require explicit review.
$sourceMarker = [regex]::new(
    'copyright[^\r\n]*|spdx-(?:license-identifier|filecopyrighttext)[^\r\n]*|licensed[\t ]+under[^\r\n]*',
    'IgnoreCase, CultureInvariant')
function Get-NoticeLines([string]$Text) {
    foreach ($marker in $sourceMarker.Matches($Text)) {
        $marker.Value.TrimEnd() -replace '[\t ]*\*/$', ''
    }
}
$lines = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
foreach ($marker in Get-NoticeLines $packaged) {
    [void]$lines.Add($marker)
}
$exceptions = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
$seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
foreach ($entry in (Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $PSScriptRoot 'source-notice-allowlist.json') | ConvertFrom-Json)) {
    if (!$entry.reason) { throw 'A source notice exception must explain why the text is not an attribution.' }
    foreach ($line in $entry.lines) { $exceptions.Add($line, $entry.reason) }
}
$missing = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$jixelHeaders = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
Push-Location $root
try {
    foreach ($pkg in Get-MdcapReleaseDependencies $Cargo) {
        $dir = Split-Path -Parent $pkg.manifest_path
        foreach ($file in Get-ChildItem -LiteralPath $dir -File -Recurse | Where-Object Name -Match '^(NOTICE|COPYRIGHT)(?:$|[._ -])') {
            $notice = [IO.File]::ReadAllText($file.FullName).Replace($crlf, $lf)
            $notice = ($notice.Split([char]10) | ForEach-Object { $_.TrimEnd() }) -join $lf
            if (!$packaged.Contains($notice.TrimEnd())) { throw "Missing full notice from $($file.FullName)" }
        }
        foreach ($path in Get-MdcapSourceFiles $dir) {
            $relative = $path.Substring($dir.Length + 1).Replace('\','/')
            $source = [IO.File]::ReadAllText($path)
            foreach ($marker in Get-NoticeLines $source) {
                if ($lines.Contains($marker) -or $lines.Contains(($marker -replace '"$', ''))) { continue }
                $key = "$($pkg.name)@$($pkg.version)|$relative|$marker"
                if ($exceptions.ContainsKey($key)) {
                    [void]$seen.Add($key)
                } else {
                    [void]$missing.Add($key)
                }
            }
            if ($pkg.name -eq 'jixel' -and $relative -in 'src/invisible.rs','src/gray_scan.rs') {
                [void]$jixelHeaders.Add($relative)
                $header = [Collections.Generic.List[string]]::new()
                foreach ($line in $source.Split([char]10)) {
                    if ($relative -ceq 'src/gray_scan.rs') {
                        if ($line.Trim() -ceq '/*') { continue }
                        if ($line.Trim() -ceq '*/') { break }
                        if (!$line.TrimStart().StartsWith('* //')) { throw "Unexpected BSD header in $relative" }
                        $comment = $line.TrimStart().Substring(4)
                    } else {
                        if (!$line.StartsWith('//') -or $line.StartsWith('//!')) { break }
                        $comment = $line.Substring(2)
                    }
                    if ($comment.StartsWith(' ')) { $comment = $comment.Substring(1) }
                    $header.Add($comment.TrimEnd())
                }
                $notice = ($header -join $lf).TrimEnd()
                if (!$notice.Contains('Redistribution and use') -or !$packaged.Contains($notice) -or
                    !$packaged.Contains("  $relative [text ")) {
                    throw "Missing the complete BSD notice from jixel/$relative."
                }
            }
        }
    }
    if ($jixelHeaders.Count -ne 2) { throw 'Review both Jixel source notices for the resolved version.' }
    if ($missing.Count) {
        $missing | Sort-Object
        throw "$($missing.Count) source marker lines require inclusion or review."
    }
    foreach ($key in $exceptions.Keys) {
        if (!$seen.Contains($key)) { throw "Unused source notice exception: $key" }
    }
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
