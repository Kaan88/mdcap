# Unattended driving of the product recording route: synthetic keys and pointer, the tray menu,
# the picker, the recording bar and the resident's message boxes.
#
# The first half is pure: it plans cases and builds input sequences, menu lookups and geometry
# from values, and is covered by scripts/live-batch-unit.ps1 without a desktop. The second half
# sends input and reads windows through [LiveBatchInput]; every wait in it is bounded and
# fails with the name of the step that did not happen.
#
# Nothing is clicked or typed blind. Every pointer press carries what it expects under the
# pointer (process, and window or class where known) and every plain key carries who must
# receive it. [LiveBatchInput] checks that in the same call that sends, so a window that
# moved, closed or was covered in the meantime gets nothing. Hotkey chords need no such
# check: Windows delivers them to whoever registered them. Whatever a sequence pressed is
# released in a finally, and so is any modifier still down.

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
    # X and Y are SendInput's normalised coordinates; SX and SY the same point in screen pixels.
    $step = [ordered]@{ Kind = $Kind; Vk = 0; Up = $false; X = 0; Y = 0; Button = 0; Ms = 0; SX = 0; SY = 0; Expect = $null }
    foreach ($name in $Values.Keys) { $step[$name] = $Values[$name] }
    [pscustomobject]$step
}

# The input sequence of one key chord: modifiers down in order, the key down and up, modifiers
# up in reverse. Nothing is sent here. With $Expect the key itself is a guarded press
# ('keydown'): it is sent only if the expected process would receive it. Without it the chord
# is a hotkey, which Windows routes to its registrant whatever is in the foreground.
function Get-ProductKeyInputs($Key, [int]$HoldMs = 40, $Expect = $null) {
    $steps = @()
    foreach ($vk in $Key.Modifiers) { $steps += New-ProductStep 'key' @{ Vk = $vk } }
    if ($Expect) { $steps += New-ProductStep 'keydown' @{ Vk = $Key.Key; Expect = $Expect } }
    else { $steps += New-ProductStep 'key' @{ Vk = $Key.Key } }
    $steps += New-ProductStep 'wait' @{ Ms = $HoldMs }
    $steps += New-ProductStep 'key' @{ Vk = $Key.Key; Up = $true }
    for ($i = $Key.Modifiers.Count - 1; $i -ge 0; $i--) {
        $steps += New-ProductStep 'key' @{ Vk = $Key.Modifiers[$i]; Up = $true }
    }
    $steps
}

# What must be released after the first $Sent steps of a sequence ran: every key and button
# they pressed and did not release, newest first, then every modifier in $Held (the ones the
# system still reports down). Used in a finally after every sequence, so an exception between
# a press and its release cannot leave Win, Ctrl, Alt, Shift or a button down.
function Get-ProductReleaseInputs($Steps, [int]$Sent, [int[]]$Held = @()) {
    $down = [Collections.Generic.List[string]]::new()
    $all = @($Steps)
    for ($i = 0; $i -lt $Sent -and $i -lt $all.Count; $i++) {
        $one = $all[$i]
        $name = switch ($one.Kind) {
            'key' { "k$($one.Vk)" }
            'keydown' { "k$($one.Vk)" }
            'press' { "b$($one.Button)" }
            'button' { "b$($one.Button)" }
            default { $null }
        }
        if (!$name) { continue }
        if ($one.Kind -in 'keydown', 'press' -or !$one.Up) { if (!$down.Contains($name)) { $down.Add($name) } }
        else { [void]$down.Remove($name) }
    }
    $release = @()
    for ($i = $down.Count - 1; $i -ge 0; $i--) {
        $number = [int]$down[$i].Substring(1)
        if ($down[$i][0] -eq 'k') { $release += New-ProductStep 'key' @{ Vk = $number; Up = $true } }
        else { $release += New-ProductStep 'button' @{ Button = $number; Up = $true } }
    }
    foreach ($vk in @($Held | Where-Object { $_ })) {
        if (!$down.Contains("k$vk")) { $release += New-ProductStep 'key' @{ Vk = $vk; Up = $true } }
    }
    $release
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

# The key table an unattended run writes when the profile has none (journalled, and removed
# afterwards if unchanged). Each mode gets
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

# A value as settings.txt holds it: printable ASCII as it is, everything else and '%' as %XX.
function ConvertTo-ProductSettingsValue([byte[]]$Bytes) {
    -join ($Bytes | ForEach-Object {
        if ($_ -ge 0x20 -and $_ -le 0x7e -and $_ -ne 0x25) { [char]$_ } else { '%{0:X2}' -f $_ }
    })
}

# The three settings that let mdcap act outside its library, as the product route needs them.
# mdcap does nothing outside the library without an explicit record for each, so the route
# states them: the Videos copy it checks is on, and the resident changes nothing in Windows
# on a computer that is not its own (no key takeover, no Run entry).
$script:ProductSettingsRecords = @('folder_copy=all', 'windows_key_takeover=false', 'start_with_windows=false')

# The settings file the route writes when the profile has none. A settings file takes the
# place of keys.txt, so the key table (the profile's, or the one the route wrote) goes in it.
function Get-ProductSettingsSeed([byte[]]$KeyBytes) {
    $lines = @('version=1') + $script:ProductSettingsRecords
    if ($KeyBytes -and $KeyBytes.Length) { $lines += 'keys=' + (ConvertTo-ProductSettingsValue $KeyBytes) }
    [Text.Encoding]::UTF8.GetBytes(($lines -join "`n") + "`n")
}

# What an existing settings file lacks for the route, as the records to add; empty when it is fit.
function Get-ProductSettingsGaps([string]$Text) {
    $lines = @($Text -split "\r?\n")
    @($script:ProductSettingsRecords | Where-Object { $_ -cnotin $lines })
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
    New-ProductStep 'move' @{ X = $at.X; Y = $at.Y; SX = $X; SY = $Y }
}

# A click: check, move, settle, press, release. Button 0 is left, 1 is right. The check
# before the move keeps the pointer where it is when the target is not there; the press is
# checked again at the moment it is sent.
function Get-ProductClickInputs([int]$X, [int]$Y, [int[]]$Virtual, [int]$Button = 0, $Expect) {
    if (!$Expect) { throw 'A click needs the window it expects under the pointer.' }
    $at = @{ SX = $X; SY = $Y; Expect = $Expect }
    @(
        (New-ProductStep 'check' $at)
        (Get-ProductMoveStep $X $Y $Virtual)
        (New-ProductStep 'wait' @{ Ms = 120 })
        (New-ProductStep 'press' ($at + @{ Button = $Button }))
        (New-ProductStep 'wait' @{ Ms = 60 })
        (New-ProductStep 'button' @{ Button = $Button; Up = $true })
    )
}

# A left drag from one point to another through intermediate points, so the picker sees
# movement between press and release. The press is guarded like a click's.
function Get-ProductDragInputs([int[]]$From, [int[]]$To, [int[]]$Virtual, [int]$Moves = 6, $Expect) {
    if ($Moves -lt 1) { throw 'A drag needs at least one move.' }
    if (!$Expect) { throw 'A drag needs the window it expects under the pointer.' }
    $at = @{ SX = $From[0]; SY = $From[1]; Expect = $Expect }
    $steps = @(
        (New-ProductStep 'check' $at)
        (Get-ProductMoveStep $From[0] $From[1] $Virtual)
        (New-ProductStep 'wait' @{ Ms = 150 })
        (New-ProductStep 'press' ($at + @{ Button = 0 }))
    )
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

# The window a helper child shows for the window-target take: its script, and the handle it
# reports on its first output line.
function Get-ProductHelperScript([string]$Title) {
    if ($Title -notmatch '^[A-Za-z0-9 -]+$') { throw "Not a helper window title: '$Title'." }
    @(
        'Add-Type -AssemblyName System.Windows.Forms'
        'Add-Type -AssemblyName System.Drawing'
        '$form = New-Object Windows.Forms.Form'
        "`$form.Text = '$Title'"
        "`$form.StartPosition = 'Manual'"
        '$form.Location = New-Object Drawing.Point(160, 120)'
        '$form.Size = New-Object Drawing.Size(720, 480)'
        "`$form.Add_Shown({ [Console]::Out.WriteLine('window=' + `$form.Handle.ToInt64()); [Console]::Out.Flush() })"
        '[Windows.Forms.Application]::Run($form)'
    ) -join "`n"
}

function ConvertFrom-ProductHelperReport([string]$Line) {
    if ($Line -notmatch '^window=([1-9]\d{0,18})$') { throw "The helper window child reported '$Line', not a window handle." }
    [IntPtr][long]$Matches[1]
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
            Steps = 'Start a take. Open the tray menu, choose the Windows screenshot keys item and leave its message box open. Stop with the bar. The editor must wait while the box is open. Answer Cancel; the editor then opens.'
            Drive = 'Hotkey take; tray menu, click the Windows keys item; with its message box open click the bar Stop; the take finishes, the resident logs that the editor waits for the box and no window shows the take; click Cancel; the editor shows the take.' }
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

function Invoke-ProductInputStep($One) {
    switch ($One.Kind) {
        'key' { [LiveBatchInput]::Key($One.Vk, $One.Up) }
        'keydown' { [LiveBatchInput]::KeyDown($One.Vk, $One.Expect) }
        'move' {
            $before = [LiveBatchDesktop]::Cursor()
            [LiveBatchInput]::Move($One.X, $One.Y)
            $after = [LiveBatchDesktop]::Cursor()
            if (($after.X -ne $before.X -or $after.Y -ne $before.Y) -and
                $after.X -eq $One.SX -and $after.Y -eq $One.SY) {
                $state = Get-Variable -Name journalState -ValueOnly -ErrorAction SilentlyContinue
                if ($state) {
                    $prior = $state.CursorMove
                    $origin = if ($prior -and $before.X -eq $prior.LastX -and $before.Y -eq $prior.LastY) { $prior } else { $before }
                    $state.CursorMove = [pscustomobject]@{ X = $origin.X; Y = $origin.Y; LastX = $after.X; LastY = $after.Y }
                    Write-BatchJournal $run $state
                }
            }
        }
        'check' { [LiveBatchInput]::Check($One.SX, $One.SY, $One.Expect) }
        'press' { [LiveBatchInput]::Press($One.Button, $One.SX, $One.SY, $One.Expect) }
        'button' {
            if (!$One.Up) { throw 'A button goes down only through a guarded press.' }
            [LiveBatchInput]::Button($One.Button, $true)
        }
        'wait' { Start-Sleep -Milliseconds $One.Ms }
        default { throw "Unknown input step '$($One.Kind)'." }
    }
}

function Get-ProductHeldModifiers { @([LiveBatchInput]::HeldModifiers()) }

# Run a sequence. Whatever happens, everything it pressed is released, and then any modifier
# the system still reports down.
function Send-ProductInputs($Steps, [string]$Step) {
    $stepsDone = 0
    $failure = $null
    try {
        foreach ($one in @($Steps)) {
            Invoke-ProductInputStep $one
            $stepsDone++
        }
    } catch {
        $failure = if ($_.Exception.InnerException) { $_.Exception.InnerException.Message } else { $_.Exception.Message }
    } finally {
        foreach ($up in @(Get-ProductReleaseInputs $Steps $stepsDone)) {
            try { Invoke-ProductInputStep $up } catch { Write-Warning "$Step`: a release could not be sent. $($_.Exception.Message)" }
        }
        foreach ($up in @(Get-ProductReleaseInputs @() 0 (Get-ProductHeldModifiers))) {
            try { Invoke-ProductInputStep $up } catch { Write-Warning "$Step`: a modifier could not be released. $($_.Exception.Message)" }
        }
    }
    if ($failure) { throw "$Step could not be sent. $failure" }
}

# What a step expects to find: see [LiveBatchInput+Expect].
function New-ProductExpect([string]$What, [uint32]$ProcessId, $Root = [IntPtr]::Zero, [string]$RootClass, [switch]$Hotkey) {
    if (!$ProcessId) { throw "No process is known for $What." }
    $expect = New-Object 'LiveBatchInput+Expect'
    $expect.What = $What
    $expect.ProcessId = $ProcessId
    $expect.Root = [IntPtr]$Root
    $expect.RootClass = if ($RootClass) { $RootClass } else { $null }
    $expect.Hotkey = [bool]$Hotkey
    $expect
}

# A hotkey chord. Windows delivers it to the thread that registered it.
function Send-ProductHotkey([string]$KeyText, [string]$Step) {
    Send-ProductInputs (Get-ProductKeyInputs (ConvertFrom-ProductKeyText $KeyText)) $Step
}

# A plain key, sent only if $Expect's process would receive it.
function Send-ProductKey([string]$KeyText, [string]$Step, $Expect) {
    if (!$Expect) { throw "$Step`: a plain key needs the process that must receive it." }
    Send-ProductInputs (Get-ProductKeyInputs (ConvertFrom-ProductKeyText $KeyText) 40 $Expect) $Step
}

function Send-ProductClick([int]$X, [int]$Y, [string]$Step, $Expect, [int]$Button = 0) {
    Send-ProductInputs (Get-ProductClickInputs $X $Y ([LiveBatchInput]::VirtualScreen()) $Button $Expect) $Step
}

# The picker never takes the foreground: its keys are hotkeys it registers while it shows.
function Get-ProductPickerKeyExpect([int]$Standby) {
    New-ProductExpect 'the picker' ([uint32]$Standby) ([IntPtr]::Zero) 'mdcap frozen display' -Hotkey
}
function Get-ProductPickerPointExpect([int]$Standby) {
    New-ProductExpect 'the picker overlay' ([uint32]$Standby) ([IntPtr]::Zero) 'mdcap *'
}

# Remember a process of this run by id and creation time, read now, when it is first seen.
# Cleanup and a later -Restore end leftovers only by that identity.
function Register-ProductProcess($Driver, [string]$Role, [uint32]$ProcessId) {
    $name = "$Role $ProcessId"
    if (!$Driver.Known.ContainsKey($name)) {
        $created = [long](Get-ProductProcessCreated $ProcessId)
        $Driver.Known[$name] = [pscustomobject]@{ Role = $Role; ProcessId = $ProcessId; Created = $created }
        if ($Driver.Profile) {
            Add-ProductJournalProcess $Driver.Profile $Role $ProcessId $created
            Save-ProductJournal $Driver.Profile
        }
    }
    $Driver.Known[$name]
}

# The driver's view of one run: the resident, its files and the keys it holds.
function New-ProductDriver($Process, [string]$Resident, [string]$App, [string]$Library, [string]$ResidentLog, [int]$SessionId) {
    $window = @([LiveBatchInput]::WindowsTitled('mdcap-resident', 'mdcap resident') |
        Where-Object { [LiveBatchInput]::WindowProcess($_) -eq $Process.Id })
    if ($window.Count -ne 1) { throw "Expected one resident window for PID $($Process.Id); found $($window.Count)." }
    [pscustomobject]@{
        Process = $Process; Resident = $Resident; App = $App; Library = $Library; Log = $ResidentLog
        SessionId = $SessionId; Window = $window[0]; Keys = @{}; MenuRoute = ''; Suspended = $null; Helper = $null
        HelperWindow = [IntPtr]::Zero; Known = @{}; Profile = $null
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

# The second start of mdcap.exe that asks the running resident for its menu.
function Start-ProductResidentCopy([string]$Resident) { Start-Process -FilePath $Resident -PassThru }

# Ask the resident for its menu the way a second start does. Only while the resident this run
# started is alive: without it the second start would become a resident of its own. A copy
# that does not hand over and exit is remembered, so cleanup ends it.
function Invoke-ProductSecondStart($Driver, [string]$Step) {
    if ($Driver.Process.HasExited) { throw "$Step`: the resident (PID $($Driver.Process.Id)) is no longer running; a second start would become a new resident." }
    $copy = Start-ProductResidentCopy $Driver.Resident
    $handed = $copy.WaitForExit(10000)
    if (!$handed -or $Driver.Process.HasExited) {
        if (!$handed) {
            try { [void](Register-ProductProcess $Driver 'resident-copy' ([uint32]$copy.Id)) }
            catch { Write-Warning "The second start (PID $($copy.Id)) could not be identified. $($_.Exception.Message)" }
        }
        throw "$Step`: the second start of mdcap.exe did not hand the menu request to the resident (PID $($Driver.Process.Id))."
    }
}

# Open the tray menu and return its items. The icon is right-clicked where the shell reports
# it, if the taskbar is what is there; when the shell hides the icon (the overflow flyout)
# the menu is asked for the way a second start of mdcap.exe does, which shows the same native
# menu at the pointer.
function Open-ProductMenu($Driver, [string]$Step) {
    if (Get-ProductMenuWindow $Driver) { throw "$Step`: a tray menu is already open." }
    $menu = $null
    $icon = [LiveBatchInput]::TrayIcon($Driver.Window, 1)
    $taskbar = @([LiveBatchInput]::Windows('Shell_TrayWnd', 0)) | Select-Object -First 1
    if ($icon -and $taskbar) {
        $at = Get-ProductRectCenter $icon[0] $icon[1] $icon[2] $icon[3]
        $expect = New-ProductExpect 'the tray icon on the taskbar' ([LiveBatchInput]::WindowProcess($taskbar)) $taskbar 'Shell_TrayWnd'
        try {
            Send-ProductClick $at.X $at.Y "$Step`: right-click on the tray icon" $expect 1
            $menu = Wait-ProductStep 'menu' 3000 { Get-ProductMenuWindow $Driver }
        } catch { $menu = $null }
        if ($menu) { $Driver.MenuRoute = 'tray icon' }
    }
    if (!$menu) {
        $primary = [LiveBatchInput]::PrimaryScreen()
        Send-ProductInputs @((Get-ProductMoveStep ([int]($primary[0] / 2)) ([int]($primary[1] / 2)) ([LiveBatchInput]::VirtualScreen()))) "$Step`: pointer to the display centre"
        Invoke-ProductSecondStart $Driver $Step
        $menu = Wait-ProductStep "$Step`: the tray menu" 5000 { Get-ProductMenuWindow $Driver }
        $Driver.MenuRoute = 'second start'
    }
    Start-Sleep -Milliseconds 250
    [pscustomobject]@{ Window = $menu; Items = @([LiveBatchInput]::MenuItems($menu)) }
}

function Get-ProductMenuExpect($Driver, $MenuWindow, [string]$What) {
    New-ProductExpect $What ([uint32]$Driver.Process.Id) $MenuWindow '#32768'
}

# Close the open tray menu. Escape is typed only if the resident holds the foreground (it
# takes it to show the menu). Otherwise the resident's window is told to leave its menu loop,
# which is a message to that window and not input.
function Close-ProductMenu($Driver, [string]$Step) {
    if (!(Get-ProductMenuWindow $Driver)) { return }
    try {
        Send-ProductKey 'Escape' "$Step`: Escape to close the tray menu" (New-ProductExpect 'the tray menu' ([uint32]$Driver.Process.Id))
    } catch {
        Write-Warning "$($_.Exception.Message) The menu is closed through the resident's window instead."
        [LiveBatchInput]::Post($Driver.Window, 0x001F)
    }
    [void](Wait-ProductStep "$Step`: the tray menu closing" 3000 { !(Get-ProductMenuWindow $Driver) })
}

# Open the menu, click the command and wait for the menu to close.
function Invoke-ProductMenu($Driver, [int]$Id, [string]$What, [string]$Step) {
    $menu = Open-ProductMenu $Driver $Step
    try { $target = Get-ProductMenuTarget $menu.Items $Id $What }
    catch { Close-ProductMenu $Driver $Step; throw "$Step`: $($_.Exception.Message)" }
    Send-ProductClick $target.X $target.Y "$Step`: click on '$What'" (Get-ProductMenuExpect $Driver $menu.Window "the tray menu's '$What'")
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
            Send-ProductClick $at.X $at.Y "$Step`: click on 'Record'" (Get-ProductMenuExpect $Driver $menu.Window "the tray menu's 'Record'")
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
    $expect = New-ProductExpect 'the mdcap message box' ([uint32]$Driver.Process.Id) $Dialog '#32770'
    Send-ProductClick $at.X $at.Y "$Step`: click on the message box button" $expect
    [void](Wait-ProductStep "$Step`: the message box closing" 5000 { ![LiveBatchInput]::Exists($Dialog) })
}

# --- the picker ---

function Wait-ProductPicker($Driver, [int]$Standby, [string]$Step) {
    [void](Wait-ProductStep "$Step`: the picker overlay" 15000 {
        @([LiveBatchInput]::Windows('mdcap frozen display', [uint32]$Standby)).Count
    })
    Start-Sleep -Milliseconds 400
}

# The powershell.exe that shows the helper window, with its output readable.
function Start-ProductHelperChild([string]$Script) {
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($Script))
    $info.Arguments = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand $encoded"
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.CreateNoWindow = $true
    [Diagnostics.Process]::Start($info)
}

# A window to pick in the picker, owned by the batch outright: a child PowerShell the batch
# starts shows a small form with a title no other window has and reports its handle. The
# window is the one with that handle, that title and that child's process id.
function Start-ProductHelperWindow($Driver) {
    $title = 'mdcap batch target ' + [guid]::NewGuid().ToString('N')
    $child = Start-ProductHelperChild (Get-ProductHelperScript $title)
    $Driver.Helper = [pscustomobject]@{ Process = $child; Window = [IntPtr]::Zero; Title = $title }
    [void](Register-ProductProcess $Driver 'helper-window' ([uint32]$child.Id))
    $line = $child.StandardOutput.ReadLineAsync()
    if (!$line.Wait(30000)) { throw 'The helper window child did not report its window within 30 s.' }
    $window = ConvertFrom-ProductHelperReport $line.Result
    if ([LiveBatchInput]::WindowProcess($window) -ne $child.Id -or [LiveBatchInput]::Title($window) -cne $title) {
        throw 'The helper window child reported a window that is not its own.'
    }
    $Driver.Helper.Window = $window
    [void](Wait-ProductStep 'the helper window on screen' 10000 { [LiveBatchInput]::Exists($window) })
    $window
}

# Close the helper window through its handle, then end its child through the process handle.
function Stop-ProductHelperWindow($Driver) {
    $helper = $Driver.Helper
    $Driver.Helper = $null
    $Driver.HelperWindow = [IntPtr]::Zero
    if (!$helper) { return }
    try {
        if (!$helper.Process.HasExited) {
            $window = $helper.Window
            if ($window -ne [IntPtr]::Zero -and [LiveBatchInput]::Exists($window) -and
                [LiveBatchInput]::WindowProcess($window) -eq $helper.Process.Id) {
                [LiveBatchInput]::Post($window, 0x0010)
            }
            if (!$helper.Process.WaitForExit(5000)) {
                $helper.Process.Kill()
                [void]$helper.Process.WaitForExit(5000)
            }
        }
    } catch { Write-Warning "The helper window could not be closed. $($_.Exception.Message)" }
    finally { $helper.Process.Dispose() }
}

# Choose the target in the open picker and accept it. Pointer presses go to the picker's
# overlay of this capture helper; keys go only while that picker holds them.
function Select-ProductTarget($Driver, [string]$Target, [string]$Step, [int]$Standby) {
    $virtual = [LiveBatchInput]::VirtualScreen()
    $primary = [LiveBatchInput]::PrimaryScreen()
    $overlay = Get-ProductPickerPointExpect $Standby
    $keys = Get-ProductPickerKeyExpect $Standby
    switch ($Target) {
        'region' {
            $region = Get-ProductRegion $primary
            Send-ProductInputs (Get-ProductDragInputs $region.From $region.To $virtual 6 $overlay) "$Step`: region drag"
        }
        'window' {
            # The helper window lies under the frozen overlay: the click is the overlay's.
            $rect = [LiveBatchInput]::WindowRect($Driver.HelperWindow)
            $at = Get-ProductRectCenter $rect.Left $rect.Top $rect.Right $rect.Bottom
            Send-ProductClick $at.X $at.Y "$Step`: click on the helper window" $overlay
        }
        'display' {
            Send-ProductInputs @((Get-ProductMoveStep ([int]($primary[0] / 2)) ([int]($primary[1] / 2)) $virtual)) "$Step`: pointer to the primary display"
            Start-Sleep -Milliseconds 200
            Send-ProductKey 'F' "$Step`: F for the display" $keys
        }
        'last' { }
        default { throw "Unknown target '$Target'." }
    }
    Start-Sleep -Milliseconds 400
    Send-ProductKey 'Enter' "$Step`: Enter to accept" $keys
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

# A whole display's bar rests as a small pill a few seconds into the take and offers nothing
# until the pointer is on it. (20, 10) is inside the pill at every scale.
function Open-ProductBar($Bar, [string]$Step) {
    if ([LiveBatchInput]::Property($Bar, 'mdcap.control.stop') -gt 0) { return }
    if ([LiveBatchInput]::Property($Bar, 'mdcap.control.keep') -gt 0) { return }
    $virtual = [LiveBatchInput]::VirtualScreen()
    $pill = [LiveBatchInput]::ToScreen($Bar, 20, 10)
    Send-ProductInputs @((Get-ProductMoveStep $pill.X $pill.Y $virtual)) "$Step`: pointer to the resting pill"
    [void](Wait-ProductStep "$Step`: the pill to open" 5000 { [LiveBatchInput]::Property($Bar, 'mdcap.control.stop') -gt 0 })
}

function Invoke-ProductBarControl($Bar, [uint32]$RecorderId, [string]$Control, [string]$Step) {
    Open-ProductBar $Bar $Step
    $point = ConvertFrom-ProductControlPoint ([LiveBatchInput]::Property($Bar, "mdcap.control.$Control"))
    if (!$point) { throw "$Step`: the recording controls do not offer '$Control' (title: $([LiveBatchInput]::Title($Bar)))." }
    $screen = [LiveBatchInput]::ToScreen($Bar, $point.X, $point.Y)
    # The controls ignore a press right after their layout changed.
    Start-Sleep -Milliseconds 700
    $expect = New-ProductExpect "the recording controls' $Control" $RecorderId $Bar 'mdcap record-bar'
    Send-ProductClick $screen.X $screen.Y "$Step`: click on the bar's $Control" $expect
}

function Wait-ProductBarTitle($Bar, [string]$Word, [string]$Step) {
    [void](Wait-ProductStep "$Step`: the controls offering $Word" 10000 { [LiveBatchInput]::Title($Bar) -match "\b$Word\b" })
}

# --- one take ---

# Start a take by the case's route and target; returns the recorder, its identity as first
# seen, and its bar.
function Start-ProductTake($Driver, $Case, [int]$Standby, [string]$Step) {
    if ($Case.Route -eq 'menu') { Invoke-ProductMenuRecord $Driver "$Step start" }
    else { Send-ProductHotkey $Driver.Keys[$Case.Mode].Text "$Step`: the $($Case.Mode) hotkey" }
    Wait-ProductPicker $Driver $Standby $Step
    Select-ProductTarget $Driver $Case.Target $Step $Standby
    $recorder = Wait-ProductRecorder $Driver $Step
    $known = Register-ProductProcess $Driver 'recorder' ([uint32]$recorder.ProcessId)
    $bar = Wait-ProductBar $Driver $recorder.ProcessId $Step
    [pscustomobject]@{ Recorder = $recorder; ProcessId = [uint32]$recorder.ProcessId; Created = $known.Created; Bar = $bar }
}

function Stop-ProductTake($Driver, $Case, $Take, [string]$Step) {
    switch ($Case.Stop) {
        'bar' { Invoke-ProductBarControl $Take.Bar $Take.ProcessId 'stop' "$Step stop" }
        'key' { Send-ProductHotkey $Driver.Keys[$Case.Mode].Text "$Step`: the hotkey again to stop" }
        'menu' { Invoke-ProductMenu $Driver $script:ProductMenu.Stop 'Stop recording' "$Step stop" }
        default { throw "Unknown stop '$($Case.Stop)'." }
    }
}

# Suspend the recorder of a take, by the identity it was first seen with. The creation time
# is compared again on the handle that is suspended, so a process that took the id since is
# never touched.
function Suspend-ProductRecorder($Driver, $Take) {
    Suspend-ProductProcess $Take.ProcessId $Take.Created
    $Driver.Suspended = [pscustomobject]@{ ProcessId = $Take.ProcessId; Created = $Take.Created }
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
    if ($Driver.Keys.ContainsKey('select')) { Send-ProductHotkey $Driver.Keys['select'].Text "$($Case.Name): the select hotkey" }
    else { Invoke-ProductMenu $Driver $script:ProductMenu.CaptureRegion 'Capture region' $Case.Name }
    Wait-ProductPicker $Driver $Standby $Case.Name
    $region = Get-ProductRegion ([LiveBatchInput]::PrimaryScreen())
    Send-ProductInputs (Get-ProductDragInputs $region.From $region.To ([LiveBatchInput]::VirtualScreen()) 6 (Get-ProductPickerPointExpect $Standby)) "$($Case.Name): region drag"
    Start-Sleep -Milliseconds 400
    Send-ProductKey 'Enter' "$($Case.Name): Enter" (Get-ProductPickerKeyExpect $Standby)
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
                Invoke-ProductBarControl $running.Bar $running.ProcessId 'pause' "$step pause"
                Wait-ProductBarTitle $running.Bar 'Resume' $step
                Invoke-ProductBarControl $running.Bar $running.ProcessId 'pause' "$step resume"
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
    Send-ProductKey 'Escape' "$($Case.Name): Escape in the picker" (Get-ProductPickerKeyExpect $Standby)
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
    Send-ProductClick $at.X $at.Y "$($Case.Name): click on the Windows keys item" (Get-ProductMenuExpect $Driver $menu.Window "the tray menu's Windows keys item")
    $dialog = Wait-ProductDialog $Driver $Case.Name
    $held = $false
    try {
        $skip = @(Get-Content -LiteralPath $Driver.Log).Count
        Invoke-ProductBarControl $running.Bar $running.ProcessId 'stop' "$($Case.Name) stop with the message box open"
        Wait-ProductFinished $Journal $Before 1 $Case.Name
        $id = @(Get-ProductRecordJournal $Journal | Where-Object { $_[0] -eq 'created' -and $_[3] -eq 'recording' -and $_[1] -notin $Before })[-1][1]
        # mdcap does not put a main window over its own unanswered message box: the editor
        # of the finished take waits. The resident says so in its log, and that line reaches
        # the file only through its service step, which therefore runs inside the box's
        # message loop.
        [void](Wait-ProductLog $Driver $skip 'editor: waiting for the open message box$' "$($Case.Name): the editor waiting for the message box" 30000)
        Start-Sleep -Seconds 3
        if (![LiveBatchInput]::Exists($dialog)) { throw "$($Case.Name): the message box closed by itself." }
        if (Test-ProductTakeShown $Driver $id) { throw "$($Case.Name): a main window showed the take while the message box was still open." }
        $held = $true
    } finally {
        # Nothing of mdcap's came over the box, so its button is still the window at its
        # point; the click is verified like every other and is refused otherwise.
        if ([LiveBatchInput]::Exists($dialog)) { Invoke-ProductDialogButton $Driver $dialog 2 "$($Case.Name) Cancel" }
    }
    if ($held) {
        [void](Wait-ProductMainWindowSelection $Driver.SessionId $Driver.App $Driver.Library $id 30000)
    }
}

# Whether any main window of the library says it shows this capture.
function Test-ProductTakeShown($Driver, [string]$Id) {
    foreach ($window in @(Get-ProductMainWindows $Driver.SessionId $Driver.App $Driver.Library)) {
        if ((Get-ProductMainWindowSelection $Driver.Library $window.ProcessId) -ceq $Id) { return $true }
    }
    return $false
}

function Invoke-ProductOpenCase($Driver, $Case) {
    Invoke-ProductMenu $Driver $script:ProductMenu.Open 'Open mdcap' $Case.Name
    [void](Wait-ProductStep "$($Case.Name): one main window of the library" 20000 {
        @(Get-ProductMainWindows $Driver.SessionId $Driver.App $Driver.Library).Count -eq 1
    } 500)
    Register-ProductMainWindows $Driver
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
    $recorder = $running.ProcessId
    Suspend-ProductRecorder $Driver $running
    if (Test-ProductMenuHas $Driver $script:ProductMenu.End "$name before the notice") {
        throw "$name`: End recording was offered before any Stop went unanswered."
    }
    Send-ProductHotkey $Driver.Keys['record'].Text "$name`: the Record hotkey to stop the suspended recorder"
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
function Test-ProductProcess([uint32]$ProcessId, [long]$Created) { [LiveBatchInput]::IsProcess($ProcessId, $Created) }
function Stop-ProductProcess([uint32]$ProcessId, [long]$Created) { [LiveBatchInput]::Terminate($ProcessId, $Created) }
function Suspend-ProductProcess([uint32]$ProcessId, [long]$Created) { [LiveBatchInput]::Suspend($ProcessId, $Created) }
function Resume-ProductProcess([uint32]$ProcessId, [long]$Created) { [LiveBatchInput]::Resume($ProcessId, $Created) }
function Get-ProductProcessWindows([uint32]$ProcessId) { @([LiveBatchInput]::ProcessWindows($ProcessId)) }
function Close-ProductWindow($Window) { [LiveBatchInput]::Post($Window, 0x0010) }

# Remember the main windows of this library that are open now.
function Register-ProductMainWindows($Driver) {
    foreach ($window in @(Get-ProductMainWindows $Driver.SessionId $Driver.App $Driver.Library)) {
        try { [void](Register-ProductProcess $Driver 'main-window' ([uint32]$window.ProcessId)) }
        catch { Write-Warning "Main window PID $($window.ProcessId) could not be identified. $($_.Exception.Message)" }
    }
}

# The identity a process of this run was first seen with; read now for one never seen.
function Get-ProductKnownCreated($Known, [string]$Role, [uint32]$ProcessId) {
    if ($Known -and $Known.ContainsKey("$Role $ProcessId")) { return [long]$Known["$Role $ProcessId"].Created }
    [long](Get-ProductProcessCreated $ProcessId)
}

# Close the main windows the run opened: the live `ui` processes of this session, this exact
# executable and this library. Each is asked to close through its own windows; one that is
# still there after the wait is ended by its id and creation time.
function Close-ProductMainWindows([int]$SessionId, [string]$App, [string]$Library, $Known, [int]$WaitMs = 10000, [int]$PollMs = 250) {
    $open = @(Get-ProductMainWindows $SessionId $App $Library | ForEach-Object {
        $id = [uint32]$_.ProcessId
        [pscustomobject]@{ ProcessId = $id; Created = (Get-ProductKnownCreated $Known 'main-window' $id) }
    })
    if (!$open.Count) { return }
    foreach ($one in $open) {
        foreach ($window in @(Get-ProductProcessWindows $one.ProcessId)) {
            try { Close-ProductWindow $window } catch { Write-Warning "A main window of PID $($one.ProcessId) refused the close request. $($_.Exception.Message)" }
        }
    }
    $polls = [int][Math]::Min(1000, [Math]::Ceiling($WaitMs / [double][Math]::Max(1, $PollMs)))
    for ($poll = 0; $poll -le $polls; $poll++) {
        $left = @($open | Where-Object { Test-ProductProcess $_.ProcessId $_.Created })
        if (!$left.Count) { return }
        if ($poll -lt $polls) { Start-Sleep -Milliseconds $PollMs }
    }
    foreach ($one in $left) {
        Write-Warning "Ending main window PID $($one.ProcessId): it did not close."
        Stop-ProductProcess $one.ProcessId $one.Created
    }
}

# End a second start of mdcap.exe that became a resident of its own, by its recorded identity.
function Stop-ProductResidentCopies($Known) {
    foreach ($stray in @(if ($Known) { $Known.Values | Where-Object { $_.Role -eq 'resident-copy' } })) {
        if (Test-ProductProcess $stray.ProcessId $stray.Created) {
            Write-Warning "Ending the second start PID $($stray.ProcessId) that became a resident."
            Stop-ProductProcess $stray.ProcessId $stray.Created
        }
    }
}

# Leave no resident, picker, recorder or main window of this run behind, without asking anyone.
#
# 1. A recorder the run suspended is resumed.
# 2. The main windows the run opened are closed (Close-ProductMainWindows).
# 3. The resident is asked to quit, repeatedly, for as long as an idle recorder needs to
#    leave by itself (it does after a minute).
# 4. A recorder that is still there is recording or stuck: it is ended, by the process id
#    and the creation time it was first seen with (executable, arguments, library and session
#    were already checked by Get-ProductRecorders). Its take is recovered at the next start.
# 5. A resident that still will not quit is ended through the handle the run started it with.
# 6. A second start that became a resident of its own is ended by its recorded identity.
function Stop-ProductRecordUnattended($Process, [int]$SessionId, [string]$Resident, [string]$App, [string]$Library, $Suspended, [int]$IdleWaitMs = 75000, [int]$PollMs = 5000, $Known = $null) {
    if ($Suspended) {
        try { Resume-ProductProcess $Suspended.ProcessId $Suspended.Created }
        catch { Write-Warning "Could not resume recorder $($Suspended.ProcessId). $($_.Exception.Message)" }
    }
    try { Close-ProductMainWindows $SessionId $App $Library $Known 10000 ([Math]::Min(250, [Math]::Max(0, $PollMs))) }
    catch { Write-Warning "The main windows could not all be closed. $($_.Exception.Message)" }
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
        if ($Process.HasExited -and !$recorders.Count) {
            Stop-ProductResidentCopies $Known
            return
        }
        if ($poll -ge $polls) { break }
        Start-Sleep -Milliseconds $PollMs
    }
    foreach ($recorder in @(Get-ProductRecorders $SessionId $App $Library)) {
        $id = [uint32]$recorder.ProcessId
        Write-Warning "Ending recorder PID $id left by the product route; its take is recovered at the next start."
        Stop-ProductProcess $id (Get-ProductKnownCreated $Known 'recorder' $id)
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
    Stop-ProductResidentCopies $Known
    $left = @(Get-ProductRecorders $SessionId $App $Library)
    $windows = @(Get-ProductMainWindows $SessionId $App $Library)
    if (!$Process.HasExited -or $left.Count -or $windows.Count) {
        throw "Could not verify shutdown of resident PID $($Process.Id), its default recorder and its main windows."
    }
}
