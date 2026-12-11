# Keep complete legal comment blocks, including attribution and disclaimers.
$noticeMarker = [regex]::new(
    '\b(?:copyright\b|spdx-(?:license-identifier|filecopyrighttext)\b|redistribution and use in source and binary forms\b|licensed[\t ]+under\b)',
    'IgnoreCase, CultureInvariant')
$lineComment = '(?://[/!]?|[;#]|@rem\b)'
$sourceComment = "(?ims)/\*(?<block>.*?)\*/|(?:^[\t ]*$lineComment[\t ]?[^\r\n]*(?:\r?\n|$))+"
# Notices also appear in font fixtures, Windows resources and cbindgen configuration.
$embeddedNotice = '(?m)(?:' + (@(
    '^\s*b"(?<notice>Copyright \d[^"\r\n]+)"\s*$',
    '^%(?<notice>Copyright: Copyright \d[^\r\n]+)',
    '^[\t ]*(?<notice>VALUE "LegalCopyright", "[^"\r\n]+")',
    '^header\s*=\s*"//\s*(?<notice>SPDX-License-Identifier: [^"\r\n]+)"'
) -join '|') + ')'

function Get-MdcapSourceNotices([string]$Directory) {
    [string[]]$paths = @(Get-MdcapSourceFiles $Directory)
    [Array]::Sort($paths, [StringComparer]::Ordinal)
    $lf = [string][char]10
    $crlf = [char]13 + $lf
    foreach ($path in $paths) {
        $source = [IO.File]::ReadAllText($path)
        if (!$noticeMarker.IsMatch($source)) { continue }
        $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        $relative = $path.Substring($Directory.Length + 1).Replace('\', '/')
        foreach ($comment in [regex]::Matches($source, $sourceComment)) {
            if ($comment.Groups['block'].Success) {
                $legal = [regex]::Replace($comment.Groups['block'].Value, '(?m)^[\t ]*\*[\t ]?(?://[\t ]?)?', '')
            } else {
                $legal = [regex]::Replace($comment.Value, "(?im)^[\t ]*$lineComment[\t ]?", '')
            }
            $legal = $legal.Replace($crlf, $lf).Trim()
            if ($noticeMarker.IsMatch($legal) -and $seen.Add($legal)) {
                [pscustomobject]@{ Path = $relative; Text = $legal }
            }
        }
        foreach ($match in [regex]::Matches($source, $embeddedNotice)) {
            $legal = $match.Groups['notice'].Value.Trim()
            if ($seen.Add($legal)) { [pscustomobject]@{ Path = $relative; Text = $legal } }
        }
    }
}
