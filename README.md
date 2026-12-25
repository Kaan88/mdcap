# mdcap

mdcap is a screenshot and screen-recording tool for Windows 11 x64. Start
`mdcap.exe` from the Start menu or the portable folder. It keeps the hotkeys
and tray menu ready and launches `mdcap-app.exe` for capture, recording and
editing.

Choose **Record** in the tray or press the configured recording key
(`Win+Shift+R` by default). Choose a region, window or display in the picker.
Stop from the recording controls, tray or recording key. mdcap saves the
clip, copies it to **Videos\Screen Recordings** and opens the trim editor.

The Windows 11 x64 build includes its Visual C++ runtime. The capture library
and local state are in `%LOCALAPPDATA%\mdcap`. The optional hotkey table is
`%APPDATA%\mdcap\keys.txt`. Uninstall preserves those files and exports.

Settings ▸ Updates looks for a newer release on GitHub and installs it when you
press its button. mdcap looks by itself when it starts only if you say so there;
a new installation starts with that on.

See the [beta release notes](docs/release-notes/0.7.0.md) and the
[release guide](docs/RELEASE.md).

## Sharing

- In Settings > Screenshots > After a screenshot, choose **Automatically copy screenshots**
  to copy a region on release, a window or a full screen without the toolbar or thumbnail.
  Esc cancels before selection. The library and folder-copy rules still apply. A key can
  override this choice; **Annotate in place** remains the default.
- In a recording's **More** menu, **Export a chat copy** converts the kept pieces locally
  to an SDR MP4 (H.264 avc1, 8-bit 4:2:0, up to 1920 × 1080, 30 fps, AAC when present).
  It uses the regular export destination and never replaces the original. Ordinary Export
  remains lossless. Chat export needs space for temporary files and FFmpeg with libx264,
  AAC and, for HDR, zscale and tonemap. Set `MDCAP_FFMPEG` to the absolute path of a
  trusted ffmpeg.exe before launching, or use the Shutter Encoder installation under
  Program Files or Program Files\ffmpeg\bin. Nothing is downloaded or uploaded.

## HDR desktop captures with Windows HDR Gamma (`dwm_eotf_rs`)

On HDR displays, mdcap normally uses sRGB when converting floating-point
captures to SDR. If Windows HDR Gamma (our `dwm_eotf_rs` fork) reports a gamma
patch for the current DWM process (with unit brightness), mdcap uses that gamma
instead. SDR displays and HDR10 recording are unchanged. SDR display recordings
follow HDR mode and patch changes during a take.

If Auto gets it wrong, set the per-user `CaptureCurve` override (no admin needed):

| Mode | PowerShell |
|---|---|
| Auto (default) | `reg delete HKCU\Software\mdcap /v CaptureCurve /f` |
| sRGB | `reg add HKCU\Software\mdcap /v CaptureCurve /t REG_DWORD /d 1 /f` |
| Gamma 2.2 | `reg add HKCU\Software\mdcap /v CaptureCurve /t REG_DWORD /d 2 /f` |

The curve applies to the entire HDR display, so native HDR or unpatched apps
on that display can differ in SDR exports. Brightness overrides in dwm_eotf_rs
have not been calibrated for capture. GDI-only scrolling capture is unchanged:
it cannot recover highlights that are already clipped in Edge.

## CI

Every push to any branch builds and tests the workspace on GitHub's `windows-2025`
runner, including a real GDI screenshot of the runner's desktop. Recording needs a GPU
and stays with the [live batch](docs/live-batch.md). See [docs/ci.md](docs/ci.md).
