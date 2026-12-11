# Keep complete legal comment blocks, including attribution and disclaimers.
$noticeMarker = '(?im)^\s*(?:copyright\b|spdx-(?:license-identifier|filecopyrighttext)\s*:|redistribution and use in source and binary forms\b|licensed under (?:the |either of))'
$sourceComment = '(?ms)/\*(?<block>.*?)\*/|(?m:(?:^[\t ]*(?://[/!]?|[;#])[\t ]?[^\r\n]*(?:\r?\n|$))+)'

function Get-MdcapSourceNotices([string]$Directory) {
    [string[]]$paths = @([IO.Directory]::EnumerateFiles($Directory, '*', [IO.SearchOption]::AllDirectories))
    [Array]::Sort($paths, [StringComparer]::Ordinal)
    $lf = [string][char]10
    $crlf = [char]13 + $lf
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($path in $paths) {
        if ([IO.Path]::GetExtension($path) -notin '.rs','.c','.h','.cc','.cpp','.hpp','.inc','.inl','.s','.asm','.wgsl','.js','.mjs','.sh','.ps1','.py','.toml') { continue }
        $source = [IO.File]::ReadAllText($path)
        if ($source -notmatch '(?i)copyright|spdx-|redistribution and use|licensed under') { continue }
        foreach ($comment in [regex]::Matches($source, $sourceComment)) {
            if ($comment.Groups['block'].Success) {
                $legal = [regex]::Replace($comment.Groups['block'].Value, '(?m)^[\t ]*\*[\t ]?', '')
            } else {
                $legal = [regex]::Replace($comment.Value, '(?m)^[\t ]*(?://[/!]?|[;#])[\t ]?', '')
            }
            $legal = $legal.Replace($crlf, $lf).Trim()
            if ($legal -match $noticeMarker -and $seen.Add($legal)) {
                [pscustomobject]@{ Path = $path.Substring($Directory.Length + 1).Replace('\', '/'); Text = $legal }
            }
        }
    }
}
