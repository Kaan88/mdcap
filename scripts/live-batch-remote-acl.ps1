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
    $anchor = Join-Path $env:SystemRoot 'mdcap-live-batch'
    if ((Split-Path -Parent $Root) -ne $anchor -or (Split-Path -Leaf $Root) -notmatch '^[a-zA-Z0-9][a-zA-Z0-9_-]*$') {
        throw "Use a dedicated child directory under $anchor"
    }
    # The Windows directory itself may allow trusted servicing identities.
    # Ordinary users must not be able to rename/delete a child of it.
    $windows = Get-Item -LiteralPath $env:SystemRoot -Force
    if ($windows.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Windows directory is a reparse point.' }
    $acl = Get-Acl -LiteralPath $windows.FullName
    $trustedInstaller = 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
    foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq 'Allow' -and
            !($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
            ($rule.FileSystemRights -band (64 -bor 262144 -bor 524288)) -and
            $rule.IdentityReference.Value -notin @('S-1-5-32-544','S-1-5-18',$trustedInstaller)) {
            throw 'The Windows directory permits an untrusted principal to alter children.'
        }
    }
}

function New-RemoteProtectedDirectory([string]$Path, [string]$Reader = 'S-1-5-32-545') {
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $admins = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-544')
    $acl.SetOwner($admins)
    $acl.SetAccessRuleProtection($true, $false)
    # OWNER RIGHTS overrides implicit WRITE_DAC for files while an uploaded
    # file still belongs to the uploading account. Admin/SYSTEM grants remain.
    foreach ($entry in @(@('S-1-5-32-544', 'FullControl'), @('S-1-5-18', 'FullControl'),
        @('S-1-3-4', 'ReadPermissions'), @($Reader, 'ReadAndExecute'))) {
        $sid = [Security.Principal.SecurityIdentifier]::new($entry[0])
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid, $entry[1], 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    }
    [void][IO.Directory]::CreateDirectory($Path, $acl)
    Assert-RemoteProtected $Path
}

function Initialize-RemoteBatchRoot([string]$Root) {
    Assert-RemoteSeedPath $Root
    $anchor = Split-Path -Parent $Root
    foreach ($path in $anchor, $Root) {
        if (![IO.Directory]::Exists($path)) { New-RemoteProtectedDirectory $path }
        Assert-RemoteProtected $path
    }
    $marker = Join-Path $Root 'batch-root.v2'
    if (![IO.File]::Exists($marker)) {
        if (@(Get-ChildItem -LiteralPath $Root -Force).Count) { throw 'RemoteRoot is not an empty dedicated batch directory.' }
        Write-RemoteProtectedText $marker "mdcap live batch v2: $Root"
    }
    Assert-RemoteBatchRoot $Root
}

function Set-RemoteTrustedOwner([string]$Path, [switch]$Tree) {
    if ((Get-Item -LiteralPath $Path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing to modify ownership on a reparse point: $Path"
    }
    $extra = if ($Tree) { '/T' }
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

function Assert-RemoteBatchRoot([string]$Root) {
    Assert-RemoteSeedPath $Root
    Assert-RemoteProtected (Split-Path -Parent $Root)
    Assert-RemoteProtected $Root
    $marker = Join-Path $Root 'batch-root.v2'
    Assert-RemoteProtected $marker
    if ([IO.File]::ReadAllText($marker) -cne "mdcap live batch v2: $Root") { throw 'Unrecognized batch root marker.' }
}

function Get-RemoteDeploymentPath([string]$Root, [string]$Commit) {
    if ($Commit -cnotmatch '^[a-f0-9]{40}$') { throw 'Expected a full resolved commit ID.' }
    Join-Path $Root "deployments\$Commit"
}

function Get-RemoteBatchRequest([string]$Control) {
    $full = [IO.Path]::GetFullPath($Control)
    $runs = Split-Path -Parent $full
    $root = Split-Path -Parent $runs
    $leaf = Split-Path -Leaf $full
    if ((Split-Path -Leaf $runs) -ne 'runs' -or $leaf -notmatch '^request-\d{8}-\d{6}-[a-f0-9]{8}$') {
        throw 'Invalid protected request path.'
    }
    Assert-RemoteBatchRoot $root
    foreach ($path in $runs, $full, (Join-Path $full 'request.v2'), (Join-Path $full 'config.json')) { Assert-RemoteProtected $path }
    if ([IO.File]::ReadAllText((Join-Path $full 'request.v2')) -cne $leaf) { throw 'Unexpected request ownership marker.' }
    $request = [IO.File]::ReadAllText((Join-Path $full 'config.json')) | ConvertFrom-Json
    if ($request.Request -ne $leaf.Substring(8) -or $request.Commit -notmatch '^[a-f0-9]{40}$') { throw 'Invalid request configuration.' }
    $source = Get-RemoteDeploymentPath $root $request.Commit
    $state = Join-Path $full 'state'
    $stateInfo = Get-Item -LiteralPath $state -Force
    if (!$stateInfo.PSIsContainer -or ($stateInfo.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Invalid request state directory.' }
    [pscustomobject]@{ Config = $request; Source = $source; State = $state }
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
