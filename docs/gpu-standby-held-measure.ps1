# Measures the held GPU frame with real standby `shot` children (release build, MDCAP_PROFILE=1).
# Each shot: start `mdcap-app shot --standby`, wait for Ready and the standby start's image copy,
# send the key, read Visible, wait for the child, then parse its stderr. No console window is shown.
#   A  still screen
#   B  the pointer moves between Ready and the key (it stops 600 ms before the key)
#   C  run beside an animation that repaints at display rate (start it with -Animate)
# -Cover (run in its own hidden PowerShell) shows a still topmost window over the whole display
# until <Work>\cover.stop exists, so other programs' redraws do not reach the screen.
# Writes one CSV row per shot, starting with -Desktop (which screen, e.g. covered-still or live)
# and -Build (which code, e.g. before or after). $Exe must be a release build (a `release` folder).
# Example:
#   powershell -NoProfile -File gpu-standby-held-measure.ps1 -Exe <target\release\mdcap-app.exe> -Desktop live -Build after -Arm A -Count 30 -Work <dir> -Csv <file>
param(
    [Parameter(Mandatory)] [string] $Exe,
    [string] $Desktop,
    [string] $Build,
    [Parameter(Mandatory)] [ValidateSet("A", "B", "C")] [string] $Arm,
    [int] $Count = 30,
    [Parameter(Mandatory)] [string] $Work,
    [Parameter(Mandatory)] [string] $Csv,
    [switch] $Animate,
    [switch] $Cover
)
$ErrorActionPreference = "Stop"
if (-not $Cover -and -not $Animate) {
    # Debug builds are several times slower and say nothing about the product's timings.
    $folder = Split-Path -Leaf (Split-Path -Parent ([IO.Path]::GetFullPath($Exe)))
    if ($folder -ne "release") { throw "-Exe must be a release build (in a 'release' folder): $Exe" }
    if (-not (Test-Path -PathType Leaf $Exe)) { throw "No such program: $Exe" }
    foreach ($value in @($Desktop, $Build)) {
        if (-not $value -or $value -match '[,"\s]') { throw "-Desktop and -Build are required single words (got '$Desktop', '$Build')" }
    }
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
    "desktop,build,arm,shot,held,held_source,visible_ms,key_to_visible_us,prime_us,prime_copy_us,primed,prime_private_bytes,prime_gpu_local_bytes,prime_gpu_nonlocal_bytes,prime_copy_private_bytes,prime_copy_gpu_local_bytes,prime_copy_gpu_nonlocal_bytes,standby_private_bytes,exact_vs_gdi,gpu_frame_ms" |
        Set-Content -Encoding ascii $Csv
}
function Word($line, $key) {
    foreach ($w in ($line -split ' ')) { if ($w.StartsWith("$key=")) { return $w.Substring($key.Length + 1) } }
    return ""
}
for ($n = 1; $n -le $Count; $n++) {
    [Held]::KeepDisplayOn()
    $dir = Join-Path $Work "$Arm-$n"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.Arguments = "shot --standby --no-clipboard --hdr-copy-test --library `"$dir\library`" --folder `"$dir\export`" --script `"$events`""
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.EnvironmentVariables["MDCAP_PROFILE"] = "1"
    $p = [Diagnostics.Process]::Start($psi)
    $err = $p.StandardError.ReadToEndAsync()
    $ready = $p.StandardOutput.ReadLine()
    if ($ready -notmatch "ready") { throw "No Ready: $ready" }
    if ($Arm -eq "B") {
        Start-Sleep -Milliseconds 700
        [Held]::Wiggle(1720, 600, 700)
        Start-Sleep -Milliseconds 600
    } else {
        Start-Sleep -Milliseconds 2000
    }
    $p.Refresh(); $private = $p.PrivateMemorySize64
    $key = [Diagnostics.Stopwatch]::GetTimestamp()
    $p.StandardInput.Write("v1`tshot`tselect`tannotate`t$key`n"); $p.StandardInput.Flush()
    $visible = $p.StandardOutput.ReadLine()
    $rest = $p.StandardOutput.ReadToEnd()
    if (-not $p.WaitForExit(15000)) { $p.Kill(); throw "child did not exit" }
    $log = $err.Result
    Set-Content -Encoding utf8 (Join-Path $dir "child.log") $log
    Set-Content -Encoding utf8 (Join-Path $dir "stdout.txt") "$ready`n$visible`n$rest"
    $picture = ($log -split "`n" | Where-Object { $_.StartsWith("picture=") } | Select-Object -Last 1)
    $profile = ($log -split "`n" | Where-Object { $_.StartsWith("profile pipe_us=") } | Select-Object -First 1)
    $first = ($log -split "`n" | Where-Object { $_.StartsWith("first_frame ") } | Select-Object -First 1)
    $visibleMs = ($visible -split "`t")[3]
    $keyToVisible = ""
    if ($profile -and $first) { $keyToVisible = [int64](Word $profile "pipe_us") + [int64](Word $first "line_total") }
    $compare = ""
    $exact = Get-ChildItem -Recurse -Filter exact.png "$dir\library" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($exact) {
        $original = Join-Path $exact.DirectoryName "original.png"
        $compare = [Held]::Compare($exact.FullName, $original, $region.x, $region.y)
    }
    $row = @($Desktop, $Build, $Arm, $n, (Word $picture "held"), (Word $picture "held_source"), $visibleMs, $keyToVisible,
        (Word $picture "prime_us"), (Word $picture "prime_copy_us"), (Word $picture "primed"),
        (Word $picture "prime_private_bytes"), (Word $picture "prime_gpu_local_bytes"),
        (Word $picture "prime_gpu_nonlocal_bytes"), (Word $picture "prime_copy_private_bytes"),
        (Word $picture "prime_copy_gpu_local_bytes"), (Word $picture "prime_copy_gpu_nonlocal_bytes"),
        $private, $compare, (Word $picture "gpu_frame_ms")) -join ","
    Add-Content -Encoding ascii $Csv $row
    Start-Sleep -Milliseconds 500
}
