[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidatePattern('\A[0-9]+\.[0-9]+\.[0-9]+\z')]
    [string]$Version,

    [ValidatePattern('\AKaan88/(?!.*\.\.)[A-Za-z0-9_-][A-Za-z0-9._-]{0,99}\z')]
    [string]$Repo = 'Kaan88/mdcap'
)

$ErrorActionPreference = 'Stop'
if ((Test-Path Env:RUSTFLAGS) -or (Test-Path Env:CARGO_ENCODED_RUSTFLAGS)) {
    throw 'Unset RUSTFLAGS and CARGO_ENCODED_RUSTFLAGS so Cargo uses the release CRT settings.'
}
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'release-imports.ps1')
. (Join-Path $PSScriptRoot 'release-build.ps1')
Push-Location $root
try {
    $cargo = Get-Content -LiteralPath Cargo.toml -Raw
    $workspace = [regex]::Match($cargo, '(?m)^\[workspace\.package\][^\S\r\n]*\r?\n(?<fields>[^\[]*)')
    $cargoVersion = [regex]::Match($workspace.Groups['fields'].Value, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
    if ($cargoVersion -cne $Version) {
        throw "Cargo.toml workspace version '$cargoVersion' differs from requested version '$Version'."
    }

    $notesName = "release-notes-$Version.md"
    $notesSource = "docs/release-notes/$Version.md"
    $notesFile = Get-Item -LiteralPath $notesSource
    if ($notesFile.Length -gt 64KB) { throw 'Release notes exceed the Hub 64 KiB limit.' }
    $notes = Get-Content -LiteralPath $notesSource -Encoding UTF8 |
        Where-Object { $_.Trim() -and $_ -notmatch '^\s*#' } | Select-Object -First 1
    if (-not $notes) { throw 'Put a one-line summary after the release notes heading.' }

    $installerScript = 'packaging/windows/mdcap.iss'
    $appGuid = [regex]::Match((Get-Content -LiteralPath $installerScript -Raw),
        '(?m)^#define AppGuid "([0-9A-Fa-f-]{36})"').Groups[1].Value
    $null = [guid]::ParseExact($appGuid, 'D')
    $uninstallKey = "{$appGuid}_is1"

    $iscc = (Get-Command ISCC.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1).Source
    if (-not $iscc) { $iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" }
    if (-not (Test-Path -LiteralPath $iscc -PathType Leaf)) { throw 'Inno Setup 6 ISCC.exe was not found.' }

    $dumpbin = (Get-Command dumpbin.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1).Source
    if (-not $dumpbin) {
        $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
        if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
            $dumpbin = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
                -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe' | Select-Object -First 1
        }
    }
    if (-not $dumpbin) { throw 'MSVC dumpbin.exe was not found. Use an x64 Visual Studio Developer PowerShell.' }

    Clear-MdcapNativeCodecArtifacts
    $artifactPaths = @{}
    # Both executables carry the commit in their protocol version token, so a resident and an
    # app executable from different builds refuse each other and ask for a restart.
    # The variable is set for this build only: left in the caller's shell it would stamp a
    # later ordinary build with a stale commit.
    $buildId = (& git rev-parse --short=12 HEAD)
    if ($LASTEXITCODE -ne 0 -or -not $buildId) { throw 'Cannot read the commit for MDCAP_BUILD_ID.' }
    $previousBuildId = $env:MDCAP_BUILD_ID
    try {
        $env:MDCAP_BUILD_ID = "$buildId".Trim()
        & cargo build --release --locked -p mdcap -p mdcap-app --message-format=json-render-diagnostics |
            ForEach-Object {
                $message = ConvertFrom-Json -InputObject $_
                if ($message.reason -eq 'compiler-artifact' -and $message.executable -and
                    $message.target.name -in @('mdcap', 'mdcap-app')) {
                    $artifactPaths[$message.target.name] = $message.executable
                }
            }
        $cargoExit = $LASTEXITCODE
    } finally {
        $env:MDCAP_BUILD_ID = $previousBuildId
    }
    if ($cargoExit -ne 0) { throw "Cargo build failed ($cargoExit)." }
    & (Join-Path $PSScriptRoot 'third-party-notices.ps1') -Check

    $executables = @(foreach ($name in 'mdcap', 'mdcap-app') {
        if (-not $artifactPaths.ContainsKey($name)) { throw "Cargo did not report $name.exe." }
        $artifactPaths[$name]
    })
    foreach ($exe in $executables) {
        $file = Get-Item -LiteralPath $exe
        $info = $file.VersionInfo
        if ($info.FileVersion -cne $Version -or $info.ProductVersion -cne $Version) {
            throw "$exe has FileVersion '$($info.FileVersion)' and ProductVersion '$($info.ProductVersion)'."
        }
        $reader = New-Object IO.BinaryReader ([IO.File]::OpenRead($file.FullName))
        try {
            $reader.BaseStream.Position = 0x3c
            $reader.BaseStream.Position = $reader.ReadInt32()
            if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
                throw "$exe is not an x64 Windows executable."
            }
        } finally {
            $reader.Dispose()
        }
        # /imports reports both ordinary and delay-load DLLs in the linked PE.
        $imports = & $dumpbin /nologo /imports $file.FullName
        if ($LASTEXITCODE -ne 0) { throw "dumpbin could not read the imports of $exe ($LASTEXITCODE)." }
        $dlls = @($imports | ForEach-Object {
            if ($_ -match '^\s*([\w.-]+\.dll)\s*$') { $Matches[1] }
        })
        Assert-MdcapReleaseImports $file.Name $dlls
        Write-Host "$($file.Name) passed the release import check ($($dlls.Count) Windows DLLs)."
    }

    $setupName = "mdcap-Setup-$Version.exe"
    $zipName = "mdcap-$Version-windows-x64.zip"
    $stage = "target/release-package/$Version"
    New-Item -ItemType Directory -Force $stage, dist | Out-Null
    & $iscc "/DAppVersion=$Version" "/DResidentExe=$($executables[0])" "/DAppExe=$($executables[1])" `
        "/O$(Join-Path $root $stage)" $installerScript
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed ($LASTEXITCODE)." }
    Copy-Item -LiteralPath $notesSource -Destination "$stage/$notesName" -Force
    Compress-Archive -LiteralPath ($executables + 'packaging/windows/portable/README.txt' + 'THIRD-PARTY-NOTICES.txt') `
        -DestinationPath "$stage/$zipName" -CompressionLevel Optimal -Force

    $files = @(@{
        Name = $setupName; Path = "$stage/$setupName"; Role = 'setup'
        Silent = '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART'; Scope = 'user'
    })
    $repoName = ($Repo -split '/', 2)[1]
    $global:LASTEXITCODE = 0
    & ./tools/write-hub-txt.ps1 -App mdcap -Repo $repoName -Version $Version -Notes $notes `
        -NotesFile $notesName -Kind setup -Exe mdcap.exe -Uninstall $uninstallKey `
        -Wait @('mdcap.exe', 'mdcap-app.exe') -Files $files -Out (Join-Path $root "$stage/hub.txt")
    if ($LASTEXITCODE -ne 0) { throw "Hub manifest generation failed ($LASTEXITCODE)." }

    $assetNames = @($setupName, $zipName, $notesName, 'hub.txt')
    $sums = foreach ($asset in $assetNames) {
        $hash = (Get-FileHash -LiteralPath "$stage/$asset" -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $asset"
    }
    [IO.File]::WriteAllText((Join-Path $root "$stage/SHA256SUMS"), ($sums -join "`n") + "`n")
    $assetNames += 'SHA256SUMS'
    foreach ($asset in $assetNames) {
        Copy-Item -LiteralPath "$stage/$asset" -Destination "dist/$asset" -Force
    }

    $assets = ($assetNames | ForEach-Object { "dist/$_" }) -join ' '
    Write-Host ''
    Write-Host 'Publication command for the release owner:'
    Write-Host "gh release create v$Version --repo $Repo --verify-tag --latest --title `"mdcap $Version beta`" --notes-file dist/$notesName $assets"
} finally {
    Pop-Location
}
