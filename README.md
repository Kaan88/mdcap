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
a new installation starts with that on. While Hub manages mdcap, updates come
through Hub.

See the [beta release notes](docs/release-notes/0.1.0.md) and the
[release guide](docs/RELEASE.md).

## CI

Every push to any branch builds and tests the workspace on GitHub's `windows-2025`
runner, including a real GDI screenshot of the runner's desktop. Recording needs a GPU
and stays with the [live batch](docs/live-batch.md). See [docs/ci.md](docs/ci.md).

## Hub

This app is installed and updated by Hub (`Kaan88/mdhub`). What a release, the installer and the exe
must do for that is in https://github.com/Kaan88/mdhub/blob/main/docs/COMPLIANCE.md. Before changing
the release workflow, the installer, the exe's version resource or `tools/write-hub-txt.ps1`, read it.
