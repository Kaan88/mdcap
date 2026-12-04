# Spike S3: taking PrtSc, Win+Shift+S and Win+Shift+R with RegisterHotKey

PC: Windows 11 Pro 26H2, build 26300.9974 (read on this PC). Snipping Tool
(Microsoft.ScreenSketch) 11.2609.15.0 installed (read on this PC).

Every claim carries one label:
**[read]** read on this PC, **[tested]** tested on this PC, **[memory]** from memory, unverified.

Nothing on the system was changed. No registry writes, no Explorer restart, no input sent.

## Short answer

- Win+Shift+S, Win+Shift+R, Win+S and Win+R can't be registered today. Each fails with
  `0x80070581 Hot key is already registered` **[tested]**.
- PrtSc and Ctrl+Shift+PrtSc register without error today, even though the "Print Screen opens
  screen capture" setting is at its Windows default **[tested]**. Registering without error does
  not show that our program gets the key when PrtSc is pressed. That was not tested, because no
  input could be sent.
- The program itself is done and idles at zero cost. Over 60 s, `watch` used 0 processor time,
  with about 2.4 MiB private bytes **[tested]**.
- Only the owner can finish the S3 test, because it needs a registry change and an Explorer
  restart (checklist at the end).

## probe output from this PC

```
probe: RegisterHotKey (MOD_NOREPEAT), unregistered at once
  PrtSc              OK (free)
  Win+Shift+S        REFUSED: 0x80070581 Hot key is already registered.
  Win+Shift+R        REFUSED: 0x80070581 Hot key is already registered.
  Ctrl+Shift+PrtSc   OK (free)
  Win+S              REFUSED: 0x80070581 Hot key is already registered.
  Win+R              REFUSED: 0x80070581 Hot key is already registered.
```

The probe can't tell which process holds the refused keys. That it is Explorer is **[memory]**.

## Current values on this PC

| Value | Value now |
|---|---|
| HKCU\…\Explorer\Advanced `DisabledHotkeys` | absent **[read]** |
| HKCU\Control Panel\Keyboard `PrintScreenKeyForSnippingEnabled` | absent **[read]**. When it is absent the setting is on (PrtSc opens Snipping Tool) **[memory]** |
| HKCU\Software\Policies\…\Explorer `NoWinKeys` / `DisabledHotkeys` | absent **[read]** |
| `ms-screenclip` UserChoice ProgId | `AppXfeq5vwnakrw6cy02kzhq8ekhhsremh62` = Snipping Tool, with a `Hash` value and a `UserChoiceLatest` copy **[read]** |

## Route (a): `DisabledHotkeys`

- explorer.exe on this PC contains the UTF-16 string `DisabledHotkeys` **[read]**, so this build
  still reads the value.
- The value is a REG_SZ. Each character names one key, and Explorer then skips **every** Win+
  combination it would register on that key. So `SR` frees Win+S, Win+R, Win+Shift+S,
  Win+Shift+R and any other Win+…+S or Win+…+R that Explorer owns **[memory]**. It works one letter
  at a time and cannot pick out modifiers. For keys that are not letters, the character is the
  one whose code equals the key's virtual-key code **[memory]**.
- Explorer reads it only when it starts, so it takes effect after an Explorer restart or a new
  sign-in **[memory]**.
- **Unknown, and the point of the owner test:** whether Win+Shift+S and Win+Shift+R on this build
  are still registered by Explorer's own hotkey table. If they are not (for example if they are
  held by a separate shell component), then `SR` frees only plain Win+S and Win+R, and the probe
  will still refuse the Shift versions.
- What mdcap then has to provide itself:
  - **Win+R → Run dialog.** The CLSID `{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}` is "Run..." with
    method `FileRun` **[read]**. `explorer.exe shell:::{2559a1f3-…}` opens it **[memory]**
    (subcommand `open-run`, not run). The same thing is available as `IShellDispatch::FileRun`
    over COM **[memory]**.
    **The GUID in the brief, `{2559a1f2-…}`, is "Windows Security" (`WindowsSecurity`, the
    Ctrl+Alt+Del screen), not Run** **[read]**. Do not use it.
  - **Win+S → Search.** `{2559a1f8-…}` has method `SearchCommand` **[read]**
    (subcommand `open-search`, not run). Whether it opens the Windows 11 Start search panel is not
    known. `search-ms:` is handled by `Explorer.exe /separate,/idlist,…` **[read]**, which opens an
    Explorer search window, not Start search. `ms-search:` is a registered protocol with no
    `shell\open` command in HKCR **[read]**, so its handler is unknown.
  - If neither opens Start search, mdcap's Win+S would differ from the Windows one. The owner can
    test this with `open-search` and `open-run`.

## Route (c): the `ms-screenclip:` handler

- `ms-screenclip` is declared by Snipping Tool's AppxManifest as a `windows.protocol` **[read]**.
- The user's choice of handler is stored with a `Hash` **[read]**. Windows rejects or resets a
  choice written by a program without a valid hash, so mdcap cannot become the default by itself
  **[memory]**. The owner would have to pick mdcap in Settings > Apps > Default apps, or remove
  Snipping Tool.
- That Win+Shift+S (and Win+Shift+R, with a recording argument) makes the shell open an
  `ms-screenclip:` link instead of starting Snipping Tool directly **[memory]**.
- Costs: every capture starts a process, which forwards to the resident mdcap. The delay is not
  measured, but it is probably tens of milliseconds, which eats into the 30 ms "pixels held"
  budget. An update to Snipping Tool may reset the choice **[memory]**.
- Not tested: it needs a protocol registration and a manual default-app choice.

## Print Screen

- The setting is "Use the Print screen key to open screen capture". Its value name appears in
  SettingsHandlers_nt.dll and SettingsEnvironment.Desktop.dll **[read]**.
- RegisterHotKey(PrtSc) already succeeds with the setting at its default **[tested]**. The shell
  handles PrtSc outside the RegisterHotKey table **[memory]**, so both mdcap and Snipping Tool may
  react to one press. Turning the setting off (value `0`) avoids that. It is a per-user value that
  the Settings page also writes, and it may need a sign-out **[memory]**.

## The `watch` program

- A hidden top-level window (never shown) is used instead of a message-only window, because
  message-only windows do not receive broadcasts, and both `TaskbarCreated` and
  `WM_POWERBROADCAST` are broadcasts **[memory, documented behaviour]**.
- It logs `WM_HOTKEY`, power suspend and resume, every WTS session event, and `TaskbarCreated`.
  On resume, unlock and TaskbarCreated it drops all the keys, takes them again and logs each
  result.
- The log goes to the console and to `s3-watch.log` in the current folder.
- Idle cost: `measure 60` runs `watch` as a child process and samples GetProcessTimes and
  GetProcessMemoryInfo before and after 60 s **[tested]**:
  ```
  kernel time: 156250 -> 156250 (100 ns units), delta 0
  user time:   0 -> 0 (100 ns units), delta 0
  private bytes: 2496 KiB -> 2404 KiB
  working set:   11060 KiB -> 11008 KiB
  ```

## Recommendation

1. **PrtSc:** turn the setting off and register PrtSc. This route is ready now. The owner needs to
   confirm with `watch` that a press reaches mdcap and no longer opens Snipping Tool.
2. **Win+Shift+S / Win+Shift+R:** route (a), if the owner test shows that `DisabledHotkeys=SR`
   frees both Shift versions. mdcap then registers Win+S and Win+R as well and gives them back with
   `open-search` and `open-run`. Ship this only if `open-search` really opens Start search.
   Otherwise the owner loses part of plain Win+S.
3. If (a) does not free the Shift versions, or Search can't be given back properly, use (c) as the
   fallback and accept the process start per capture. Alternatively, ship different default keys.

## Side effects of route (a) + PrtSc setting

- Explorer no longer handles any Win+S or Win+R combination. While mdcap is not running,
  **Win+S and Win+R do nothing**. They come back only after undo and an Explorer restart.
- Applying and undoing each need an Explorer restart (taskbar and open Explorer windows flicker or
  close) or a sign-out.
- With PrtSc turned off for Snipping Tool and mdcap not running, PrtSc does the old thing: it puts
  the full screen on the clipboard **[memory]**.
- These are per-user (HKCU) values. No elevation is needed, and other users are not affected.
- mdcap's uninstaller must restore both values.

## Owner checklist (run by hand, in `spikes\s3-keys`)

Build: `cargo build --release`. The exe is `target\release\s3-keys.exe`. Use one folder for every
step, because the backup file and the log are written to the current folder.

1. `s3-keys plan-takeover`: read what will change (two HKCU values) and how to undo it.
2. `s3-keys apply-takeover`: saves the old values to `s3-takeover-backup.txt`, then sets
   `DisabledHotkeys=SR` and `PrintScreenKeyForSnippingEnabled=0`.
3. Restart Explorer: Task Manager > Windows Explorer > Restart. Signing out and in is better,
   because it also covers the PrtSc setting and the "after sign-in" case.
4. `s3-keys probe`: note which keys are now `OK (free)`. **Key question:** are Win+Shift+S and
   Win+Shift+R free?
5. `s3-keys open-run` and `s3-keys open-search`: does each open the Run dialog and Start search?
6. Start `s3-keys watch` in a terminal and leave it running. Press PrtSc, Win+Shift+S,
   Win+Shift+R, Ctrl+Shift+PrtSc, Win+S and Win+R. Each should log `HOTKEY …`, and Snipping Tool
   should not open.
7. With `watch` still running:
   - **Sleep** (Start > Power > Sleep), wake, and press the keys again. Expect `power: resume` and
     a re-check showing `held`.
   - **Lock** (Win+L), unlock, and press the keys again. Expect `session: unlock` and the re-check.
   - **Explorer restart** (Task Manager). Expect `TaskbarCreated` and the re-check, then press the
     keys again.
   - Optional: sign out and in, then start `watch` again (covers "after sign-in").
8. Close `watch` with Ctrl+C. Keep `s3-watch.log` for the report.
9. `s3-keys undo-takeover`: restores the saved values (deletes values that were absent before), then
   restart Explorer or sign out. If the backup file is lost, run:
   `reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced" /v DisabledHotkeys /f`
   and
   `reg delete "HKCU\Control Panel\Keyboard" /v PrintScreenKeyForSnippingEnabled /f`.
10. `s3-keys probe` again. Expect the same output as above.
