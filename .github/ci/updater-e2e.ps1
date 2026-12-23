param([Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force $Out | Out-Null
$local = $env:LOCALAPPDATA
$app = Join-Path $local 'Programs\mdcap'
$data = Join-Path $local 'mdcap'
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{F4461865-8F2D-44DD-9603-B7F0EB28112D}_is1'
function Shot([string]$Name) {
    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
    $bmp = [System.Drawing.Bitmap]::new($b.Width, $b.Height)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
    $bmp.Save((Join-Path $Out "$Name.png"))
}
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$tree = [System.Windows.Automation.TreeScope]::Descendants
$any = [System.Windows.Automation.Condition]::TrueCondition
function Window {
    $p = Get-Process mdcap-app -ErrorAction Ignore | Where-Object MainWindowHandle -NE 0 | Select-Object -First 1
    if ($p) { [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle) }
}
function Said([string]$Name) {
    $w = Window
    if (!$w) { Write-Host "[$Name] no window"; return }
    $null = $w.FindAll($tree, $any); Start-Sleep 2
    $texts = @($w.FindAll($tree, $any) | ForEach-Object { $_.Current.Name } | Where-Object { $_ })
    $texts | ForEach-Object { Write-Host "[$Name] $_" }
    $texts
}
function Press([string]$Like) {
    $e = (Window).FindAll($tree, $any) | Where-Object { $_.Current.Name -like $Like -and $_.Current.IsEnabled } |
        Where-Object { $_.GetSupportedPatterns() -contains [System.Windows.Automation.InvokePattern]::Pattern } | Select-Object -First 1
    if (!$e) { throw "nothing to press like $Like" }
    Write-Host "press: $($e.Current.Name)"
    $e.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
}
function Processes { Get-CimInstance Win32_Process -Filter "Name like 'mdcap%'" | Select-Object ProcessId, Name, CommandLine }
function Until([scriptblock]$Test, [string]$What, [int]$Seconds = 60) {
    $end = (Get-Date).AddSeconds($Seconds)
    while (!(& $Test)) {
        if ((Get-Date) -gt $end) { Shot 'timeout'; Processes | Format-Table -AutoSize | Out-String -Width 300 | Write-Host; throw "Timed out: $What" }
        Start-Sleep -Milliseconds 250
    }
    Write-Host "ok: $What"
}
$iscc = @("${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if (!$iscc) { choco install innosetup --no-progress -y; $iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" }
foreach ($v in '0.5.0', '99.0.0') { & $iscc /Qp "/DAppVersion=$v" packaging/windows/mdcap.iss; if ($LASTEXITCODE) { throw "ISCC $v" } }
$silent = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
$first = Start-Process "target\installer\mdcap-Setup-0.5.0.exe" -ArgumentList $silent -Wait -PassThru
if ($first.ExitCode) { throw "first install: $($first.ExitCode)" }
Get-Content (Join-Path $env:APPDATA 'mdcap\settings.txt') | Tee-Object (Join-Path $Out 'settings.txt')
Start-Process (Join-Path $app 'mdcap.exe')
$log = Join-Path $data 'log\resident.log'
Until { (Test-Path $log) -and (Select-String -Path $log -Pattern 'Update check:' -Quiet) } 'the check at start ran and was logged' 90
Select-String -Path $log -Pattern 'Update check' | ForEach-Object Line
Until { !(Processes | Where-Object CommandLine -Match 'update --check') } 'the check has exited'

function Stage {
    $dir = Join-Path $data 'update\setup'
    Remove-Item -Recurse -Force $dir -ErrorAction Ignore
    New-Item -ItemType Directory -Force $dir | Out-Null
    $setup = Join-Path $dir 'mdcap-Setup-99.0.0.exe'
    Copy-Item "target\installer\mdcap-Setup-99.0.0.exe" $setup
    Copy-Item (Join-Path $app 'mdcap-app.exe') (Join-Path $dir 'mdcap-update.exe')
    $sha = (Get-FileHash $setup).Hash.ToLower(); $size = (Get-Item $setup).Length
    $text = (Get-Content -Raw crates/mdcap-update/tests/samples/hub-0.5.0.txt) -replace '0\.5\.0', '99.0.0'
    $text = $text -replace 'bae12f4720d5316feaad5af945958d3e047a48d8ddebe5c4cfb60802e2a63626', $sha -replace '9913923', "$size"
    [IO.File]::WriteAllText((Join-Path $dir 'hub.txt'), $text)
    [IO.File]::WriteAllText((Join-Path $data 'update\found.txt'), $text)
    Join-Path $dir 'mdcap-update.exe'
}
function Run-Update {
    $runner = Stage
    $p = Start-Process $runner -ArgumentList 'update', '--setup', '--app', "`"$app`"", '--release', '99.0.0' -PassThru
    if (!$p.WaitForExit(180000)) { throw 'the runner did not end' }
    $p.ExitCode
}
function Tray { @(Processes | Where-Object Name -EQ 'mdcap.exe').ProcessId }

Write-Host '--- an open window: Setup cannot go on'
$tray = Tray
Start-Process (Join-Path $app 'mdcap-app.exe') -ArgumentList 'ui'
Start-Sleep 5
Shot 'window-before'
$code = Run-Update
Write-Host "runner: $code"
if ($code -ne 1) { throw 'a busy update must fail' }
if ((Get-ItemProperty $key).DisplayVersion -ne '0.5.0') { throw 'the busy update installed something' }
Until { Tray } 'the tray is back after the failed update'
Write-Host "tray before $tray, after $(Tray)"
Start-Sleep 4
Shot 'busy'
$text = Said 'busy'
if (!($text -like '*99.0.0 was not installed. mdcap was busy*')) { throw 'the window does not say why' }
Processes | Format-Table -AutoSize | Out-String -Width 300 | Write-Host
Until { !(Test-Path (Join-Path $data 'update\outcome.txt')) } 'the window has told the outcome'
Get-Process mdcap-app | Where-Object MainWindowTitle | ForEach-Object { $_.CloseMainWindow() | Out-Null }
Until { !(Processes | Where-Object CommandLine -Match ' ui') } 'the window is closed'

Write-Host '--- nothing in the way'
$tray = Tray
$code = Run-Update
Write-Host "runner: $code"
if ($code -ne 0) { Get-Content (Join-Path $data 'update\outcome.txt') -ErrorAction Ignore; throw 'the update failed' }
if ((Get-ItemProperty $key).DisplayVersion -ne '99.0.0') { throw 'the version was not installed' }
Until { Tray } 'the tray is back'
Write-Host "tray before $tray, after $(Tray)"
Until { Processes | Where-Object CommandLine -Match 'ui --page updates' } 'the window is open again'
Start-Sleep 4
Shot 'installed'
$text = Said 'installed'
if (!($text -like '*99.0.0 was installed*')) { throw 'the window does not say that it was installed' }
Processes | Format-Table -AutoSize | Out-String -Width 300 | Write-Host
if (Test-Path (Join-Path $data 'update\found.txt')) { throw 'the installed release is still on offer' }
Get-ChildItem -Recurse (Join-Path $data 'update') | ForEach-Object FullName

Write-Host '--- another file in place of the checked Setup'
Get-Process mdcap-app | Where-Object MainWindowTitle | ForEach-Object { $_.CloseMainWindow() | Out-Null }
Until { !(Processes | Where-Object CommandLine -Match ' ui') } 'the window is closed'
$runner = Stage
Add-Content (Join-Path (Split-Path $runner) 'mdcap-Setup-99.0.0.exe') 'x'
$p = Start-Process $runner -ArgumentList 'update', '--setup', '--app', "`"$app`"", '--release', '99.0.0' -PassThru
if (!$p.WaitForExit(60000) -or $p.ExitCode -ne 1) { throw 'a changed Setup was run' }
Start-Sleep 4
Shot 'refused'
$text = Said 'refused'
if (!($text -like '*99.0.0 was not installed*')) { throw 'the window does not say why' }

Write-Host '--- a press in the window: the release is not on GitHub, so its Setup is not there'
Press '*99.0.0 is ready*'
Start-Sleep 10
$text = Said 'pressed'
if (!($text -like '*no longer there*')) { throw 'the failed download is not told' }
Press 'Check now*'
Start-Sleep 10
$text = Said 'checked'
if (!($text -like '*This is the newest version*')) { throw 'Check now said something else' }
if (Test-Path (Join-Path $data 'update\found.txt')) { throw 'an older release is still on offer' }
Copy-Item $log (Join-Path $Out 'resident.log')
