# Toolkit suggestions, 2026-12

> **Status on 2026-12-16 (release 0.4.0).** Written on 2026-12-06 against the M1 code and brought
> to `main` by cherry-pick from PR #1, whose branch shared no history with `main`. Still true:
> mdcap pins toolkit `dc78d37` (now three crates, `Cargo.toml:16-18`), and the updater is not
> written; releases install through mdhub. The `DESIGN.md` line numbers below are those of 2026-12-06 and have moved: the
> two-executable swap is now near "the updater swaps two files", the toolkit pieces list near
> "`single` (one instance), `updater`", the installer as open question 10 and M6 in Milestones.
> The two suggestions still stand for when the updater is built.

## 2026-12-06: pieces merged in f24bc83..010ac7e

Toolkit main 010ac7e (merge of #311); pieces read from the merged PR bodies, `docs/CATALOGUE.md` and `docs/features/*.md` of markdown-shared-rs. mdcap pins dc78d37 (`Cargo.toml:16-17`, main of 2026-12-04), which is older than every piece below, so each needs a re-pin; one bump covers all. mdcap is at M1 and the updater (milestone M6) is not written yet, so the places below are the design's, not code. Nothing was built or run here.

| Where | Piece | Toolkit PR / commit | What it fills | Effort |
|---|---|---|---|---|
| `DESIGN.md:761-763` ("the updater swaps two files instead of one"), `:978` (`updater` in the list of toolkit pieces to use as it is), `:1169-1170` (decision 10: "the toolkit's updater against GitHub releases"), `:1112` (M6) | `mdshared_app::updater::Guarded` (`Guarded::new(app, files)` with the companion in `Files`, `spawn_install`, `clean_up`, `restore_engine`), CS19 | #309 | The design ships two executables, the resident `mdcap.exe` and `mdcap-app.exe`, and swaps both in one update. CS19 is built for that shape: one permanent lock beside the main executable covers staging, swap, rollback and cleanup of the companion, and companion recovery re-checks that the companion is still missing after downloading it. Build the updater on `Guarded` from the start, with `mdcap.exe` as the main file and `mdcap-app.exe` as the companion. Because the resident and each `mdcap-app` role are separate processes that could both reach the install directory, the lock is the thing that keeps them apart; the typed `Busy`, `InstallerRequired` and `InstallationChanged` results give the notice text. | M (at M6) |
| `DESIGN.md:761-767` and `:965` (the resident `mdcap.exe` is a tray process that stays running all day), `Cargo.toml:16-17` | One-step Windows executable replace (CS20, `selfupdate::swap_in`) | #310 | The file an update has to replace is the one that is running: the resident is always up, so a plain rename over it fails (the probe in the CS20 note measured Win32 error 5 over a running executable's sole name). The new swap makes a hard-linked `.old` and renames the staged file over the installed name in one operation, so the path stays present with the old process alive, and the update can be offered without first closing the resident. Both `Guarded` and unguarded updates use it. It needs the target to allow delete sharing: check that the resident's image and its single-instance handle do not open the file without it. | S (comes with the bump and the updater) |

### Porting (mdcap is Windows-only; Linux is a stated non-goal, `DESIGN.md:81`, and only "later, behind interfaces", `FEATURES.md:21`, `DESIGN.md:1120`)

Short, and only where a new piece is real:
- Updater swaps: an AppImage build would update through the same shared `updater::install`, which takes the Linux `RENAME_EXCHANGE` swap (#311) with no change; macOS would use the bundle swap with `exchange-required`.
- `host::run_gtk` (#306) gives GTK3 on the toolkit host's UI thread, but only on X11 and XWayland: native Wayland has no child windows (#303) and the toolkit declines it. Screen capture and the frozen overlay are the app's own `mdcap-capture` crate and would need a Wayland path of their own (portals) that no new piece provides. The child-window pieces (#305, #308) have no use here, since mdcap embeds no webview or native child.

Not suggested: TK-23c/d, TK-26 to TK-29, `Focus::new_indexed` and `SmoothScroll::shift_by` have no surface in the code at M1 (no secret field, long selectable text, text area inside a scrolling pane, grouped combo or search results card exists yet); revisit when the library search and the editor are built.
