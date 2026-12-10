function New-BatchDiskFixture([string]$RunDirectory, [string]$Mode, [scriptblock]$Save, [scriptblock]$DiskPart) {
    $paths = Get-BatchVhdPaths $RunDirectory $Mode
    $vhd = $paths.Image
    $mount = $paths.Mount
    Assert-PlainBatchPath $vhd
    Assert-PlainBatchPath $mount
    if ((Test-Path -LiteralPath $vhd) -or (Test-Path -LiteralPath $mount)) { throw 'VHD fixture already exists' }
    $token = [guid]::NewGuid().ToString('N')
    $label = 'MD' + $token.Substring(0, 8)
    $capacityMiB = if ($Mode -eq 'disk-start-refused') { 1536 } else { 2560 }
    if (($vhd + $mount) -match '["\r\n]') { throw 'VHD paths contain an unsupported character' }
    $entry = [pscustomobject]@{ Mode = $Mode; Image = $vhd; Mount = $mount; Label = $label; VolumeGuid = ''; Token = $token }
    & $Save $entry
    [IO.Directory]::CreateDirectory((Split-Path -Parent $vhd)) | Out-Null
    [IO.Directory]::CreateDirectory($mount) | Out-Null
    $create = Join-Path (Split-Path -Parent $vhd) 'diskpart-create.txt'
    [IO.File]::WriteAllLines($create, @(
        ('create vdisk file="{0}" maximum={1} type=fixed' -f $vhd, $capacityMiB),
        ('select vdisk file="{0}"' -f $vhd),
        'attach vdisk', 'convert gpt', 'create partition primary',
        'gpt attributes=0x8000000000000000', "format fs=ntfs quick label=$label", 'exit'
    ))
    & $DiskPart $create
    $entry.VolumeGuid = Get-BatchVhdVolumeGuid $entry
    & $Save $entry
    $mountvol = Join-Path $env:SystemRoot 'System32\mountvol.exe'
    $messages = @(& $mountvol "$mount\" $entry.VolumeGuid)
    if ($LASTEXITCODE -ne 0) { throw "Mounting the verified VHD failed: $($messages -join ' ')" }
    if (!((Get-Item -LiteralPath $mount -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        [LiveBatchDisk]::VolumeGuid("$mount\") -ne $entry.VolumeGuid -or [LiveBatchDisk]::VolumeLabel("$mount\") -ne $label) {
        throw 'The mount does not identify the dedicated batch VHD.'
    }
    [IO.File]::WriteAllText($entry.VolumeGuid + 'mdcap-volume-token', $token)
    return $entry
}
