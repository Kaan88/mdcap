# Keep complete legal comment blocks, including attribution and disclaimers.
$noticeMarker = [regex]::new(
    '\u00a9|\(c\)[\t ]*(?:\d{4}\b|\p{L})|\b(?:copyright\b|spdx-(?:license-identifier|filecopyrighttext)\b|redistribution and use in source and binary forms\b|licensed[\t ]+under\b|permission is hereby granted\b)',
    'IgnoreCase, CultureInvariant')
$lineComment = '(?://[/!]?|[;#]|@rem\b)'
$sourceComment = "(?ims)/\*(?<block>.*?)\*/|(?:^[\t ]*$lineComment[\t ]?[^\r\n]*(?:\r?\n|$))+"
# Notices also appear in font fixtures, Windows resources and cbindgen configuration.
$embeddedNotice = '(?m)(?:' + (@(
    '^\s*b"(?<notice>Copyright \d[^"\r\n]+)"\s*$',
    '^%(?<notice>Copyright: Copyright \d[^\r\n]+)',
    '^[\t ]*(?<notice>VALUE "LegalCopyright", "[^"\r\n]+")',
    '^header\s*=\s*"//\s*(?<notice>SPDX-License-Identifier: [^"\r\n]+)"',
    '(?:^|[\p{Cc}\ufffd])[\t ]*(?<notice>Copyright (?:\(c\)|\(C\)|\u00a9|\d{4})[^\p{Cc}\ufffd]+)'
) -join '|') + ')'

function Get-MdcapSourceNotices([string]$Directory, [string[]]$Paths) {
    $lf = [string][char]10
    $crlf = [char]13 + $lf
    foreach ($path in $Paths) {
        $source = Read-MdcapCrateFile $path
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
            if ($legal -notmatch '[\x00-\x08\x0b\x0c\x0e-\x1f\ufffd]' -and $noticeMarker.IsMatch($legal) -and $seen.Add($legal)) {
                [pscustomobject]@{ Path = $relative; Text = $legal }
            }
        }
        foreach ($match in [regex]::Matches($source, $embeddedNotice)) {
            $legal = $match.Groups['notice'].Value.Trim()
            if ($seen.Add($legal)) { [pscustomobject]@{ Path = $relative; Text = $legal } }
        }
        # License paragraphs in documentation can credit upstream code and data.
        if ([IO.Path]::GetFileName($path) -match '^(?:README|CONTRIBUTING)(?:\.|$)') {
            foreach ($paragraph in [regex]::Split($source, '\r?\n[\t ]*\r?\n')) {
                if ($paragraph -match '(?i)licensed[\t ]+under|copyright[\t ]+(?:\(c\)|\u00a9)?[\t ]*\d{4}\b') {
                    $legal = $paragraph.Trim()
                    if ($seen.Add($legal)) { [pscustomobject]@{ Path = $relative; Text = $legal } }
                }
            }
        }
    }
}
