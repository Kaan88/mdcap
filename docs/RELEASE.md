# Cutting a Windows release

Use an x64 Windows build machine with the Rust MSVC toolchain, Visual Studio
Build Tools with the Windows SDK (`rc.exe`), and Inno Setup 6. The build reads
both executable versions from Cargo and embeds the icon at
`packaging/windows/mdcap.ico`. Replace that file when the final logo is ready.

## Build and verify

1. Set the workspace version in `Cargo.toml`, refresh `Cargo.lock` with a
   Cargo build, and write `docs/release-notes/<version>.md`. Put a one-line
   summary immediately after the heading for Hub.
2. Run the workspace tests and Clippy. Keep the default Cargo target directory.
3. From the repository root, build and assemble the release.

   ```powershell
   ./scripts/release.ps1 -Version 0.1.0-beta.1 -Repo Kaan88/mdcap
   ```

4. In `dist/`, check the setup EXE, portable ZIP, release notes, `hub.txt`
   and `SHA256SUMS`. The ZIP should contain `mdcap.exe`, `mdcap-app.exe`
   and `README.txt`. Compare the manifest's setup hash and byte count to
   the actual file. Compare the manifest shape with Hub's checked-in setup
   samples. [Hub manifest rules](https://github.com/Kaan88/mdhub/blob/main/docs/COMPLIANCE.md)
5. Test on a separate Windows 11 laptop. Cover interactive and silent first
   install, silent updates with the resident idle and already stopped, the
   startup task checked and unchecked, and install/uninstall attempts
   during an active capture or recording. Check editor and recovery work,
   Windows key restoration, and the capture deletion checkbox. Test the
   Media Foundation warning on Windows N.

For an offline build, run `cargo vendor --locked --versioned-dirs vendor`
while online. Save the source replacement configuration that Cargo prints
to `.cargo/config.toml` alongside the archived workspace and `vendor/`.
Extract it on the offline machine and use
`cargo build --offline --release --locked -p mdcap -p mdcap-app`.

## Installer identity and behavior

- Stable AppId `{F4461865-8F2D-44DD-9603-B7F0EB28112D}`. Hub's uninstall key
  under HKCU is `{F4461865-8F2D-44DD-9603-B7F0EB28112D}_is1`. Keep the AppId
  and default location `%LOCALAPPDATA%\Programs\mdcap` stable.
- The sign-in task writes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\mdcap`.
  Uninstall removes the value. The beta uses this task for sign-in startup.
- Setup uses `mdcap.exe --quit --wait` to ask the resident in its own session
  to quit if idle and wait up to 12 seconds for both executable names under
  the installing account. Quit any same-account copies in other sessions if
  they prevent an update. The wait also covers detached editors, recorders
  and completion workers. Setup and uninstall abort if that check fails.
- Uninstall restores saved Windows key settings through `--restore` if a
  takeover backup exists. The command writes the registry and leaves
  Explorer running. Sign out and back in to reload the shell settings.
- Uninstall keeps the capture library and settings by default. The interactive
  checkbox deletes `%LOCALAPPDATA%\mdcap\library` when selected. Settings
  and copies already exported to Pictures or Videos are kept.

## Publish by hand

The release script assembles files and prints a `gh release create` command.
After the artifacts pass the laptop checks, the release owner can tag the
tested commit as `v<version>`, push the tag to `Kaan88/mdcap`, and run that
command from the repository root. Upload `hub.txt` and the notes under their
exact generated names. Keep the beta suffix in the tag and asset versions.
For Hub's `releases/latest` URL, publish as a regular GitHub release marked
`--latest`. GitHub's draft and prerelease flags hide a release from that URL.

The Hub owner needs to add `mdcap` to Hub's compiled catalog with repo
`mdcap`, folder `mdcap`, the uninstall key above, launcher `mdcap.exe`,
wait list `mdcap.exe,mdcap-app.exe` and `setup_closes_app = true`.
`-Repo` can select another public release repository under `Kaan88`. Hub's
catalog must name that repository because it validates asset URLs against it.

Keep the local copy of `tools/write-hub-txt.ps1` in sync with Hub. Record the
upstream commit in the first line and run it in-process so PowerShell passes
its file metadata as objects.
