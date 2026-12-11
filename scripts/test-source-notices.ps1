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
    '(?:\u00a9|\(c\)[\t ]*(?:\d{4}\b|\p{L})|copyright|spdx-(?:license-identifier|filecopyrighttext)|licensed[\t ]+under|permission is hereby granted)[^\x00-\x08\x0a-\x1f\x7f-\x9f\ufffd]*',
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
$unicodeTable = 'src/hb/unicode_emoji_table.rs'
$glyphList = 'data/glyphlist.txt'
$checkedUnicode = $false
$checkedAdobe = $false
Push-Location $root
try {
    $release = @(Get-MdcapReleaseDependencies $Cargo)
    # The shipped set must not under-claim. It is closed under the dependencies every
    # build of a package needs (normal, not optional, not for one target only), which
    # includes what each procedural macro is built from. And it holds macros at all.
    $names = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($pkg in $release) { [void]$names.Add($pkg.name) }
    if (!@($release | Where-Object { $_.targets.kind -contains 'proc-macro' }).Count) {
        throw 'The release dependency list holds no procedural macro. Their generated code is shipped.'
    }
    foreach ($pkg in $release) {
        foreach ($dep in $pkg.dependencies) {
            if ($null -eq $dep.kind -and !$dep.optional -and !$dep.target -and $dep.source -and !$names.Contains($dep.name)) {
                throw "The release dependency list has $($pkg.name) without its dependency $($dep.name)."
            }
        }
    }
    # A dependency of the tests alone is not shipped and must not reach the notices.
    foreach ($testOnly in 'mp4parse-patched') {
        if ($names.Contains($testOnly)) { throw "The test-only package $testOnly is in the release dependency list." }
    }
    foreach ($pkg in $release) {
        $dir = Split-Path -Parent $pkg.manifest_path
        foreach ($path in Get-MdcapCrateFiles $dir) {
            $relative = $path.Substring($dir.Length + 1).Replace('\','/')
            $source = Read-MdcapCrateFile $path
            if ((Test-MdcapLicenseFile $path) -and !$packaged.Contains($source.Replace($crlf, $lf))) {
                throw "Missing complete license or attribution from $path."
            }
            if ($pkg.name -eq 'harfrust' -and $relative -ceq $unicodeTable) {
                $attribution = ([string][char]0xa9) + ' 2025 Unicode' + ([char]0xae) + ', Inc.'
                if (!$source.Contains($attribution) -or !$packaged.Contains($attribution) -or
                    !$packaged.Contains("  $unicodeTable [text ")) {
                    throw 'Missing the Unicode attribution for the Harfrust emoji data.'
                }
                $checkedUnicode = $true
            }
            if ($pkg.name -eq 'read-fonts' -and $relative -ceq $glyphList) {
                $header = [regex]::Match($source, '(?ms)^# (Copyright \d.*?\r?\n)# -{10,}')
                $adobeNotice = ($header.Groups[1].Value.Replace($crlf, $lf) -replace '(?m)^# ?', '').TrimEnd()
                if (!$adobeNotice.Contains('Adobe') -or !$adobeNotice.Contains('POSSIBILITY OF SUCH DAMAGE.') -or
                    !$packaged.Contains($adobeNotice) -or !$packaged.Contains("  $glyphList [text ")) {
                    throw 'Missing the complete Adobe BSD notice from the glyph list data.'
                }
                $checkedAdobe = $true
            }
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
    $unicodeTerms = [IO.File]::ReadAllText((Join-Path $root 'packaging/licenses/Unicode-3.0.txt')).Replace($crlf, $lf)
    if (!$checkedUnicode -or !$unicodeTerms.StartsWith('UNICODE LICENSE V3') -or
        !$packaged.Contains($unicodeTerms) -or !$packaged.Contains('Unicode-3.0.txt [text ')) {
        throw 'The Unicode tables and their complete distribution license must be included.'
    }
    if (!$checkedAdobe) { throw 'Review the Adobe glyph list in the resolved read-fonts version.' }
    $unused = @($exceptions.Keys | Where-Object { !$seen.Contains($_) })
    if ($unused.Count) { $unused | Sort-Object | ForEach-Object { "Unused source notice exception: $_" } }
    if ($missing.Count -or $unused.Count) {
        $missing | Sort-Object
        throw "$($missing.Count) source/data marker lines require inclusion or review and $($unused.Count) exceptions are unused."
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
