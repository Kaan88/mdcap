# Parse only. This script never imports or executes a batch phase.
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$files = @(Get-ChildItem -LiteralPath $PSScriptRoot -File -Filter '*.ps1') +
    @(Get-Item -LiteralPath (Join-Path $repo 'docs\gpu-standby-held-measure.ps1'))
$failures = [System.Collections.Generic.List[string]]::new()
foreach ($file in $files) {
    $tokens = $null
    $errors = $null
    $null = [System.Management.Automation.Language.Parser]::ParseFile($file.FullName, [ref]$tokens, [ref]$errors)
    foreach ($errorRecord in $errors) {
        $failures.Add(('{0}:{1} {2}' -f $file.Name, $errorRecord.Extent.StartLineNumber, $errorRecord.Message))
    }
}
if ($failures.Count) { throw ("PowerShell $($PSVersionTable.PSVersion) parsing failed." + [Environment]::NewLine + ($failures -join [Environment]::NewLine)) }
"Parsed $($files.Count) batch scripts in PowerShell $($PSVersionTable.PSVersion)."
if ($PSVersionTable.PSVersion.Major -ne 5) {
    $windowsPowerShell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    & $windowsPowerShell -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $PSCommandPath
    if ($LASTEXITCODE -ne 0) { throw 'Windows PowerShell 5.1 parse check failed.' }
}
