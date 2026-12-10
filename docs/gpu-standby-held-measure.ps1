# Measures the held GPU frame with real standby `shot` children (release build, MDCAP_PROFILE=1).
# Each shot: start `mdcap-app shot --standby`, wait for Ready and the standby start's image copy,
# send the key, read Visible, wait for the child, then parse its stderr. No console window is shown.
#   A  still screen
#   B  the pointer moves between Ready and the key (it stops 600 ms before the key)
#   C  run beside an animation that repaints at display rate (start it with -Animate)
#   D  one change after the standby start's copy: 1 s after Ready the -Marker window changes
#      colour once, then the key follows after the next of -Gaps seconds (default 2, 60, 600,
#      cycled over the shots). With -DisplayOff the display is turned off first (monitor power
#      message), the change happens while it is off, and the key follows a pointer nudge that
#      wakes it, as a key press would. Watch that the display really goes dark; if it does not,
#      turn it off by hand and note it. Pass mark: no D row has held=used with a `:copy` source.
# -Cover (run in its own hidden PowerShell) shows a still topmost window over the whole display
# until <Work>\cover.stop exists, so other programs' redraws do not reach the screen.
# -Marker (run in its own hidden PowerShell, needed for arm D) shows a small topmost window at
# 200,200 that changes colour each time <Work>\recolour appears, until <Work>\marker.stop exists.
# -AcquireOnly sets MDCAP_PRIME_ACQUIRE_ONLY for the child: the prime acquires and releases with
# no texture and no GDI copies (prime_mode=acquire-only), to compare fresh rate and memory.
# Writes one CSV row per shot, starting with -Desktop (a run label) and -Build (which code), with
# -Screen saying what was on the display (covered or desktop) and `original_uniform` checking it
# (a sampled original.png of one colour means a covered screen). Use a new CSV: the columns
# after gpu_frame_ms are new since docs/gpu-standby-held-measurement.csv.
# $Exe must be a release build (a `release` folder). Example:
#   powershell -NoProfile -File gpu-standby-held-measure.ps1 -Exe <target\release\mdcap-app.exe> -Desktop batch1 -Build after -Screen desktop -Arm B -Count 30 -Work <dir> -Csv <file>
param(
    [Parameter(Mandatory)] [string] $Exe,
    [string] $Desktop,
    [string] $Build,
    [ValidateSet("", "covered", "desktop")] [string] $Screen = "",
    [Parameter(Mandatory)] [ValidateSet("A", "B", "C", "D")] [string] $Arm,
    [int] $Count = 30,
    [int[]] $Gaps = @(2, 60, 600),
    [Parameter(Mandatory)] [string] $Work,
    [Parameter(Mandatory)] [string] $Csv,
    [switch] $DisplayOff,
    [switch] $AcquireOnly,
    [switch] $Animate,
    [switch] $Cover,
    [switch] $Marker
)
$ErrorActionPreference = "Stop"
if (-not $Cover -and -not $Animate -and -not $Marker) {
    # Debug builds are several times slower and say nothing about the product's timings.
    $folder = Split-Path -Leaf (Split-Path -Parent ([IO.Path]::GetFullPath($Exe)))
    if ($folder -ne "release") { throw "-Exe must be a release build (in a 'release' folder): $Exe" }
    if (-not (Test-Path -PathType Leaf $Exe)) { throw "No such program: $Exe" }
    foreach ($value in @($Desktop, $Build)) {
        if (-not $value -or $value -match '[,"\s]') { throw "-Desktop and -Build are required single words (got '$Desktop', '$Build')" }
    }
    if (-not $Screen) { throw "-Screen covered|desktop is required" }
    if ($DisplayOff -and $Arm -ne "D") { throw "-DisplayOff is a variant of arm D" }
}
Add-Type -ReferencedAssemblies System.Drawing, System.Windows.Forms @"
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;
public static class Held {
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern void mouse_event(uint flags, int dx, int dy, uint data, UIntPtr extra);
    [DllImport("kernel32.dll")] static extern uint SetThreadExecutionState(uint flags);
    [DllImport("dwmapi.dll")] static extern int DwmFlush();
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
    // Turns the displays off: WM_SYSCOMMAND, SC_MONITORPOWER, 2 posted to all top-level windows.
    public static void DisplayOff() {
        PostMessage(new IntPtr(0xffff), 0x0112, new IntPtr(0xF170), new IntPtr(2));
    }
    // Whether an image is one colour, sampled on a 64 x 32 grid.
    public static bool Uniform(string path) {
        using (var b = new Bitmap(path)) {
            Color first = b.GetPixel(0, 0);
            for (int j = 0; j < 32; j++)
                for (int i = 0; i < 64; i++)
                    if (b.GetPixel(i * (b.Width - 1) / 63, j * (b.Height - 1) / 31).ToArgb() != first.ToArgb()) return false;
            return true;
        }
    }
    // A small window that changes colour each time `trigger` appears, until `stop` exists.
    public static void Marker(Rectangle where, string trigger, string stop, string ready) {
        var f = new Anim { FormBorderStyle = FormBorderStyle.None, StartPosition = FormStartPosition.Manual,
            Bounds = where, TopMost = true, ShowInTaskbar = false, BackColor = Color.FromArgb(255, 200, 60, 40) };
        f.Show();
        System.IO.File.WriteAllText(ready, "ready");
        int n = 0;
        bool painted = false;
        while (!System.IO.File.Exists(stop)) {
            if (System.IO.File.Exists(trigger)) {
                if (!painted) {
                    n++;
                    f.BackColor = (n % 2 == 1) ? Color.FromArgb(255, 40, 160, 220) : Color.FromArgb(255, 200, 60, 40);
                    f.Refresh();
                    painted = true;
                }
                if (DwmFlush() >= 0) {
                    System.IO.File.Delete(trigger);
                    painted = false;
                }
            }
            Application.DoEvents(); Thread.Sleep(20);
        }
        f.Close();
    }
    public static void KeepDisplayOn() {
        SetThreadExecutionState(0x80000000u | 0x00000002u | 0x00000001u);
        mouse_event(1, 1, 0, 0, UIntPtr.Zero);
        mouse_event(1, -1, 0, 0, UIntPtr.Zero);
    }
    // Moves the pointer along a circle for `ms` milliseconds.
    public static void Wiggle(int cx, int cy, int ms) {
        var watch = System.Diagnostics.Stopwatch.StartNew();
        while (watch.ElapsedMilliseconds < ms) {
            double a = watch.ElapsedMilliseconds / 60.0;
            SetCursorPos(cx + (int)(150 * Math.Cos(a)), cy + (int)(150 * Math.Sin(a)));
            Thread.Sleep(8);
        }
    }
    // Pixels of the selection in exact.png that differ from the GDI original by more than 1.
    public static string Compare(string exact, string original, int x, int y) {
        using (var e = new Bitmap(exact)) using (var o = new Bitmap(original)) {
            int bad = 0, max = 0;
            for (int j = 0; j < e.Height; j++)
                for (int i = 0; i < e.Width; i++) {
                    Color a = e.GetPixel(i, j), b = o.GetPixel(x + i, y + j);
                    int d = Math.Max(Math.Abs(a.R - b.R), Math.Max(Math.Abs(a.G - b.G), Math.Abs(a.B - b.B)));
                    if (d > 1) bad++;
                    if (d > max) max = d;
                }
            return bad + "/" + (e.Width * e.Height) + " max=" + max;
        }
    }
    // A small window that changes colour on every composition until `stop` exists.
    class Anim : Form {
        protected override bool ShowWithoutActivation { get { return true; } }
    }
    public static void Still(Rectangle where, string stop) {
        var f = new Anim { FormBorderStyle = FormBorderStyle.None, StartPosition = FormStartPosition.Manual,
            Bounds = where, TopMost = true, ShowInTaskbar = false, BackColor = Color.FromArgb(255, 58, 74, 92) };
        var label = new Label { Text = "mdcap held-frame measurement: still screen", ForeColor = Color.White,
            AutoSize = true, Location = new Point(40, 40), Font = new Font("Segoe UI", 20) };
        f.Controls.Add(label);
        f.Show();
        while (!System.IO.File.Exists(stop)) { Application.DoEvents(); Thread.Sleep(50); }
        f.Close();
    }
    public static void Animate(Rectangle where, string stop, string log) {
        var f = new Anim { FormBorderStyle = FormBorderStyle.None, StartPosition = FormStartPosition.Manual,
            Bounds = where, TopMost = true, ShowInTaskbar = false };
        f.Show();
        long frames = 0; var watch = System.Diagnostics.Stopwatch.StartNew();
        while (!System.IO.File.Exists(stop)) {
            int h = (int)(frames % 360);
            f.BackColor = Color.FromArgb(255, (h * 7) % 256, (h * 3) % 256, 255 - (h * 5) % 256);
            f.Refresh(); Application.DoEvents(); DwmFlush(); frames++;
            if (frames % 600 == 0) System.IO.File.WriteAllText(log, frames + " frames in " + watch.ElapsedMilliseconds + " ms");
        }
        System.IO.File.WriteAllText(log, frames + " frames in " + watch.ElapsedMilliseconds + " ms");
        f.Close();
    }
}
"@
if ($Cover) {
    $stop = Join-Path $Work "cover.stop"
    Remove-Item $stop -ErrorAction SilentlyContinue
    [Held]::Still([System.Drawing.Rectangle]::new(0, 0, 3440, 1440), $stop)
    return
}
if ($Marker) {
    $stop = Join-Path $Work "marker.stop"; $trigger = Join-Path $Work "recolour"
    $readyFile = Join-Path $Work "marker.ready"
    Remove-Item $stop, $trigger, $readyFile -ErrorAction SilentlyContinue
    [Held]::Marker([System.Drawing.Rectangle]::new(200, 200, 200, 200), $trigger, $stop, $readyFile)
    return
}
if ($Animate) {
    # Runs in its own hidden PowerShell: Held::Animate stops when the stop file appears.
    $stop = Join-Path $Work "animate.stop"; $log = Join-Path $Work "animate.log"
    Remove-Item $stop -ErrorAction SilentlyContinue
    [Held]::Animate([System.Drawing.Rectangle]::new(3000, 60, 360, 360), $stop, $log)
    return
}
New-Item -ItemType Directory -Force $Work | Out-Null
# The child's stdin writer takes this encoding; a UTF-8 one with a byte order mark breaks the
# protocol line, so use one without.
try { [Console]::InputEncoding = New-Object Text.UTF8Encoding $false } catch { }
[Held]::KeepDisplayOn()
Start-Sleep -Milliseconds 1500
$region = @{ x = 30; y = 1440 - 236; w = 340; h = 160 }
$events = Join-Path $Work "events.txt"
"0 down $($region.x) $($region.y) ctrl`n35 up $($region.x + $region.w) $($region.y + $region.h) ctrl`n300 key enter`n" |
    Set-Content -NoNewline -Encoding ascii $events
$freq = [Diagnostics.Stopwatch]::Frequency
if (-not (Test-Path $Csv)) {
    "desktop,build,arm,shot,held,held_source,visible_ms,key_to_visible_us,prime_us,prime_copy_us,primed,prime_private_bytes,prime_gpu_local_bytes,prime_gpu_nonlocal_bytes,prime_copy_private_bytes,prime_copy_gpu_local_bytes,prime_copy_gpu_nonlocal_bytes,standby_private_bytes,exact_vs_gdi,gpu_frame_ms,screen,original_uniform,prime_mode,prime_gdi_us,prime_unsettled,gap_s,changed,display_off,held_reason,change_ack_qpc,key_qpc,actual_gap_ms" |
        Set-Content -Encoding ascii $Csv
}
function Word($line, $key) {
    foreach ($w in ($line -split ' ')) { if ($w.StartsWith("$key=")) { return $w.Substring($key.Length + 1) } }
    return ""
}
$measurement = [guid]::NewGuid().ToString('N').Substring(0, 12)
$markerOutput = if ($Arm -eq 'D') {
    [Windows.Forms.Screen]::FromPoint([Drawing.Point]::new(200, 200)).DeviceName -replace '^.*\\', ''
}
for ($n = 1; $n -le $Count; $n++) {
    [Held]::KeepDisplayOn()
    $dir = Join-Path $Work "$Arm-$n"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.Arguments = "shot --standby --no-clipboard --hdr-copy-test --recorder-instance held-$measurement-$n --library `"$dir\library`" --folder `"$dir\export`" --script `"$events`""
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.EnvironmentVariables["MDCAP_PROFILE"] = "1"
    if ($AcquireOnly) { $psi.EnvironmentVariables["MDCAP_PRIME_ACQUIRE_ONLY"] = "1" }
    $gap = 2; $changed = 0; $ack = $null
    $p = [Diagnostics.Process]::Start($psi)
    try {
    $err = $p.StandardError.ReadToEndAsync()
    $readReady = $p.StandardOutput.ReadLineAsync()
    if (!$readReady.Wait(15000)) { throw 'Capture child did not report Ready.' }
    $ready = $readReady.Result
    if ($ready -notmatch "ready") { throw "No Ready: $ready" }
    if ($Arm -eq "B") {
        Start-Sleep -Milliseconds 700
        [Held]::Wiggle(1720, 600, 700)
        Start-Sleep -Milliseconds 600
    } elseif ($Arm -eq "D") {
        $gap = $Gaps[($n - 1) % $Gaps.Count]
        # Let the standby start finish its copy, then change the screen once.
        Start-Sleep -Milliseconds 1000
        if ($DisplayOff) { [Held]::DisplayOff(); Start-Sleep -Milliseconds 2000 }
        $changeFile = Join-Path $Work "recolour"
        New-Item -ItemType File -Force $changeFile | Out-Null
        $markerDeadline = [DateTime]::UtcNow.AddSeconds(3)
        while ((Test-Path -LiteralPath $changeFile) -and [DateTime]::UtcNow -lt $markerDeadline) {
            Start-Sleep -Milliseconds 20
        }
        if (Test-Path -LiteralPath $changeFile) {
            if (!$DisplayOff) { throw 'Arm D marker did not acknowledge its colour change' }
            Write-Output 'REVIEW: Display-off marker did not acknowledge a compositor change before wake.'
        } else {
            $ack = [Diagnostics.Stopwatch]::GetTimestamp()
            $changed = 1
        }
        Start-Sleep -Seconds $gap
        # A key press would wake the display; a pointer nudge stands in for it.
        if ($DisplayOff) { [Held]::KeepDisplayOn() }
    } else {
        Start-Sleep -Milliseconds 2000
    }
    $p.Refresh(); $private = $p.PrivateMemorySize64
    $key = [Diagnostics.Stopwatch]::GetTimestamp()
    $p.StandardInput.Write("v1`tshot`tselect`tannotate`t$key`n"); $p.StandardInput.Flush()
    $readOutput = $p.StandardOutput.ReadToEndAsync()
    if (-not $p.WaitForExit(15000) -or !$readOutput.Wait(3000) -or !$err.Wait(3000)) { throw "child did not exit cleanly" }
    $visible, $rest = $readOutput.Result -split '\r?\n', 2
    $log = $err.Result
    Set-Content -Encoding utf8 (Join-Path $dir "child.log") $log
    Set-Content -Encoding utf8 (Join-Path $dir "stdout.txt") "$ready`n$visible`n$rest"
    if ($p.ExitCode -ne 0) { throw "Capture child exited $($p.ExitCode) in shot $n." }
    $picture = ($log -split "`n" | Where-Object { $_.StartsWith("picture=") } | Select-Object -Last 1)
    $profile = ($log -split "`n" | Where-Object { $_.StartsWith("profile pipe_us=") } | Select-Object -First 1)
    $first = ($log -split "`n" | Where-Object { $_.StartsWith("first_frame ") } | Select-Object -First 1)
    $visibleMs = ($visible -split "`t")[3]
    $keyToVisible = ""
    if ($profile -and $first) { $keyToVisible = [int64](Word $profile "pipe_us") + [int64](Word $first "line_total") }
    $reason = ""
    if ($picture -match 'Held GPU unavailable \((.*?)\); ') { $reason = '"' + ($matches[1] -replace '"', "'") + '"' }
    $uniform = ""
    $originalPng = Get-ChildItem -Recurse -Filter original.png "$dir\library" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($originalPng) { $uniform = [int][Held]::Uniform($originalPng.FullName) }
    $compare = ""
    $exact = Get-ChildItem -Recurse -Filter exact.png "$dir\library" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($exact) {
        $original = Join-Path $exact.DirectoryName "original.png"
        $compare = [Held]::Compare($exact.FullName, $original, $region.x, $region.y)
    }
    $actualGap = if ($null -ne $ack) { [long][Math]::Floor(($key - $ack) * 1000.0 / $freq) }
    $row = @($Desktop, $Build, $Arm, $n, (Word $picture "held"), (Word $picture "held_source"), $visibleMs, $keyToVisible,
        (Word $picture "prime_us"), (Word $picture "prime_copy_us"), (Word $picture "primed"),
        (Word $picture "prime_private_bytes"), (Word $picture "prime_gpu_local_bytes"),
        (Word $picture "prime_gpu_nonlocal_bytes"), (Word $picture "prime_copy_private_bytes"),
        (Word $picture "prime_copy_gpu_local_bytes"), (Word $picture "prime_copy_gpu_nonlocal_bytes"),
        $private, $compare, (Word $picture "gpu_frame_ms"), $Screen, $uniform, (Word $picture "prime_mode"),
        (Word $picture "prime_gdi_us"), (Word $picture "prime_unsettled"), $gap, $changed, [int][bool]$DisplayOff,
        $reason, $ack, $key, $actualGap) -join ","
    Add-Content -Encoding ascii $Csv $row
    if ($Arm -eq "D" -and (Word $picture "held") -eq "used" -and "${markerOutput}:copy" -in ((Word $picture "held_source") -split ';')) {
        Write-Warning "FAIL: shot $n used the startup copy after the screen changed"
    }
    Start-Sleep -Milliseconds 500
    } finally {
        if ($DisplayOff) { [Held]::KeepDisplayOn() }
        if (!$p.HasExited) { $p.Kill() }
        $p.Dispose()
    }
}
