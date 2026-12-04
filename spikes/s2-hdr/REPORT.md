# Spike S2: is the HDR path exact?

Run on 2026-12-04 on the owner's PC. Program: `spikes\s2-hdr` (`cargo build --release`, no warnings;
dependency: `windows =0.62.2` only). Raw output is in `out\` (`list.txt`, `sdr-exact.txt`,
`hdr-roundtrip.txt`, `capture.txt`, the CSV, PNGs and JXRs).

## Displays found

One display:

| | |
|---|---|
| Device | `\\.\DISPLAY1` on NVIDIA GeForce RTX 4070 Ti SUPER, 3440 x 1440, not rotated |
| HDR | **on** (DXGI colour space 12, `RGB_FULL_G2084_NONE_P2020`), 10 bits per colour |
| Luminance | min 0.0599, max 530, max full frame 530 nits |
| SDR white level | 240 nits (ratio 3.0 to 80 nits) |
| Advanced colour | supported, enabled; auto colour management (wide colour enforced) **off** |
| Gamma ramp | identity (no Night light or gamma tool active) |

## What I ran

Each command once (the test card was shown once, about 1 s, 256 x 128 px in the top right corner,
never activated: the foreground window was the same before and after).

1. `list`.
2. `sdr-exact`: test card of 256 greys, 256-step red, green and blue ramps, and 16,384 pseudo-random
   colours (32,768 pixels in all), drawn with `SetDIBitsToDevice`; one frame taken by
   `DuplicateOutput1` in `R16G16B16A16_FLOAT`; converted by the DESIGN.md rule.
3. `hdr-roundtrip`: lossless JPEG XR (`Lossless = true`, `64bppRGBAHalf`) written and read back by WIC,
   for a synthetic half-float picture (every finite half value, negative, subnormal and up to 65504,
   plus a 0 to 1000 nit ramp) and for a full float capture of the desktop.
4. `capture`: one full float frame, saved as `capture-0.jxr` and as an 8-bit PNG by the rule.

## Results

**SDR test card, DESIGN.md rule** (divide by SDR white / 80, inverse piecewise sRGB, round):

| Channel | Exact | Wrong | Largest difference |
|---|---|---|---|
| R | 32768 / 32768 | 0 | 0 |
| G | 32768 / 32768 | 0 | 0 |
| B | 32768 / 32768 | 0 | 0 |

Byte for byte identical. White (255) came back as exactly 3.0000 scRGB, matching the queried 240 nits.
The captured greys differ from `sRGB_to_linear(v) * 3` by at most 0.09 % (half-float precision), and
every converted value lies at least 0.41 of a step from a rounding boundary, so the rule is not exact
by luck: there is a wide margin. For comparison, a pure gamma 2.2 curve instead of the sRGB curve is
wrong on about 64 % of values, by up to 9 steps; Windows lifts SDR content with the piecewise sRGB curve.

**JPEG XR round trip:**

- Full desktop capture (3440 x 1440, 19.8 M half values, 9.3 MB file): **0 values differ**.
- Synthetic HDR picture: 3 of 524,288 half values differ, all three are negative zero read back as
  positive zero (numerically equal; largest difference 0). Everything else, including values to 65504,
  negatives and subnormals, is bit exact.

**Capture:** 3440 x 1440 float frame in 165 ms (device and duplication created cold, first frame).
The desktop held no HDR content at the time (largest value 3.0 = SDR white), so the real capture
tested SDR content only; HDR values above white were tested only through the synthetic picture.

## Verdict against S2

- SDR test card captured on the HDR display and converted comes back byte for byte: **pass**.
- HDR test picture round-trips through JPEG XR: **pass** (bit exact apart from the sign of zero).
- Frozen overlay cannot be told from the live screen: **not tested** (needs the overlay and a human).

## Against DESIGN.md

Nothing is contradicted. The rule as written is exact on this display. Notes:

- The rule only holds with the SDR white level queried per display (DisplayConfig
  `GET_SDR_WHITE_LEVEL`, value / 1000 * 80 nits); it must be re-read at each capture, since the user can
  move the slider.
- "Auto colour management" is off here, so the wide-gamut case the design says will be measured in S2
  was **not** measured. Night light and gamma tools were not active, so their effect was not measured
  either (the program reports a non-identity gamma ramp if one is present).
- Negative zero does not survive JPEG XR; harmless, but `original.jxr` is "lossless" up to that.

## Left for a human / not done

- The overlay check (float swap chain vs live screen) was not built; it belongs with the overlay.
- Re-run `sdr-exact` with auto colour management on, with Night light on, and at other SDR white
  levels (e.g. 80 and 480 nits) — I did not change any display setting.
- A capture with real HDR content on screen (an HDR video or game) to check the highlight roll-off.
- Look at `out\sdr-exact-card-captured.png` and `out\capture-0.png` against the screen.

# Part two: can a late float frame confirm the GDI copy?

Commands added: `p2-first`, `p2-kick`, `p2-exclude`, `p2-equal`, `p2-cost`, `p2-diag`, `p2-idle`
(`src\part2.rs`, `src\diag.rs`). Results are in `out\p2-*.txt`. The owner ran `run-p2.sh` once with the
display on. I ran `p2-diag` once and `p2-exclude` a second time (`p2-exclude-2.txt`), both with
the display on. The `*-display-off.txt` files are from my first try, after the PC had been idle for
54 minutes. Its display turns off after 300 s.

## 1. First frame on a static desktop

| Condition | Result |
|---|---|
| Display **off** (idle 54 min) | 60 of 60 cold opens: `DuplicateOutput1` succeeds, `AcquireNextFrame` times out every time, re-acquiring never returns an image, and a repainted 1x1 window of our own does not help (0 of 15) |
| Display **on**, static desktop: `DuplicateOutput` and `DuplicateOutput1` FP16, timeouts 0, 50 and 500 ms, 10 cold opens each | The first acquire is **pointer-only** 60 of 60 times (LastPresentTime 0, AccumulatedFrames 0, pointer update set). It returns at once even with timeout 0. The **second acquire returns the full image** 60 of 60 times, 1.2 to 21 ms later (mean 4.9 ms) |

Cold open plus acquire took 121 to 167 ms in total; the D3D11 device takes nearly all of it (about
120 to 150 ms). S1's timeouts and my part-one success do not conflict. **Method: open the
duplication, acquire with timeout 0; if the frame is pointer-only, release it and acquire again with
a 100 ms timeout.** That worked 60 of 60 times. The kick window (a 1x1 window repainted to force a
present) also works 15 of 15 times, captured-excluded or not, in 2 to 18 ms, but it is not needed.
With the display off nothing works, and the tool should treat that state as "no float frame".
A hotkey wakes the display anyway.

## 2. Our own windows in the frame

Each window covered the full display, was topmost, never activated and up for about 1 s, with
`WDA_EXCLUDEFROMCAPTURE` set (read back as 0x11).

| Window | Window colour in frame | Black | `ProtectedContentMaskedOut` |
|---|---|---|---|
| Opaque magenta | **0** pixels | 2 | true |
| Layered black, alpha 128 (the dimming window) | **0** pixels | 2 | true |

Capture exclusion works for layered windows too. The frame shows the desktop under them, not black
and not the window. `ProtectedContentMaskedOut` is true whenever any excluded window of ours is up,
including the 1x1 kick window; without one (`p2-first`) it was false 60 of 60 times. So the flag
says "something was excluded", not where.

The "other changes" (112,000 to 163,000 pixels) were the owner using the PC: their last input was
6 s, and in the second run 0 s, before the start.

**(c) The 6,654 (second run 6,750) "half-dark" pixels** sit in 39 tiles at x 704 to about 1,280,
y 1,344 to 1,440: on the taskbar and the 48 px just above it. Their count is identical with the
opaque and the layered window, so they are not either window blended in. They are pixels that were
lighter in the "before" frame and about half as bright with any full-screen window of ours up. The
likely cause is a taskbar hover state (button highlight or tooltip/preview) that vanished when our
full-screen window came over the pointer. That is a real change to the screen caused by putting up
an overlay, not a capture error. I could not confirm it without moving the pointer, which I did not
do. Two pixels came back black in both runs; I did not find where.

## 3. The equality check: GDI copy against the converted float frame

`p2-diag` run once, display on, static screen:

| Comparison | Pixels differing (of 4,953,600) |
|---|---|
| Control: two GDI copies 250 ms apart | **0** |
| Control: two float frames about 450 ms apart | **0** |
| GDI, then float 21 ms later | 485,131 |
| GDI, then float 251 ms later | 485,131 |
| GDI, then float 500 ms later | 485,131 |
| Third opinion, Windows.Graphics.Capture FP16 frame by the same rule | equals duplication in **4,934,402** (99.6 %), equals GDI in 4,464,755 (90.1 %) |

The screen did not change and the count does not depend on the gap. **The two methods disagree on
about 10 % of the screen, and Windows.Graphics.Capture agrees with duplication, not GDI.** The
duplication frame converted by the S2 rule is the faithful one; GDI is wrong on those pixels.
Mask: `out\p2-diag-mask.png` (white = differs; no screen content).

Where (topmost window rectangle over each pixel; difference is GDI minus float):

| Window (class, process) | Differing | Mean R G B | Largest | WGC agrees with |
|---|---|---|---|---|
| `Progman` explorer (wallpaper) | 139,341 | -1.4 -1.8 -1.8 | -64 | float 139,252, GDI 68 |
| `Shell_TrayWnd` explorer (taskbar, acrylic) | 124,039 | -0.1 -1.4 -2.1 | -142 | float 109,443, GDI 731, neither 13,865 |
| `CabinetWClass` explorer (File Explorer, Mica) | 96,093 | -3.7 -3.8 -3.9 | -28 | float, all |
| `Window Class` claude-switch | 85,635 | +1.3 +1.5 +1.6 | -29 | float, all |
| `CASCADIA_HOSTING_WINDOW_CLASS` Windows Terminal (acrylic) | 25,932 | +0.3 | +87 | float, all |
| `Chrome_WidgetWin_1` msedge, x 744 to 765 only (the drop shadow of the window above it) | 13,889 | +1.0 +0.7 +0.6 | -12 | float, all |
| `Chrome_WidgetWin_1` Twinkle Tray (layered) | 202 | -0.4 | -1 | float, all |

The pattern: **the disagreement is on pixels the compositor blends or filters:** translucent
backdrops (Mica, acrylic), shadows, the scaled wallpaper and anti-aliased edges. Those values do not
land on an 8-bit level. Opaque content an application draws in 8-bit sRGB lands exactly on a level
(part one's card), and there both methods agree. The 800 x 600 selection in the middle of an
application window in `p2-cost` was equal in every pixel, 3 of 3 times.

Most differences are one level, with GDI darker or lighter in a way that looks like truncation
instead of rounding (wallpaper 194 against 195; claude-switch 44 against 42). File Explorer's Mica
is off by 6 to 13 levels (GDI 44 against 50, 56 against 69). The causes ruled out:
- the pointer (it is in neither picture: the frame reports it separately, not visible; no
  difference cluster was found at it);
- animation (both controls are 0);
- HDR content (largest value 3.0 = SDR white);
- hidden or capture-excluded windows (every visible window has affinity 0; RivaTuner and the NVIDIA
  overlays showed no window here);
- per-window colour management (the differences follow the material, not the window).

I cannot tell from here how GDI converts the FP16 desktop to 8 bits. That it disagrees and is the
odd one out is measured.

**Animated square** (`p2-equal`, 64 px, changing colour every 30 ms): the rectangle containing it
was reported changed (731 pixels). The rectangle 200 px to its left was reported changed too (195
pixels), because GDI against float disagrees on blended content there. So the cross-method test
cannot tell "changed" from "blended".

## 4. Is there anything to keep, and what the check costs

- Largest scRGB value 3.0000 (240 nits = SDR white); pixels above SDR white: **0 (0.0000 %)**. Today's
  desktop has nothing an HDR original would add.
- Cost (`p2-cost`, 3 runs each, display on):

| Selection | Device | Duplication | Acquire | Readback (CopySubresourceRegion) | Convert + compare (LUT) | Total |
|---|---|---|---|---|---|---|
| 3440 x 1440 | 121 to 138 | 0.3 | 2.4 to 15.1 | 8.6 to 9.1 | 12.6 | **153 to 162 ms** |
| 800 x 600 | 122 to 124 | 0.3 | 5.8 to 12.5 | 1.1 to 1.3 | 1.1 | **132 to 139 ms** |

The LUT (65,536 half values to 8-bit) builds in 1.0 ms. Close takes 11 to 22 ms.

## 5. Memory

Private bytes: 56 MiB before; 202 to 240 MiB during a full-display check (120 MiB for 800 x 600);
after close **168 MiB without Trim, 80 to 131 MiB with `IDXGIDevice3::Trim`**, unchanged 1 s later.
Trim gives part of it back, not all, as S1 found; only a process exit returns it.

## Verdict on the plan

- **Getting the float frame:** works, with "acquire; if pointer-only, release and acquire again".
  That gave the full image 60 of 60 times, adding 1 to 21 ms, about 125 to 160 ms after the device
  starts. It fails only with the display off. Our overlay and dimming window, made capture-excluded,
  do not appear in it.
- **(a) GDI is not a faithful copy everywhere.** It is exact for opaque 8-bit application content.
  On this HDR display it differs from what Windows' own capture paths show on about 10 % of the
  screen: Mica, acrylic, shadows and the wallpaper, mostly by 1 level but up to 13 on Mica and 142 at
  a few taskbar pixels. DESIGN.md's statement that S1 found GDI exact holds for the test card only.
  The GDI-first design needs that caveat. The frozen overlay may differ slightly from the live
  screen on those surfaces until the float frame replaces it, and the saved picture should come from
  the float frame whenever it is valid.
- **(b) The planned test ("float frame converted equals GDI inside the selection") is not usable.**
  It fails for ever on any selection holding blended content: that is most real selections, and the
  whole display every time. **Replace it with a same-method test:** take a second GDI copy of the
  selection at the moment the float frame arrives (BitBlt, cheap), and compare GDI-at-key with
  GDI-now. Both copies are wrong in the same way, so equality means the screen did not change; the
  controls above gave 0 differing pixels on a static screen. If they are equal, keep the float frame:
  it is the HDR original, and its conversion by the rule is the SDR picture, more faithful than
  GDI. If they differ, keep the GDI copy and say the capture is SDR only. Two caveats:
  - putting up a full-screen overlay can itself change hover states under it (part 2, c), so the
    test can fail when the pointer is over something with a hover effect;
  - the SDR picture then comes from the float frame, not from what was frozen on screen, so it can
    differ from the overlay by those blending levels.
- **Skip the HDR original** when no pixel in the selection is above SDR white (true today: 0).

Not done: the overlay "cannot be told from the live screen" human check; a run with real HDR content;
finding where the 2 black pixels are; confirming the taskbar hover explanation.
