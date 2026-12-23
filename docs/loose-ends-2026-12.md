# Loose ends, December 2026

State on 2026-12-16, after release 0.4.0 and the merge of element detection (`main` at f2b7a77). This is a plan, not work done:
nothing below has been started. Sizes are rough: **S** is under a day of session work, **M** one
to three days, **L** more. "CI" means the `windows-2025` job in [ci.md](ci.md) can check it;
"PC" means it needs the owner's PC (a GPU, a real display, sound, sign-in or eyes).

Settled on 2026-12-16 by the owner's own tests: the Windows-key takeover survives sleep, lock and
an Explorer restart, a real Print Screen press reaches mdcap, and the annotation tools work by
hand. `DESIGN.md` (open question 1, spike S3, Annotating) and `live-batch.md` now say so.

**2026-12-23:** the owner said that things generally work in use and asked for the hand checks
to be marked done; problems get reported as they come up. Every box in `live-batch.md` is ticked
on that word, and items 1.3, 1.7 and section 3 below are closed on the same basis. None of them
was run one by one, and no measurement comes with them. Sections 4, 5 and 7 stay open.

Left out on purpose: everything under "Future, maybe" in `DESIGN.md` and `FEATURES.md`, and new
export formats. The branch `annotation-tools` (an early try, superseded by #30) stays as it is.

## 1. Open pull requests, in the agreed order

Each runs Windows CI once it carries `.github/workflows/ci.yml` and `.github/ci/` from `main`.

| # | Step | Where | Size | Done when |
|---|---|---|---|---|
| 1.1 | **PR #1, toolkit suggestions.** Cherry-pick 1e4bc7b and 95af701 onto `main` (one new file, `docs/toolkit-suggestions-2026-12.md`), then close #1. The branch is 506 commits behind, so a merge is the wrong tool. | CI | S | The file is on `main`; #1 closed. **Done 2026-12-16**, with a status note at the top of the file |
| 1.2 | **PR #31, element detection.** Done: merged into `main` on 2026-12-16 (f2b7a77) with further fixes after 6ca65f2. | | | |
| 1.3 | **Element detection hand checks.** The five new boxes under "Element detection hand checks" in `live-batch.md`: the laptop fixture `live_own_window_control_rectangles` at the merged commit, first-frame timing before and after the merge, outline rates over five real apps, Start menu and notification centre, live mode on a second monitor. | PC | S (owner: about 45 min) | Boxes ticked or marked REVIEW. **Ticked 2026-12-23 on the owner's word** (see the top) |
| 1.5 | **PR #29, settings page: fix the review findings at e5702ae.** ChatGPT Pro: 2 high (Clean now can delete a capture open in the editor; the restore journal keeps every old expected value), 4 medium (takeover conflict gives no warning; owed exports from before the branch never finish or report; a deferred destination is silent; only the screenshot writer tested against the cleaner), 1 to verify (Explorer may normalise `DisabledHotkeys`). z.ai: 2 medium (a hung Windows-settings pass gives no sign and tray clicks queue silently; recording writer names missing from the owned-file list), 3 low (registry read on the tray thread; a draft made before the file existed; tests that must fail with the wiring reverted). The decided limitations stay as decided. | CI | L | Both comments answered item by item; second review finds no medium. **Done 2026-12-16** (84eac9f to 76192c7): every finding fixed or written up in `DESIGN.md` as an accepted gap; three more review rounds, the last with no medium; answered on #29 |
| 1.6 | **PR #29: catch up.** Merge `main` into `settings-ui` (13 ahead, 75 behind, about 12 conflicting files). Do after 1.5, so the fixes are reviewed on the code they were found in, or before it if the conflicts turn out to touch the same files; decide when 1.5 starts. | CI | M | Green on CI. **Done 2026-12-16**: `main` merged in (with element detection and the flaky-test fixes), green on CI, #29 merged |
| 1.7 | **PR #29: live rows.** The laptop live rows for the settings page and one real run of the registry write and its restore (takeover on, off, uninstall path). Takeover ties in with 3.1 below. | PC | M (owner: about 1 h) | Rows recorded in `live-batch.md`. **Closed 2026-12-23 on the owner's word** that things generally work; the registry restore and uninstall path were not run one by one |
| 1.8 | **Release scope after #29.** The first release closed off `mdcap-app clean`, delayed capture and presets (`DESIGN.md`, Release scope). Once #29 lands, decide which of these to open in the next release. | Owner | S | Release scope updated |

## 2. Doc drift found while writing this

| Item | Where | Size |
|---|---|---|
| "Release scope" still lists the tool keys (N, B, Shift+X and others) as doing nothing; since 0.3.0/0.4.0 the six M4 tools have keys that work. "Main window status" says seven annotation tools. Bring both in line with 0.4.0 and its release notes. | CI (docs only) | S |
| Spike S1, S2, S4 and S5 rows still list owner hand checks (frost acrylic, menu under the overlay, elevated window, HDR by eye, ten-minute recordings, click-track tab). Mark which of these the live batch now covers, and which are still open, so the list exists once. | Docs | S |

## 3. Hand checks (PC)

**Closed 2026-12-23 on the owner's word** (see the top): all 39 boxes in `live-batch.md` are
ticked, and the R26 table rows are treated the same way. The groups below are kept as a map of
what the ticks cover, for when a problem report points at one of them.

| # | Sitting | Covers | Size (owner) |
|---|---|---|---|
| 3.1 | **Keys, finish.** Sign out and in with the takeover on; check `open-search`; undo the takeover and confirm Windows owns its keys again. | S3 remainder, `live-batch` Win+Shift+R row (the `open-search` check is not a box and stays listed under S3 in `DESIGN.md`) | 15 min |
| 3.2 | **Recording by eye and ear.** Look and feel, playback in Windows Media Player and Edge, R19c bar and pill at 100, 150 and 250 %, R20 copy to Videos, R21 to R25 trim editor, a browser tab with a click track (S5). | Product route hand checks, hand-check after the machine run | 1 to 2 h |
| 3.3 | **Breaking things.** Tray restart during a take, deadlines with the menu open, killed processes, two builds, start refusals, unplugging a sound device, virtual desktops, elevated and UWP windows, hide-to-tray with Teams, Slack, Discord and Steam. | Product route hand checks | 1 to 2 h |
| 3.4 | **Displays.** Mixed-DPI move between displays; arm D display-off and wake on the reference PC; a flip-model app and real HDR video. | Hand-check after the machine run | 1 h, needs the reference PC |
| 3.5 | **R26 main window and annotation tables.** Run the `main-window-*` and `main-window-annotation-*` rows. Several are scripted (interrupted save, hotkey during handoff, conflict); a session can write the scripts first. | R26 tables | Scripts M (CI can run the pure parts), run 1 to 2 h |

## 4. Never measured (DESIGN.md, Budgets)

| # | Target | How | Where | Size |
|---|---|---|---|---|
| 4.1 | Executables under 6 MB together | Add a step to CI that builds release and records the size of `mdcap.exe` and `mdcap-app.exe`; fail above the target once the number is known. **CI part done 2026-12-16**: the budgets job in [ci.md](ci.md) measures 24.48 MB together, with the encoders; the target leaves them out, so it sets no limit until the size without them is known | CI | S |
| 4.2 | Ten idle minutes at zero processor time | A script that starts the resident and standby child and samples their processor time for ten minutes. The no-GPU standby can run on CI; the warm standby (held device) needs the PC. **CI part done 2026-12-16**: resident 0 ms, no-GPU standby child 15.6 ms (one clock tick) over ten minutes; the warm standby is left for the PC | CI + PC | S |
| 4.3 | Start at sign-in to hotkeys live under 300 ms | Log a timestamp at first successful `RegisterHotKey` against the session's sign-in time; owner signs in three times | PC | S |
| 4.4 | Selection released to clipboard filled, 100 ms for a 3440 x 1440 PNG | Timing in the existing first-frame profile | PC | S |
| 4.5 | Muxer output in real players | The FFprobe tests already run on CI; the open part is playing the matrix in Windows Media Player, Edge and VLC | PC | S (owner: 20 min) |
| 4.6 | Ten-minute recordings at 143 frames a second (AV1, HEVC, H.264) | S4 remainder; HEVC dropped 360 frames in one minute | PC | 30 min per codec |

## 5. Work marked in progress

| # | Item | Needs | Size |
|---|---|---|---|
| 5.1 | **Overlay speed against idle memory** (standby child holds the GPU device, duplication and a copy of each HDR output). Check what is on `main` against the decision of 2026-12-05, finish what is missing, keep the GDI rebuild as the fallback. | Code CI, measurement PC (live arm D: long gaps, display waking at the key, games, video, a still real desktop) | M to L |
| 5.2 | **Recording source** (Windows.Graphics.Capture or duplication), marked "Pending, decided from the step-0 measurements". Collect those numbers and decide. | PC numbers, then owner | S once measured |

## 6. Flaky tests (CI)

**Done 2026-12-16.** Each had a cause and is fixed, one of them in the pacer itself; fifty runs
of the `mdcap-app` suite on the runner went from 42 failures across five tests on `main` to none.
Causes, fixes and the counts are in [ci.md](ci.md) under "Flaky tests, fixed on 2026-12-16".

## 7. Decisions only the owner can make

- Accept or reject the memory cost of the held HDR copy: about +79 MiB graphics memory and +39 MiB
  private per 3440 x 1440 HDR output (5.1).
- The recording source, once 5.2 has numbers.
- What to open in the next release after #29 (1.8).
- The other open questions in `DESIGN.md` keep their assumed answers unless the owner changes
  one; none blocks the items above. The ones closest to real use: 2 (signing and UI access),
  9 (restart after a crash), 21 (native tray menu), 22 (hover under the overlay).

## Suggested order

1. 1.1 (PR #1) and 6 (flaky tests) in parallel; 4.1 alongside, it is small.
2. 1.3 (element detection hand checks): closed 2026-12-23 on the owner's word.
3. 1.5 and 1.6 (settings fixes and catch-up), then 1.7 together with 3.1 (both closed 2026-12-23 on the owner's word).
4. 2 (doc drift) any time; best after #29 lands, since that changes Release scope.
5. Sittings 3.2 to 3.5 are closed (2026-12-23). The PC measurements 4.2 to 4.6 remain, in
   whatever order suits; a session can prepare the scripts for 4.2 to 4.4 first.
6. 5.1 and 5.2 last, since they need the most PC time and the owner's decisions in 7.
