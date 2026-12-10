param([Parameter(Mandatory)][string]$Spec)
$ErrorActionPreference = 'Stop'
try {
    $request = Get-Content -LiteralPath $Spec -Raw | ConvertFrom-Json
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    while (!(Test-Path -LiteralPath "$Spec.go")) {
        if ([DateTime]::UtcNow -gt $deadline) { throw 'Parent did not release the process gate' }
        Start-Sleep -Milliseconds 50
    }
    Set-Location -LiteralPath $request.Directory
    $arguments = @($request.Arguments)
    if ($request.Cargo) {
        # Capture the original stderr stream at cmd, before PowerShell interprets
        # native stderr as errors. Merge any cmd-level diagnostics at the boundary.
        $cmd = [Diagnostics.ProcessStartInfo]::new((Join-Path $env:SystemRoot 'System32\cmd.exe'))
        $cmd.UseShellExecute = $false
        $cmd.CreateNoWindow = $true
        $cmd.WorkingDirectory = $request.Directory
        $cmd.EnvironmentVariables['MDCAP_BATCH_CARGO_EXE'] = $request.Executable
        $cmd.EnvironmentVariables['MDCAP_BATCH_CARGO_LOG'] = $request.CargoStderr
        $cmd.Arguments = '/d /v:off /s /c "("%MDCAP_BATCH_CARGO_EXE%" ' + ($arguments -join ' ') +
            ' 2>"%MDCAP_BATCH_CARGO_LOG%") 2>&1"'
        $child = [Diagnostics.Process]::Start($cmd)
        $child.WaitForExit()
        exit $child.ExitCode
    }
    if ($request.Gui) {
        $info = [Diagnostics.ProcessStartInfo]::new($request.Executable)
        $info.UseShellExecute = $false
        $info.WorkingDirectory = $request.Directory
        $info.Arguments = ($arguments | ForEach-Object {
            if ($_ -match '"') { throw 'A GUI argument contains an unsupported quote' }
            '"' + ($_ -replace '(\\+)$', '$1$1') + '"'
        }) -join ' '
        $child = [Diagnostics.Process]::Start($info)
        [IO.File]::WriteAllText("$Spec.pid", [string]$child.Id)
        $child.WaitForExit()
        exit $child.ExitCode
    }
    $ErrorActionPreference = 'Continue'
    & $request.Executable @arguments
    exit $LASTEXITCODE
} catch {
    [Console]::Error.WriteLine($_)
    exit 1
}
