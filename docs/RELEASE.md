# Cutting a Windows release

Use an x64 Windows build machine with the Rust MSVC toolchain, Visual Studio
Build Tools with the Windows SDK (`rc.exe`), and Inno Setup 6. Install NASM for
the Windows AVIF decoder tests. The build reads
both executable versions from Cargo, links the Visual C++ runtime statically
and embeds the owner's icon at `packaging/windows/mdcap.ico`.

## Build and verify

1. Set the workspace version in `Cargo.toml`, refresh `Cargo.lock` with a
   Cargo build, and write `docs/release-notes/<version>.md`. Put a one-line
   summary immediately after the heading for Hub.
2. Run the workspace tests and Clippy. Keep the default Cargo target directory.
3. From the repository root, build and assemble the release.

   ```powershell
   ./scripts/release.ps1 -Version 0.1.0 -Repo Kaan88/mdcap
   ```

4. In `dist/`, check the setup EXE, portable ZIP, release notes, `hub.txt`
   and `SHA256SUMS`. The ZIP should contain `mdcap.exe`, `mdcap-app.exe`,
   `README.txt` and `THIRD-PARTY-NOTICES.txt`. Compare the manifest's setup hash and byte count to
   the actual file. Compare the manifest shape with Hub's checked-in setup
   samples. The script verifies normal and delay-load imports with
   `dumpbin /imports`. It requires `RUSTFLAGS` and
   `CARGO_ENCODED_RUSTFLAGS` to be unset. It cleans the release builds of both libwebp bindings
   before rebuilding the locked vendored C sources. [Hub manifest rules](https://github.com/Kaan88/mdhub/blob/main/docs/COMPLIANCE.md)
5. Test on a separate Windows 11 laptop. Cover interactive and silent first
   install, silent updates with the resident idle and already stopped, the
   startup task checked and unchecked, and install/uninstall attempts
   during an active capture or recording. Check editor exports, recovery,
   elevated Setup, Windows key restoration and data preservation. Test the
   Media Foundation warning on Windows N.

For an offline build, run `cargo vendor --locked --versioned-dirs vendor`
while online. Append the source replacement configuration that Cargo prints
to the existing `.cargo/config.toml` alongside the archived workspace and
`vendor/`. Keep the x64 static CRT setting in that file.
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
  the installing account. Before that it waits up to 12 seconds for what a quit
  does not end (windows, a recorder, other instances and sessions) and asks
  nobody while any of it is left, so a refused Setup changes nothing. Quit any
  same-account copies in other sessions if they prevent an update. The wait also covers detached editors, recorders
  and completion workers. Setup and uninstall abort if that check fails.
  Both executables share the launch gate, and Setup holds it exclusively
  across file replacement. Hub delegates maintenance to Setup. The window's
  guarded close remains available if it receives a Windows close request.
  Only an acknowledgement to Setup from the resident at the install path
  is remembered across retries. Elevated Setup logs and skips restart.
- Uninstall restores saved Windows key settings through `--restore` if a
  takeover backup exists. It lends the restore command its exclusive gate.
  Manual takeover and restore acquire the shared gate. Restore leaves
  Explorer running. Sign out and back in to reload the shell settings.
- Uninstall preserves the capture library, settings and exported captures.
  Local data lives in `%LOCALAPPDATA%\mdcap`.

## The application's own updater

A published release is what installed copies offer. `mdcap-app` reads `hub.txt` from the newest
regular release and runs the Setup it names, with its silent arguments, when the user presses
"Restart to update" (`DESIGN.md`, Updating). So, beside Hub's rules:

- The tag is `v<version>` and the Setup is an asset of that tag, named in `windows-x86_64.setup`.
  The updater refuses any other address.
- `windows-x86_64.setup.scope` stays `user`, and `windows-x86_64.uninstall` stays the key under
  "Installer identity and behavior". Another value reads as damaged information in every
  installed copy.
- Setup keeps answering 7 when mdcap is busy, and restarts a resident that it stopped.
- Do not rename or replace the assets of a published release: a copy that has read the manifest
  downloads the address and checks the hash it saw.

Copies up to 0.5.0 have no updater. Hub or a hand-run Setup brings them to the first version that
has one, where the check at the start is undecided until the user answers it in Settings.

## Publish by hand

The release script assembles files and prints a `gh release create` command.
After the artifacts pass the laptop checks, the release owner can tag the
tested commit as `v<version>`, push the tag to `Kaan88/mdcap`, and run that
command from the repository root. Upload `hub.txt` and the notes under their
exact generated names. Use plain numeric versions for betas, starting at
`0.1.0`, because Hub compares the executable's fixed numeric version. Put
the beta label in the title and notes.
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
