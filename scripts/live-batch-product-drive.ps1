# Unattended driving of the product recording route: synthetic keys and pointer, the tray menu,
# the picker, the recording bar and the resident's message boxes.
#
# The first half is pure: it plans cases and builds input sequences, menu lookups and geometry
# from values, and is covered by scripts/live-batch-unit.ps1 without a desktop. The second half
# sends input and reads windows through [LiveBatchInput]; every wait in it is bounded and
# fails with the name of the step that did not happen.

# ---------------------------------------------------------------------------------------------
# Pure: keys
# ---------------------------------------------------------------------------------------------

$script:ProductModifierKeys = @{ Win = 0x5B; Ctrl = 0x11; Alt = 0x12; Shift = 0x10 }
$script:ProductNamedKeys = @{
    PrintScreen = 0x2C; Pause = 0x13; ScrollLock = 0x91; Space = 0x20; Enter = 0x0D; Escape = 0x1B
    Tab = 0x09; Backspace = 0x08; Delete = 0x2E; Insert = 0x2D; Home = 0x24; End = 0x23
    PageUp = 0x21; PageDown = 0x22; Up = 0x26; Down = 0x28; Left = 0x25; Right = 0x27
    Comma = 0xBC; Period = 0xBE; Semicolon = 0xBA; Quote = 0xDE; Slash = 0xBF; Backslash = 0xDC
    Minus = 0xBD; Equal = 0xBB; BracketLeft = 0xDB; BracketRight = 0xDD; Backquote = 0xC0
}

# A key as the key table writes it ("Win+Shift+R") as virtual keys: modifiers in the order
# given, then the key itself. Names are the ones in crates/mdcap-model/src/keytable.rs.
function ConvertFrom-ProductKeyText([string]$Text) {
    $parts = @($Text -split '\+' | ForEach-Object { $_.Trim() })
    if (!$parts.Count -or ($parts | Where-Object { !$_ })) { throw "Not a key: '$Text'." }
    $modifiers = @()
    for ($i = 0; $i -lt $parts.Count - 1; $i++) {
        if (!$script:ProductModifierKeys.ContainsKey($parts[$i])) { throw "Unknown modifier '$($parts[$i])' in key '$Text'." }
        $modifiers += $script:ProductModifierKeys[$parts[$i]]
    }
    $name = $parts[-1]
    $vk = if ($name -cmatch '^[A-Z]$') { [int][char]$name }
        elseif ($name -cmatch '^[0-9]$') { [int][char]$name }
        elseif ($name -cmatch '^F([1-9]|1[0-9]|2[0-4])$') { 0x6F + [int]$Matches[1] }
        elseif ($script:ProductNamedKeys.ContainsKey($name)) { $script:ProductNamedKeys[$name] }
        else { throw "Unknown key '$name' in '$Text'." }
    [pscustomobject]@{ Text = $Text; Modifiers = @($modifiers); Key = [int]$vk }
}

function New-ProductStep([string]$Kind, [hashtable]$Values = @{}) {
    $step = [ordered]@{ Kind = $Kind; Vk = 0; Up = $false; X = 0; Y = 0; Button = 0; Ms = 0 }
    foreach ($name in $Values.Keys) { $step[$name] = $Values[$name] }
    [pscustomobject]$step
}

# The input sequence of one key chord: modifiers down in order, the key down and up, modifiers
# up in reverse. Nothing is sent here.
function Get-ProductKeyInputs($Key, [int]$HoldMs = 40) {
    $steps = @()
    foreach ($vk in $Key.Modifiers) { $steps += New-ProductStep 'key' @{ Vk = $vk } }
    $steps += New-ProductStep 'key' @{ Vk = $Key.Key }
    $steps += New-ProductStep 'wait' @{ Ms = $HoldMs }
    $steps += New-ProductStep 'key' @{ Vk = $Key.Key; Up = $true }
    for ($i = $Key.Modifiers.Count - 1; $i -ge 0; $i--) {
        $steps += New-ProductStep 'key' @{ Vk = $Key.Modifiers[$i]; Up = $true }
    }
    $steps
}

# The rows of a resident status file: "row=<key> = <mode>[, <after>]<TAB><state>".
function Get-ProductStatusRows([string]$Status) {
    foreach ($line in $Status -split "\r?\n") {
        if ($line -notmatch '^row=(.+?) = ([^,\t]+)(?:, ([^\t]+))?\t(.*)$') { continue }
        [pscustomobject]@{ Key = $Matches[1].Trim(); Mode = $Matches[2].Trim(); State = $Matches[4].Trim() }
    }
}

# The key of the first row of this mode that Windows gave the resident. A refused or paused
# row cannot be driven: its key never reaches mdcap.
function Select-ProductHotkey($Rows, [string]$Mode) {
    $row = @($Rows | Where-Object { $_.Mode -ceq $Mode -and $_.State -ceq 'registered' }) | Select-Object -First 1
    if (!$row) {
        $seen = @($Rows | Where-Object { $_.Mode -ceq $Mode } | ForEach-Object { "$($_.Key) ($($_.State))" }) -join ', '
        throw "No registered hotkey for '$Mode'. Rows of that mode: $(if ($seen) { $seen } else { 'none' })."
    }
    ConvertFrom-ProductKeyText $row.Key
}

# The key table an unattended run writes when the disposable profile has none. Each mode gets
# a key Windows does not own, and Win+Shift+R stays as a second Record row so its
# registration state is still reported.
function Get-ProductDefaultKeys {
    @(
        'Ctrl+Alt+Shift+F9 = select'
        'Ctrl+Alt+Shift+F10 = record'
        'Ctrl+Alt+Shift+F11 = record-last-region'
        'Win+Shift+R = record'
    ) -join "`r`n"
}

# ---------------------------------------------------------------------------------------------
# Pure: pointer and geometry
# ---------------------------------------------------------------------------------------------

# A physical screen point as SendInput's absolute virtual-desktop coordinates (0..65535).
function ConvertTo-ProductAbsolute([int]$X, [int]$Y, [int[]]$Virtual) {
    if ($Virtual.Count -ne 4 -or $Virtual[2] -lt 2 -or $Virtual[3] -lt 2) { throw 'The virtual desktop has no size.' }
    if ($X -lt $Virtual[0] -or $Y -lt $Virtual[1] -or $X -ge $Virtual[0] + $Virtual[2] -or $Y -ge $Virtual[1] + $Virtual[3]) {
        throw "Point $X,$Y is outside the desktop."
    }
    $nx = [int][Math]::Round(($X - $Virtual[0]) * 65535.0 / ($Virtual[2] - 1))
    $ny = [int][Math]::Round(($Y - $Virtual[1]) * 65535.0 / ($Virtual[3] - 1))
    [pscustomobject]@{ X = $nx; Y = $ny }
}

function Get-ProductMoveStep([int]$X, [int]$Y, [int[]]$Virtual) {
    $at = ConvertTo-ProductAbsolute $X $Y $Virtual
    New-ProductStep 'move' @{ X = $at.X; Y = $at.Y }
}

# A click: move, settle, press, release. Button 0 is left, 1 is right.
function Get-ProductClickInputs([int]$X, [int]$Y, [int[]]$Virtual, [int]$Button = 0) {
    @(
        (Get-ProductMoveStep $X $Y $Virtual)
        (New-ProductStep 'wait' @{ Ms = 120 })
        (New-ProductStep 'button' @{ Button = $Button })
        (New-ProductStep 'wait' @{ Ms = 60 })
        (New-ProductStep 'button' @{ Button = $Button; Up = $true })
    )
}

# A left drag from one point to another through intermediate points, so the picker sees
# movement between press and release.
function Get-ProductDragInputs([int[]]$From, [int[]]$To, [int[]]$Virtual, [int]$Moves = 6) {
    if ($Moves -lt 1) { throw 'A drag needs at least one move.' }
    $steps = @((Get-ProductMoveStep $From[0] $From[1] $Virtual), (New-ProductStep 'wait' @{ Ms = 150 }), (New-ProductStep 'button'))
    for ($i = 1; $i -le $Moves; $i++) {
        $x = [int][Math]::Round($From[0] + ($To[0] - $From[0]) * $i / $Moves)
        $y = [int][Math]::Round($From[1] + ($To[1] - $From[1]) * $i / $Moves)
        $steps += New-ProductStep 'wait' @{ Ms = 40 }
        $steps += Get-ProductMoveStep $x $y $Virtual
    }
    $steps += New-ProductStep 'wait' @{ Ms = 120 }
    $steps += New-ProductStep 'button' @{ Up = $true }
    $steps
}

# The region a take records: the middle of the primary display, a quarter of each side from
# the edges, even-sized, and large enough for the recorder (at least 320 by 240).
function Get-ProductRegion([int[]]$Primary) {
    if ($Primary[0] -lt 640 -or $Primary[1] -lt 480) { throw "The primary display is too small for a region take ($($Primary -join 'x'))." }
    $left = [int]($Primary[0] / 4); $top = [int]($Primary[1] / 4)
    $right = $Primary[0] - $left; $bottom = $Primary[1] - $top
    [pscustomobject]@{ From = @($left, $top); To = @($right, $bottom) }
}

function Get-ProductRectCenter([int]$Left, [int]$Top, [int]$Right, [int]$Bottom) {
    if ($Right -le $Left -or $Bottom -le $Top) { throw "Empty rectangle $Left,$Top,$Right,$Bottom." }
    [pscustomobject]@{ X = [int](($Left + $Right) / 2); Y = [int](($Top + $Bottom) / 2) }
}

# A recording control's centre from the window property the recorder publishes
# (crates/mdcap-app/src/record/ui.rs, `control_point`): 1 + x + (y << 16), zero when the
# control is not offered.
function ConvertFrom-ProductControlPoint([long]$Value) {
    if ($Value -le 0) { return $null }
    $packed = $Value - 1
    [pscustomobject]@{ X = [int]($packed -band 0xffff); Y = [int](($packed -shr 16) -band 0xffff) }
}

# ---------------------------------------------------------------------------------------------
# Pure: the tray menu and the resident log
# ---------------------------------------------------------------------------------------------

# The tray menu's command ids (crates/mdcap/src/menu.rs).
$script:ProductMenu = @{
    Record = 104; Open = 105; TakeWindowsKeys = 107; GiveWindowsKeysBack = 108
    Stop = 110; Toggle = 111; End = 112; CaptureRegion = 100
}

# One item of a described menu by command id; $null when the menu does not have it.
function Find-ProductMenuItem($Items, [int]$Id) {
    @($Items | Where-Object { !$_.Separator -and !$_.Submenu -and [int]$_.Id -eq $Id }) | Select-Object -First 1
}

# The item to click for a command: present, enabled and with a rectangle on screen.
function Get-ProductMenuTarget($Items, [int]$Id, [string]$What) {
    $item = Find-ProductMenuItem $Items $Id
    $texts = @($Items | Where-Object { !$_.Separator } | ForEach-Object { $_.Text }) -join ' | '
    if (!$item) { throw "The tray menu has no '$What' item (id $Id). It shows: $texts" }
    if (!$item.Enabled) { throw "The tray menu's '$What' item is disabled." }
    $center = Get-ProductRectCenter $item.Left $item.Top $item.Right $item.Bottom
    [pscustomobject]@{ Item = $item; X = $center.X; Y = $center.Y }
}

# The resident's user notices in a log excerpt: "recording: <text>" lines.
function Get-ProductNotices([string[]]$Log) {
    foreach ($line in $Log) {
        if ($line -match '(?:^|\s)recording: (.+)$') { $Matches[1] }
    }
}

# What the log must show for a second Record press that closed the picker: one start, a
# press that was a Stop, a cancelled pick, and no notice at all.
function Test-ProductQuickCancel([string[]]$Log) {
    $Log = @($Log)
    $problems = @()
    if (@($Log -match 'hotkey: record key: (start|ask the recorder first)$').Count -ne 1) { $problems += 'expected exactly one start decision' }
    if (!@($Log -match 'hotkey: record key: stop( once the take is known)?$').Count) { $problems += 'the second press was not a Stop' }
    if (!@($Log -match 'capture done: id=- outcome=cancelled').Count) { $problems += 'the picker did not report Done(Cancelled)' }
    if (@($Log -match 'outcome=recording-started').Count) { $problems += 'a recording started' }
    $notices = @(Get-ProductNotices $Log)
    if ($notices.Count) { $problems += "notices were shown: $($notices -join ' / ')" }
    $problems
}

# What the log must show after End recording was confirmed for recorder $ProcessId.
function Test-ProductEndRecording([string[]]$Log, [int]$ProcessId) {
    $Log = @($Log)
    $problems = @()
    if (!@(Get-ProductNotices $Log | Where-Object { $_ -match '^The recorder is not responding' }).Count) { $problems += 'no "not responding" notice' }
    if (!@($Log -match "record: ended recorder pid $ProcessId$").Count) { $problems += "the resident did not log ending recorder $ProcessId" }
    if (!@($Log -match 'recording recovery: started pid \d+$').Count) { $problems += 'recovery was not started after the recorder ended' }
    $problems
}

# ---------------------------------------------------------------------------------------------
# Pure: the plan
# ---------------------------------------------------------------------------------------------

# The cases of the product route, in order. `Count` is the number of new finished recordings
# with a Videos copy the case must leave. `Steps` is what an operator does with -Interactive;
# `Drive` is what the unattended driver does.
function Get-ProductRecordCases {
    @(
        @{ Name = 'baseline-screenshot'; Kind = 'screenshot'; Count = 0
            Steps = 'Take a region screenshot with the configured key.'
            Drive = 'SendInput the select hotkey, drag a region on the primary display, Enter.' }
        @{ Name = 'tray-region-bar'; Kind = 'take'; Count = 1; Route = 'menu'; Mode = 'record'; Target = 'region'; Stop = 'bar'; Pause = $true
            Steps = 'Use tray Record, drag a region in the picker and accept. Pause and resume with the bar, then stop with the bar.'
            Drive = 'Open the tray menu, click Record; drag a region, Enter; click the bar Pause, Resume and Stop at their published points.' }
        @{ Name = 'key-window-key'; Kind = 'take'; Count = 1; Route = 'hotkey'; Mode = 'record'; Target = 'window'; Stop = 'key'
            Steps = 'Press the configured Record hotkey, choose a window and accept. Stop by pressing the same key again.'
            Drive = 'SendInput the Record hotkey; click a helper window in the picker, Enter; SendInput the same hotkey.' }
        @{ Name = 'tray-display-tray'; Kind = 'take'; Count = 1; Route = 'menu'; Mode = 'record'; Target = 'display'; Stop = 'menu'
            Steps = 'Use tray Record, choose a display and accept. Stop with the native tray menu.'
            Drive = 'Open the tray menu, click Record; pointer to the primary display, F, Enter; open the tray menu, click Stop recording.' }
        @{ Name = 'last-region'; Kind = 'take'; Count = 1; Route = 'hotkey'; Mode = 'record-last-region'; Target = 'last'; Stop = 'bar'
            Steps = 'Press the configured RecordLastRegion hotkey, confirm the screenshot region was restored, then accept and stop.'
            Drive = 'SendInput the RecordLastRegion hotkey; Enter without selecting (only a restored region can be accepted); bar Stop.' }
        @{ Name = 'cancel'; Kind = 'cancel'; Count = 0; Route = 'menu'; Mode = 'record'
            Steps = 'Use tray Record and press Escape before Accept.'
            Drive = 'Open the tray menu, click Record; Escape in the picker.' }
        @{ Name = 'back-to-back'; Kind = 'take'; Count = 2; Route = 'menu'; Mode = 'record'; Target = 'region'; Stop = 'bar'
            Steps = 'Use tray Record for two takes. As soon as the first Stop finishes, start the second without waiting for the first editor or copy. Leave the second editor open.'
            Drive = 'Tray Record, region, Enter, bar Stop; as soon as the menu offers Record again, the same a second time.' }
        @{ Name = 'quick-double-press'; Kind = 'quick-cancel'; Count = 0; Route = 'hotkey'; Mode = 'record'
            Steps = 'Press the Record hotkey twice quickly while the picker is open and nothing is selected. Wait fifteen seconds.'
            Drive = 'SendInput the Record hotkey twice 150 ms apart; wait 14 s for a notice that must not come.' }
        @{ Name = 'nested-modal'; Kind = 'nested'; Count = 1; Route = 'hotkey'; Mode = 'record'; Target = 'region'; Stop = 'bar'
            Steps = 'Start a take. Open the tray menu, choose the Windows screenshot keys item and leave its message box open. Stop with the bar, wait for the editor, then answer Cancel.'
            Drive = 'Hotkey take; tray menu, click the Windows keys item; with its message box open click the bar Stop and wait for the editor; click Cancel.' }
        @{ Name = 'open-mdcap'; Kind = 'open'; Count = 0
            Steps = 'Choose Open mdcap in the tray menu.'
            Drive = 'Open the tray menu, click Open mdcap; exactly one main window of the library stays.' }
        @{ Name = 'end-recording'; Kind = 'end'; Count = 0; Route = 'hotkey'; Mode = 'record'; Target = 'region'
            Steps = 'Start a take, suspend the recorder process, press Record. After the not-responding notice choose End recording, answer No, then choose it again and answer Yes.'
            Drive = 'Hotkey take; NtSuspendProcess on the verified recorder; menu must lack End recording; hotkey Stop; after the notice click End recording, No, then End recording, Yes; recovery must start and offer the clip.' }
        @{ Name = 'post-screenshot'; Kind = 'screenshot'; Count = 0
            Steps = 'Take another region screenshot.'
            Drive = 'As baseline-screenshot; timings are saved for comparison.' }
    ) | ForEach-Object { [pscustomobject]$_ }
}

# The dry run's lines for the product route.
function Get-ProductRecordPlan([switch]$Interactive) {
    foreach ($case in Get-ProductRecordCases) {
        '    {0,-20} {1}' -f $case.Name, $(if ($Interactive) { $case.Steps } else { $case.Drive })
    }
}

# ---------------------------------------------------------------------------------------------
# Driving. Nothing below runs in the unit checks.
# ---------------------------------------------------------------------------------------------

# Wait for $Test to return something, at most $TimeoutMs. The step's name is the error.
function Wait-ProductStep([string]$Step, [int]$TimeoutMs, [scriptblock]$Test, [int]$PollMs = 100) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        $value = & $Test
        if ($value) { return $value }
        if ($watch.ElapsedMilliseconds -ge $TimeoutMs) { throw "$Step did not happen within $([int]($TimeoutMs / 1000)) s." }
        Start-Sleep -Milliseconds $PollMs
    }
}

function Send-ProductInputs($Steps, [string]$Step) {
    try {
        foreach ($one in $Steps) {
            switch ($one.Kind) {
                'key' { [LiveBatchInput]::Key($one.Vk, $one.Up) }
                'move' { [LiveBatchInput]::Move($one.X, $one.Y) }
                'button' { [LiveBatchInput]::Button($one.Button, $one.Up) }
                'wait' { Start-Sleep -Milliseconds $one.Ms }
                default { throw "Unknown input step '$($one.Kind)'." }
            }
        }
    } catch { throw "$Step could not be sent. $($_.Exception.Message)" }
}

function Send-ProductKey([string]$KeyText, [string]$Step) {
    Send-ProductInputs (Get-ProductKeyInputs (ConvertFrom-ProductKeyText $KeyText)) $Step
}

function Send-ProductClick([int]$X, [int]$Y, [string]$Step, [int]$Button = 0) {
    Send-ProductInputs (Get-ProductClickInputs $X $Y ([LiveBatchInput]::VirtualScreen()) $Button) $Step
}

# The driver's view of one run: the resident, its files and the keys it holds.
function New-ProductDriver($Process, [string]$Resident, [string]$App, [string]$Library, [string]$ResidentLog, [int]$SessionId) {
    $window = @([LiveBatchInput]::WindowsTitled('mdcap-resident', 'mdcap resident') |
        Where-Object { [LiveBatchInput]::WindowProcess($_) -eq $Process.Id })
    if ($window.Count -ne 1) { throw "Expected one resident window for PID $($Process.Id); found $($window.Count)." }
    [pscustomobject]@{
        Process = $Process; Resident = $Resident; App = $App; Library = $Library; Log = $ResidentLog
        SessionId = $SessionId; Window = $window[0]; Keys = @{}; MenuRoute = ''; Suspended = $null; Helper = $null
        HelperWindow = [IntPtr]::Zero
    }
}

function Get-ProductStatusText($Driver, [string]$Name) {
    $path = Join-Path $itemPath "$Name-status.txt"
    Invoke-BatchCommand $Driver.Resident @('--status', $path)
    Get-Content -LiteralPath $path -Raw
}

# Wait until a standby helper is ready and is not $Previous (0 for any).
function Wait-ProductStandby($Driver, [string]$Name, [int]$Previous, [int]$TimeoutMs = 30000) {
    Wait-ProductStep "$Name`: a fresh ready capture helper" $TimeoutMs {
        $status = Get-ProductStatusText $Driver $Name
        $standby = [regex]::Match($status, '(?m)^standby_pid=([1-9]\d*)\r?$')
        if ($status -match '(?m)^standby=ready\r?$' -and $standby.Success -and [int]$standby.Groups[1].Value -ne $Previous) {
            [int]$standby.Groups[1].Value
        }
    } 500
}

function Get-ProductLogTail($Driver, [int]$Skip) {
    Get-Content -LiteralPath $Driver.Log | Select-Object -Skip $Skip
}

function Wait-ProductLog($Driver, [int]$Skip, [string]$Pattern, [string]$Step, [int]$TimeoutMs) {
    Wait-ProductStep $Step $TimeoutMs {
        @(Get-ProductLogTail $Driver $Skip) -match $Pattern | Select-Object -First 1
    } 250
}

# --- the tray menu ---

function Get-ProductMenuWindow($Driver) {
    @([LiveBatchInput]::Windows('#32768', [uint32]$Driver.Process.Id)) | Select-Object -First 1
}

# Open the tray menu and return its items. The icon is right-clicked where the shell reports
# it; when the shell hides it (the overflow flyout of a new profile) the menu is asked for the
# way a second start of mdcap.exe does, which shows the same native menu at the pointer.
function Open-ProductMenu($Driver, [string]$Step) {
    if (Get-ProductMenuWindow $Driver) { throw "$Step`: a tray menu is already open." }
    $menu = $null
    $icon = [LiveBatchInput]::TrayIcon($Driver.Window, 1)
    if ($icon) {
        $at = Get-ProductRectCenter $icon[0] $icon[1] $icon[2] $icon[3]
        Send-ProductClick $at.X $at.Y "$Step`: right-click on the tray icon" 1
        try { $menu = Wait-ProductStep 'menu' 3000 { Get-ProductMenuWindow $Driver } } catch { $menu = $null }
        if ($menu) { $Driver.MenuRoute = 'tray icon' }
    }
    if (!$menu) {
        $primary = [LiveBatchInput]::PrimaryScreen()
        Send-ProductInputs @((Get-ProductMoveStep ([int]($primary[0] / 2)) ([int]($primary[1] / 2)) ([LiveBatchInput]::VirtualScreen()))) "$Step`: pointer to the display centre"
        Invoke-BatchCommand $Driver.Resident @()
        $menu = Wait-ProductStep "$Step`: the tray menu" 5000 { Get-ProductMenuWindow $Driver }
        $Driver.MenuRoute = 'second start'
    }
    Start-Sleep -Milliseconds 250
    [pscustomobject]@{ Window = $menu; Items = @([LiveBatchInput]::MenuItems($menu)) }
}

function Close-ProductMenu($Driver, [string]$Step) {
    Send-ProductKey 'Escape' "$Step`: Escape to close the tray menu"
    [void](Wait-ProductStep "$Step`: the tray menu closing" 3000 { !(Get-ProductMenuWindow $Driver) })
}

# Open the menu, click the command and wait for the menu to close.
function Invoke-ProductMenu($Driver, [int]$Id, [string]$What, [string]$Step) {
    $menu = Open-ProductMenu $Driver $Step
    try { $target = Get-ProductMenuTarget $menu.Items $Id $What }
    catch { Close-ProductMenu $Driver $Step; throw "$Step`: $($_.Exception.Message)" }
    Send-ProductClick $target.X $target.Y "$Step`: click on '$What'"
    [void](Wait-ProductStep "$Step`: the tray menu closing after '$What'" 3000 { !(Get-ProductMenuWindow $Driver) })
}

# Open the menu until it offers Record (a take that is finishing shows it disabled).
function Invoke-ProductMenuRecord($Driver, [string]$Step, [int]$TimeoutMs = 30000) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        $menu = Open-ProductMenu $Driver $Step
        $item = Find-ProductMenuItem $menu.Items $script:ProductMenu.Record
        if ($item -and $item.Enabled) {
            $at = Get-ProductRectCenter $item.Left $item.Top $item.Right $item.Bottom
            Send-ProductClick $at.X $at.Y "$Step`: click on 'Record'"
            [void](Wait-ProductStep "$Step`: the tray menu closing after 'Record'" 3000 { !(Get-ProductMenuWindow $Driver) })
            return
        }
        Close-ProductMenu $Driver $Step
        if ($watch.ElapsedMilliseconds -ge $TimeoutMs) { throw "$Step`: the tray menu did not offer Record within $([int]($TimeoutMs / 1000)) s." }
        Start-Sleep -Milliseconds 500
    }
}

# --- the resident's message boxes ---

function Wait-ProductDialog($Driver, [string]$Step) {
    Wait-ProductStep "$Step`: the mdcap message box" 5000 {
        @([LiveBatchInput]::Windows('#32770', [uint32]$Driver.Process.Id)) | Select-Object -First 1
    }
}

# Click a message box button by its control id (6 Yes, 7 No, 2 Cancel) and wait for the box.
function Invoke-ProductDialogButton($Driver, $Dialog, [int]$ControlId, [string]$Step) {
    $button = [LiveBatchInput]::DialogControl($Dialog, $ControlId)
    if ($button -eq [IntPtr]::Zero) { throw "$Step`: the message box has no button $ControlId." }
    $rect = [LiveBatchInput]::WindowRect($button)
    $at = Get-ProductRectCenter $rect.Left $rect.Top $rect.Right $rect.Bottom
    Send-ProductClick $at.X $at.Y "$Step`: click on the message box button"
    [void](Wait-ProductStep "$Step`: the message box closing" 5000 { ![LiveBatchInput]::Exists($Dialog) })
}

# --- the picker ---

function Wait-ProductPicker($Driver, [int]$Standby, [string]$Step) {
    [void](Wait-ProductStep "$Step`: the picker overlay" 15000 {
        @([LiveBatchInput]::Windows('mdcap frozen display', [uint32]$Standby)).Count
    })
    Start-Sleep -Milliseconds 400
}

# A window to pick in the picker: a Notepad the batch starts and later closes by its handle.
function Start-ProductHelperWindow($Driver) {
    $notepad = Join-Path $env:SystemRoot 'System32\notepad.exe'
    $helper = Start-Process -FilePath $notepad -PassThru
    $Driver.Helper = $helper
    Wait-ProductStep 'the helper window' 15000 {
        $helper.Refresh()
        if ($helper.MainWindowHandle -ne [IntPtr]::Zero) { $helper.MainWindowHandle }
    }
}

function Stop-ProductHelperWindow($Driver) {
    if ($Driver.Helper -and !$Driver.Helper.HasExited) {
        try { $Driver.Helper.Kill() } catch { Write-Warning "The helper window could not be closed. $($_.Exception.Message)" }
    }
    $Driver.Helper = $null
}

# Choose the target in the open picker and accept it.
function Select-ProductTarget($Driver, [string]$Target, [string]$Step) {
    $virtual = [LiveBatchInput]::VirtualScreen()
    $primary = [LiveBatchInput]::PrimaryScreen()
    switch ($Target) {
        'region' {
            $region = Get-ProductRegion $primary
            Send-ProductInputs (Get-ProductDragInputs $region.From $region.To $virtual) "$Step`: region drag"
        }
        'window' {
            $rect = [LiveBatchInput]::WindowRect($Driver.HelperWindow)
            $at = Get-ProductRectCenter $rect.Left $rect.Top $rect.Right $rect.Bottom
            Send-ProductClick $at.X $at.Y "$Step`: click on the helper window"
        }
        'display' {
            Send-ProductInputs @((Get-ProductMoveStep ([int]($primary[0] / 2)) ([int]($primary[1] / 2)) $virtual)) "$Step`: pointer to the primary display"
            Start-Sleep -Milliseconds 200
            Send-ProductKey 'F' "$Step`: F for the display"
        }
        'last' { }
        default { throw "Unknown target '$Target'." }
    }
    Start-Sleep -Milliseconds 400
    Send-ProductKey 'Enter' "$Step`: Enter to accept"
}

# --- the recorder and its bar ---

function Wait-ProductRecorder($Driver, [string]$Step, [int]$TimeoutMs = 30000) {
    Wait-ProductStep "$Step`: the recorder process" $TimeoutMs {
        @(Get-ProductRecorders $Driver.SessionId $Driver.App $Driver.Library) | Select-Object -First 1
    } 250
}

# The recording bar (or display pill) of this recorder once it offers Stop.
function Wait-ProductBar($Driver, [int]$RecorderId, [string]$Step, [int]$TimeoutMs = 30000) {
    Wait-ProductStep "$Step`: the recording controls" $TimeoutMs {
        @([LiveBatchInput]::Windows('mdcap record-bar', [uint32]$RecorderId) |
            Where-Object { [LiveBatchInput]::Property($_, 'mdcap.control.stop') -gt 0 }) | Select-Object -First 1
    } 200
}

function Invoke-ProductBarControl($Bar, [string]$Control, [string]$Step) {
    $point = ConvertFrom-ProductControlPoint ([LiveBatchInput]::Property($Bar, "mdcap.control.$Control"))
    if (!$point) { throw "$Step`: the recording controls do not offer '$Control' (title: $([LiveBatchInput]::Title($Bar)))." }
    $screen = [LiveBatchInput]::ToScreen($Bar, $point.X, $point.Y)
    # The controls ignore a press right after their layout changed.
    Start-Sleep -Milliseconds 700
    Send-ProductClick $screen.X $screen.Y "$Step`: click on the bar's $Control"
}

function Wait-ProductBarTitle($Bar, [string]$Word, [string]$Step) {
    [void](Wait-ProductStep "$Step`: the controls offering $Word" 10000 { [LiveBatchInput]::Title($Bar) -match "\b$Word\b" })
}

# --- one take ---

# Start a take by the case's route and target; returns the recorder and its bar.
function Start-ProductTake($Driver, $Case, [int]$Standby, [string]$Step) {
    if ($Case.Route -eq 'menu') { Invoke-ProductMenuRecord $Driver "$Step start" }
    else { Send-ProductKey $Driver.Keys[$Case.Mode].Text "$Step`: the $($Case.Mode) hotkey" }
    Wait-ProductPicker $Driver $Standby $Step
    Select-ProductTarget $Driver $Case.Target $Step
    $recorder = Wait-ProductRecorder $Driver $Step
    $bar = Wait-ProductBar $Driver $recorder.ProcessId $Step
    [pscustomobject]@{ Recorder = $recorder; Bar = $bar }
}

function Stop-ProductTake($Driver, $Case, $Take, [string]$Step) {
    switch ($Case.Stop) {
        'bar' { Invoke-ProductBarControl $Take.Bar 'stop' "$Step stop" }
        'key' { Send-ProductKey $Driver.Keys[$Case.Mode].Text "$Step`: the hotkey again to stop" }
        'menu' { Invoke-ProductMenu $Driver $script:ProductMenu.Stop 'Stop recording' "$Step stop" }
        default { throw "Unknown stop '$($Case.Stop)'." }
    }
}

# Wait until the journal holds $Count new finished recordings with their Videos copy.
function Wait-ProductFinished([string]$Journal, [string[]]$Before, [int]$Count, [string]$Step, [int]$TimeoutMs = 120000) {
    [void](Wait-ProductStep "$Step`: $Count finished recording(s) with a Videos copy" $TimeoutMs {
        $rows = @(Get-ProductRecordJournal $Journal)
        $created = @($rows | Where-Object { $_[0] -eq 'created' -and $_[3] -eq 'recording' -and $_[1] -notin $Before } | ForEach-Object { $_[1] })
        $done = @($created | Where-Object {
            $id = $_
            @($rows | Where-Object { $_[1] -eq $id -and $_[0] -eq 'finished' }).Count -and
                @($rows | Where-Object { $_[1] -eq $id -and $_[0] -eq 'exported' }).Count
        })
        $done.Count -ge $Count
    } 500)
}

# --- the cases ---

function Invoke-ProductScreenshot($Driver, $Case, [int]$Standby) {
    $skip = @(Get-Content -LiteralPath $Driver.Log).Count
    if ($Driver.Keys.ContainsKey('select')) { Send-ProductKey $Driver.Keys['select'].Text "$($Case.Name): the select hotkey" }
    else { Invoke-ProductMenu $Driver $script:ProductMenu.CaptureRegion 'Capture region' $Case.Name }
    Wait-ProductPicker $Driver $Standby $Case.Name
    $region = Get-ProductRegion ([LiveBatchInput]::PrimaryScreen())
    Send-ProductInputs (Get-ProductDragInputs $region.From $region.To ([LiveBatchInput]::VirtualScreen())) "$($Case.Name): region drag"
    Start-Sleep -Milliseconds 400
    Send-ProductKey 'Enter' "$($Case.Name): Enter"
    $done = Wait-ProductLog $Driver $skip 'capture done: id=\d{20}-[a-f0-9]{16} outcome=(?!cancelled|discarded)' "$($Case.Name): a finished screenshot" 20000
    @(Get-ProductLogTail $Driver $skip) -match 'pixels_ms|visible' |
        Set-Content -LiteralPath (Join-Path $itemPath "$($Case.Name)-timing.txt") -Encoding UTF8
    $done
}

function Invoke-ProductTakeCase($Driver, $Case, [int]$Standby, [string]$Journal, [string[]]$Before) {
    $standby = $Standby
    for ($take = 1; $take -le $Case.Count; $take++) {
        $step = if ($Case.Count -gt 1) { "$($Case.Name) take $take" } else { $Case.Name }
        if ($Case.Target -eq 'window') { $Driver.HelperWindow = Start-ProductHelperWindow $Driver }
        try {
            $running = Start-ProductTake $Driver $Case $standby $step
            Start-Sleep -Seconds 3
            if ($Case.PSObject.Properties['Pause'] -and $Case.Pause) {
                Wait-ProductBarTitle $running.Bar 'Pause' $step
                Invoke-ProductBarControl $running.Bar 'pause' "$step pause"
                Wait-ProductBarTitle $running.Bar 'Resume' $step
                Invoke-ProductBarControl $running.Bar 'pause' "$step resume"
                Wait-ProductBarTitle $running.Bar 'Pause' $step
                Start-Sleep -Seconds 1
            }
            Stop-ProductTake $Driver $Case $running $step
        } finally { Stop-ProductHelperWindow $Driver }
        # The next take of a back-to-back case starts as soon as a helper is ready again,
        # without waiting for the first take's copy or editor.
        $standby = Wait-ProductStandby $Driver "$($Case.Name)-take$take" $standby 60000
    }
    Wait-ProductFinished $Journal $Before $Case.Count $Case.Name
}

function Invoke-ProductCancelCase($Driver, $Case, [int]$Standby) {
    $skip = @(Get-Content -LiteralPath $Driver.Log).Count
    Invoke-ProductMenuRecord $Driver $Case.Name
    Wait-ProductPicker $Driver $Standby $Case.Name
    Send-ProductKey 'Escape' "$($Case.Name): Escape in the picker"
    [void](Wait-ProductLog $Driver $skip 'capture done: id=- outcome=cancelled' "$($Case.Name): Done(Cancelled)" 15000)
}

function Invoke-ProductQuickCancelCase($Driver, $Case) {
    $skip = @(Get-Content -LiteralPath $Driver.Log).Count
    $key = Get-ProductKeyInputs $Driver.Keys['record']
    Send-ProductInputs (@($key) + @(New-ProductStep 'wait' @{ Ms = 150 }) + @($key)) "$($Case.Name): two Record presses"
    [void](Wait-ProductLog $Driver $skip 'capture done: id=- outcome=cancelled' "$($Case.Name): the picker closing as if Escape was pressed" 15000)
    # A false "could not stop" notice came twelve seconds after the press.
    Start-Sleep -Seconds 14
}

function Invoke-ProductNestedCase($Driver, $Case, [int]$Standby, [string]$Journal, [string[]]$Before) {
    $running = Start-ProductTake $Driver $Case $Standby $Case.Name
    Start-Sleep -Seconds 3
    $menu = Open-ProductMenu $Driver $Case.Name
    $keys = Find-ProductMenuItem $menu.Items $script:ProductMenu.TakeWindowsKeys
    if (!$keys) { $keys = Find-ProductMenuItem $menu.Items $script:ProductMenu.GiveWindowsKeysBack }
    if (!$keys) { Close-ProductMenu $Driver $Case.Name; throw "$($Case.Name): the tray menu has no Windows keys item." }
    $at = Get-ProductRectCenter $keys.Left $keys.Top $keys.Right $keys.Bottom
    Send-ProductClick $at.X $at.Y "$($Case.Name): click on the Windows keys item"
    $dialog = Wait-ProductDialog $Driver $Case.Name
    try {
        Invoke-ProductBarControl $running.Bar 'stop' "$($Case.Name) stop with the message box open"
        Wait-ProductFinished $Journal $Before 1 $Case.Name
        $id = @(Get-ProductRecordJournal $Journal | Where-Object { $_[0] -eq 'created' -and $_[3] -eq 'recording' -and $_[1] -notin $Before })[-1][1]
        # The automatic editor opens while the box is still up: the resident's service step
        # keeps running inside the box's message loop.
        [void](Wait-ProductMainWindowSelection $Driver.SessionId $Driver.App $Driver.Library $id 30000)
        if (![LiveBatchInput]::Exists($dialog)) { throw "$($Case.Name): the message box closed by itself before the editor opened." }
    } finally {
        if ([LiveBatchInput]::Exists($dialog)) { Invoke-ProductDialogButton $Driver $dialog 2 "$($Case.Name) Cancel" }
    }
}

function Invoke-ProductOpenCase($Driver, $Case) {
    Invoke-ProductMenu $Driver $script:ProductMenu.Open 'Open mdcap' $Case.Name
    [void](Wait-ProductStep "$($Case.Name): one main window of the library" 20000 {
        @(Get-ProductMainWindows $Driver.SessionId $Driver.App $Driver.Library).Count -eq 1
    } 500)
    Start-Sleep -Seconds 2
    if (@(Get-ProductMainWindows $Driver.SessionId $Driver.App $Driver.Library).Count -ne 1) {
        throw "$($Case.Name): Open mdcap did not leave exactly one main window."
    }
}

function Test-ProductMenuHas($Driver, [int]$Id, [string]$Step) {
    $menu = Open-ProductMenu $Driver $Step
    try { [bool](Find-ProductMenuItem $menu.Items $Id) } finally { Close-ProductMenu $Driver $Step }
}

function Invoke-ProductEndCase($Driver, $Case, [int]$Standby, [string]$Journal, [string[]]$Before) {
    $name = $Case.Name
    $skip = @(Get-Content -LiteralPath $Driver.Log).Count
    $running = Start-ProductTake $Driver $Case $Standby $name
    Start-Sleep -Seconds 4
    $recorder = [uint32]$running.Recorder.ProcessId
    $created = [LiveBatchInput]::Created($recorder)
    [LiveBatchInput]::Suspend($recorder, $created)
    $Driver.Suspended = [pscustomobject]@{ ProcessId = $recorder; Created = $created }
    if (Test-ProductMenuHas $Driver $script:ProductMenu.End "$name before the notice") {
        throw "$name`: End recording was offered before any Stop went unanswered."
    }
    Send-ProductKey $Driver.Keys['record'].Text "$name`: the Record hotkey to stop the suspended recorder"
    [void](Wait-ProductLog $Driver $skip 'recording: The recorder is not responding' "$name`: the not-responding notice" 90000)

    Invoke-ProductMenu $Driver $script:ProductMenu.End 'End recording' "$name first"
    Invoke-ProductDialogButton $Driver (Wait-ProductDialog $Driver "$name first") 7 "$name No"
    Start-Sleep -Seconds 2
    if (!(Get-Process -Id $recorder -ErrorAction SilentlyContinue) -or
        (@(Get-ProductLogTail $Driver $skip) -match 'record: ended recorder').Count) {
        throw "$name`: answering No ended the recorder."
    }

    Invoke-ProductMenu $Driver $script:ProductMenu.End 'End recording' "$name second"
    Invoke-ProductDialogButton $Driver (Wait-ProductDialog $Driver "$name second") 6 "$name Yes"
    [void](Wait-ProductStep "$name`: the recorder process ending" 15000 { !(Get-Process -Id $recorder -ErrorAction SilentlyContinue) } 250)
    $Driver.Suspended = $null
    [void](Wait-ProductLog $Driver $skip 'recording recovery: started pid \d+$' "$name`: recovery starting" 20000)
    $problems = @(Test-ProductEndRecording (Get-ProductLogTail $Driver $skip) $recorder)
    if ($problems.Count) { throw "$name`: $($problems -join '; ')." }

    # Recovery offers the clip: the tray menu gains the recovered-recordings submenu, and
    # the take's clip decodes.
    [void](Wait-ProductStep "$name`: the recovered recording offered in the tray menu" 90000 {
        $menu = Open-ProductMenu $Driver "$name recovered"
        try { @($menu.Items | Where-Object { $_.Submenu -and $_.Text -eq 'Open recovered recording' }).Count }
        finally { Close-ProductMenu $Driver "$name recovered" }
    } 3000)
    $ids = @(Get-ProductRecordJournal $Journal | Where-Object { $_[0] -eq 'created' -and $_[3] -eq 'recording' -and $_[1] -notin $Before } | ForEach-Object { $_[1] })
    if ($ids.Count -ne 1) { throw "$name`: expected one reserved recording, found $($ids.Count)." }
    $clip = @(Get-ChildItem -LiteralPath $Driver.Library -Recurse -Filter 'clip.mp4' -File | Where-Object { $_.Directory.Name -match "^\d{6}-$($ids[0])$" })
    if ($clip.Count -ne 1) { throw "$name`: the recovered take $($ids[0]) has no clip." }
    Invoke-BatchCommand (Get-BatchTool 'ffmpeg') @('-nostdin', '-v', 'error', '-xerror', '-i', $clip[0].FullName, '-map', '0:v:0', '-f', 'null', '-')
    "$name $($ids[0]) $($clip[0].FullName) recovered after End recording" |
        Add-Content -LiteralPath (Join-Path $itemPath 'verified-clips.txt') -Encoding UTF8
}

# --- cleanup without an operator ---

function Get-ProductProcessCreated([uint32]$ProcessId) { [LiveBatchInput]::Created($ProcessId) }
function Stop-ProductProcess([uint32]$ProcessId, [long]$Created) { [LiveBatchInput]::Terminate($ProcessId, $Created) }
function Resume-ProductProcess([uint32]$ProcessId, [long]$Created) { [LiveBatchInput]::Resume($ProcessId, $Created) }

# Leave no resident, picker or recorder of this run behind, without asking anyone.
#
# 1. A recorder the run suspended is resumed.
# 2. The resident is asked to quit, repeatedly, for as long as an idle recorder needs to
#    leave by itself (it does after a minute).
# 3. A recorder that is still there is recording or stuck: it is ended, by the process id
#    and creation time it was identified with (executable, arguments, library and session
#    were already checked by Get-ProductRecorders). Its take is recovered at the next start.
# 4. A resident that still will not quit is ended through the handle the run started it with.
function Stop-ProductRecordUnattended($Process, [int]$SessionId, [string]$Resident, [string]$App, [string]$Library, $Suspended, [int]$IdleWaitMs = 75000, [int]$PollMs = 5000) {
    if ($Suspended) {
        try { Resume-ProductProcess $Suspended.ProcessId $Suspended.Created }
        catch { Write-Warning "Could not resume recorder $($Suspended.ProcessId). $($_.Exception.Message)" }
    }
    $quit = {
        if (!$Process.HasExited) {
            try {
                Invoke-BatchCommand $Resident @('--quit')
                [void]$Process.WaitForExit(5000)
            } catch { if (!$Process.HasExited) { Write-Warning $_.Exception.Message } }
        }
    }
    # A fixed number of tries, so the wait is bounded whatever the clock does.
    $polls = [int][Math]::Min(1000, [Math]::Ceiling($IdleWaitMs / [double][Math]::Max(1, $PollMs)))
    for ($poll = 0; ; $poll++) {
        & $quit
        $recorders = @(Get-ProductRecorders $SessionId $App $Library)
        if ($Process.HasExited -and !$recorders.Count) { return }
        if ($poll -ge $polls) { break }
        Start-Sleep -Milliseconds $PollMs
    }
    foreach ($recorder in @(Get-ProductRecorders $SessionId $App $Library)) {
        $id = [uint32]$recorder.ProcessId
        Write-Warning "Ending recorder PID $id left by the product route; its take is recovered at the next start."
        Stop-ProductProcess $id (Get-ProductProcessCreated $id)
    }
    for ($try = 0; $try -lt 6 -and !$Process.HasExited; $try++) {
        & $quit
        if (!$Process.HasExited) { Start-Sleep -Milliseconds $PollMs }
    }
    if (!$Process.HasExited) {
        Write-Warning "Ending resident PID $($Process.Id): it did not quit."
        $Process.Kill()
        [void]$Process.WaitForExit(5000)
    }
    $left = @(Get-ProductRecorders $SessionId $App $Library)
    if (!$Process.HasExited -or $left.Count) {
        throw "Could not verify shutdown of resident PID $($Process.Id) and its default recorder."
    }
}
