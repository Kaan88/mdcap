function Assert-RemoteProtected([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point: $Path" }
    $acl = Get-Acl -LiteralPath $Path
    $admins = 'S-1-5-32-544', 'S-1-5-18'
    if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $admins) { throw "Untrusted owner: $Path" }
    $writes = 2 -bor 4 -bor 16 -bor 64 -bor 256 -bor 65536 -bor 262144 -bor 524288
    foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow' -and ($rule.FileSystemRights -band $writes) -and
            $rule.IdentityReference.Value -notin $admins) { throw "Untrusted write access: $Path" }
    }
}

function Assert-RemoteSeedPath([string]$Root) {
    $anchor = 'C:\ProgramData\mdcap-live-batch'
    if ((Split-Path -Parent $Root) -ne $anchor -or (Split-Path -Leaf $Root) -notmatch '^[a-zA-Z0-9][a-zA-Z0-9_-]*$') {
        throw "Use a dedicated child directory under $anchor"
    }
    # ProgramData permits ordinary users to create directories. It must not
    # permit them to delete/rename our existing anchor through the parent ACL.
    $parent = Get-Item -LiteralPath 'C:\ProgramData' -Force
    if (!$parent.PSIsContainer -or ($parent.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'ProgramData is not a plain directory.'
    }
    $acl = Get-Acl -LiteralPath $parent.FullName
    $trustedInstaller = 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
    $trusted = 'S-1-5-32-544','S-1-5-18',$trustedInstaller
    if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trusted) { throw 'Untrusted ProgramData owner.' }
    foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow' -and
            !($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
            ($rule.FileSystemRights -band (64 -bor 262144 -bor 524288)) -and
            $rule.IdentityReference.Value -notin $trusted) {
            throw 'ProgramData permits an untrusted principal to alter existing children.'
        }
    }
}

function New-RemoteDirectoryAcl([string]$Reader, [switch]$Output) {
    $readerSid = [Security.Principal.SecurityIdentifier]::new($Reader)
    if ($readerSid.Value -notmatch '^S-1-5-21-(?:\d+-){3}\d+$') { throw 'Expected the interactive Windows account SID.' }
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $admins = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
    $acl.SetOwner($admins)
    $acl.SetAccessRuleProtection($true, $false)
    # OWNER RIGHTS overrides implicit WRITE_DAC for files while an uploaded
    # file still belongs to the uploading account. Admin/SYSTEM grants remain.
    $rights = if ($Output) { 'Modify' } else { 'ReadAndExecute' }
    foreach ($entry in @(@('S-1-5-32-544', 'FullControl'), @('S-1-5-18', 'FullControl'),
        @('S-1-3-4', 'ReadPermissions'), @($Reader, $rights))) {
        $sid = [Security.Principal.SecurityIdentifier]::new($entry[0])
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid, $entry[1], 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    }
    return $acl
}

function Assert-RemoteDirectoryAcl([string]$Path, [string]$Reader = '', [switch]$Output) {
    if (!$Output) { Assert-RemoteProtected $Path }
    $item = Get-Item -LiteralPath $Path -Force
    $acl = Get-Acl -LiteralPath $Path
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or !$acl.AreAccessRulesProtected -or
        $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin 'S-1-5-32-544','S-1-5-18') {
        throw "Expected a plain directory with an explicit admin-owned ACL: $Path"
    }
    if ($Output -and !$Reader) { throw 'An output ACL must name its interactive account.' }
    if ($Reader) {
        $expected = @((New-RemoteDirectoryAcl $Reader -Output:$Output).GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]))
        $observed = @( $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]) )
        # Windows turns a noninherited OWNER RIGHTS ACE inherit-only when the owner changes,
        # and .NET then omits it. The owner is Administrators or SYSTEM (checked above), so a
        # missing OWNER RIGHTS entry grants the interactive account nothing. Compare every
        # other entry exactly, and allow OWNER RIGHTS only as the expected read-permissions grant.
        $ownerRights = 'S-1-3-4'
        $properties = 'IdentityReference','FileSystemRights','AccessControlType','InheritanceFlags','PropagationFlags','IsInherited'
        $expectedRest = @($expected | Where-Object { $_.IdentityReference.Value -ne $ownerRights })
        $observedRest = @($observed | Where-Object { $_.IdentityReference.Value -ne $ownerRights })
        $ownerGrant = @($expected | Where-Object { $_.IdentityReference.Value -eq $ownerRights })
        $ownerSeen = @($observed | Where-Object { $_.IdentityReference.Value -eq $ownerRights })
        if (Compare-Object $expectedRest $observedRest -Property $properties) { throw "Unexpected account grants on $Path" }
        if ($ownerSeen.Count -gt 1 -or ($ownerSeen.Count -eq 1 -and (Compare-Object $ownerGrant $ownerSeen -Property $properties))) {
            throw "Unexpected account grants on $Path"
        }
    }
}

function New-RemoteProtectedDirectory([string]$Path, [string]$Reader, [switch]$Output) {
    [void][IO.Directory]::CreateDirectory($Path, (New-RemoteDirectoryAcl $Reader -Output:$Output))
    Assert-RemoteDirectoryAcl $Path $Reader -Output:$Output
}

function Initialize-RemoteBatchRoot([string]$Root, [string]$Reader) {
    Assert-RemoteSeedPath $Root
    $anchor = Split-Path -Parent $Root
    foreach ($path in $anchor, $Root) {
        if (![IO.Directory]::Exists($path)) { New-RemoteProtectedDirectory $path $Reader }
        Assert-RemoteDirectoryAcl $path $Reader
    }
    $marker = Join-Path $Root 'batch-root.v2'
    if (![IO.File]::Exists($marker)) {
        if (@(Get-ChildItem -LiteralPath $Root -Force).Count) { throw 'RemoteRoot is not an empty dedicated batch directory.' }
        Write-RemoteProtectedText $marker "mdcap live batch v2: $Root"
    }
    Assert-RemoteBatchRoot $Root $Reader
}

function Set-RemoteTrustedOwner([string]$Path, [switch]$Tree) {
    if ((Get-Item -LiteralPath $Path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing to modify ownership on a reparse point: $Path"
    }
    $extra = @(if ($Tree) { '/T' })
    & (Join-Path $env:SystemRoot 'System32\icacls.exe') $Path /setowner '*S-1-5-32-544' @extra /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Failed to set protected ownership: $Path" }
    Assert-RemoteProtected $Path
}

function Write-RemoteProtectedText([string]$Path, [string]$Value) {
    $stream = [IO.File]::Open($Path, 'CreateNew', 'Write', 'None')
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Value)
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush($true)
    } finally { $stream.Dispose() }
    Set-RemoteTrustedOwner $Path
}

function Assert-RemoteBatchRoot([string]$Root, [string]$Reader = '') {
    Assert-RemoteSeedPath $Root
    Assert-RemoteDirectoryAcl (Split-Path -Parent $Root) $Reader
    Assert-RemoteDirectoryAcl $Root $Reader
    $marker = Join-Path $Root 'batch-root.v2'
    Assert-RemoteProtected $marker
    if ([IO.File]::ReadAllText($marker) -cne "mdcap live batch v2: $Root") { throw 'Unrecognized batch root marker.' }
}

function Get-RemoteDeploymentPath([string]$Root, [string]$Commit) {
    if ($Commit -cnotmatch '^[a-f0-9]{40}$') { throw 'Expected a full resolved commit ID.' }
    Join-Path $Root "deployments\$Commit"
}

function Get-RemoteBatchTempPath([string]$Root, [string]$Request) {
    if ($Request -cnotmatch '^\d{8}-\d{6}-([a-f0-9]{8})$') { throw 'Invalid request ID for TEMP.' }
    $path = Join-Path $Root "t\$($Matches[1])"
    if ($path.Length -gt 50) { throw "RemoteRoot is too long for the worker TEMP path: $path" }
    return $path
}

function Get-RemoteBatchRequest([string]$Control) {
    $full = [IO.Path]::GetFullPath($Control)
    $runs = Split-Path -Parent $full
    $root = Split-Path -Parent $runs
    $leaf = Split-Path -Leaf $full
    if ((Split-Path -Leaf $runs) -ne 'runs' -or $leaf -notmatch '^request-\d{8}-\d{6}-[a-f0-9]{8}$') {
        throw 'Invalid protected request path.'
    }
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    Assert-RemoteBatchRoot $root $sid
    foreach ($path in $runs, $full, (Join-Path $full 'request.v2'), (Join-Path $full 'config.json')) { Assert-RemoteProtected $path }
    Assert-RemoteDirectoryAcl $runs $sid
    Assert-RemoteDirectoryAcl $full $sid
    if ([IO.File]::ReadAllText((Join-Path $full 'request.v2')) -cne $leaf) { throw 'Unexpected request ownership marker.' }
    $request = [IO.File]::ReadAllText((Join-Path $full 'config.json')) | ConvertFrom-Json
    if ($request.Request -ne $leaf.Substring(8) -or $request.Commit -notmatch '^[a-f0-9]{40}$') { throw 'Invalid request configuration.' }
    $source = Get-RemoteDeploymentPath $root $request.Commit
    Assert-RemoteDirectoryAcl (Split-Path -Parent $source) $sid
    Assert-RemoteDirectoryAcl $source $sid
    $state = Join-Path $full 'state'
    Assert-RemoteDirectoryAcl $state $sid -Output
    $temp = Get-RemoteBatchTempPath $root $request.Request
    Assert-RemoteDirectoryAcl (Split-Path -Parent $temp) $sid
    Assert-RemoteProtected "$temp.owner"
    if ([IO.File]::ReadAllText("$temp.owner") -cne $request.Request) { throw 'Unexpected TEMP ownership marker.' }
    Assert-RemoteDirectoryAcl $temp $sid -Output
    [pscustomobject]@{ Config = $request; Source = $source; State = $state; Temp = $temp }
}

function Publish-BatchRunPointer([string]$State, [string]$Run) {
    if ((Split-Path -Parent $Run) -ne $State -or (Split-Path -Leaf $Run) -notmatch '^\d{8}-\d{6}-\d{3}-\d+$') {
        throw 'The run is outside the validated request state.'
    }
    # CreateNew also refuses a planted symlink or a stale pointer.
    $file = [IO.File]::Open((Join-Path $State 'run-path.txt'), 'CreateNew', 'Write', 'None')
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Run)
        $file.Write($bytes, 0, $bytes.Length)
        $file.Flush($true)
    } finally { $file.Dispose() }
}
