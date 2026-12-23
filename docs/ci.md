# Continuous integration

`.github/workflows/ci.yml` runs on GitHub's `windows-2025` hosted runner (Windows Server
2025, build 26100). `windows-2022` is below the app's build 22000 minimum. mdcap is
Windows-only, so there are no Linux or macOS jobs.

## When it runs

- On a push to any branch of this repository, and on demand from
  **Actions > CI > Run workflow**. A pull request shows its branch's push run.
- A newer push to the same branch cancels the older run.
- A branch gets these runs once it carries `.github/workflows/ci.yml` and `.github/ci/`.
  Merge or cherry-pick them from `main` (or from `ci/windows-2025` until that is merged).

## Check job (required)

About 20 minutes with a warm cache. In order:

1. `cargo fmt --all --check`
2. `cargo clippy --workspace --all-targets --locked -- -D warnings`. The toolchain is the
   current stable, so a new clippy lint can turn the job red without a code change.
3. `cargo build --workspace --all-targets --locked`
4. `cargo test --workspace --locked --no-fail-fast`, with `CARGO_TERM_COLOR=never`.
   `dtolnay/rust-toolchain` sets it to `always`, and the release checks
   (`crates/mdcap/tests/release_checks.rs`) parse plain `cargo tree` output through
   `scripts/release-dependencies.ps1`.
5. FFmpeg from Chocolatey, then every ignored test in `.github/ci/runner-tests.csv`,
   one at a time through `.github/ci/ignored-tests.ps1 -Strict`. A failure, a timeout,
   or a test that prints `SKIP` fails the job.

The runner's desktop is interactive, so the strict list really captures the screen:

- `mdcap-capture --test screenshot`: shows two topmost windows of known colours, copies
  the virtual desktop with `Capture::take` (GDI BitBlt), and checks every pixel under each
  window. The copy is uploaded as the `ci-screenshot-and-logs` artifact.
- The live window-centre rule, the desktop snapshot at a given pointer place, two recorder
  reservation tests, the retarget-after-close window test, the missing-encoder error on
  WARP, export and the six FFprobe tests in `mdcap-mux`, and the symbolic-link retention
  test (the runner is elevated).

- `mdcap-app --test capture_modes` runs the program itself on that desktop with a scripted
  overlay: a two-second delay, a preset from its digit and from a key row (also quiet, placed
  with `Enter`), a freeform outline,
  and the pointer shown with `P` (a stand-in picture, because the runner has no mouse and shows
  no pointer; reading the system's own is not proved there). Each test reads the library's picture and the exported file
  back. They run without the GPU, the clipboard and any registered key, so they prove the
  capture, the aiming rules and the files, and not the pill's looks, `Esc` during a countdown or
  a hand on the mouse.

- `mdcap-app --test pins` runs the pin process on that desktop with drawn pictures and synthetic
  input (`SetCursorPos`, `SendInput`): a pin lies exactly over its capture, two commands share one
  process, drag, wheel, the button that lets the mouse through and the tray's order that takes it
  back (by Windows' own hit test), `Esc` for the pin under the pointer only, a double click that
  ends the process with its last pin when its button comes up, and the active window unchanged by
  all of it. A keyboard hook installed before the pin's proves that nothing of an `Esc` that
  closed a pin gets past it. Screen copies prove the exclusion and that the setting switches it
  live, and the overlay's own window edges that an excluded pin hides none. Restarts prove what
  comes back, also after a run whose settings could not be read, and that a closed pin and a
  deleted capture do not. The menu closes on `Esc` and on a press elsewhere, and its last item
  closes the pins. A scripted overlay pins with `Ctrl+P`. The other menu items, Save as, more than
  one display and other scalings are not covered.

- Text recognition: the runner's Windows has the English (en-US) recognition language, measured
  on 2026-12-23. `mdcap-app --test recognise` draws interface text, reads it through the real
  helper process and checks the words, their places and the one e-mail address in it, and does the
  same with selections one text line (20, 24 and 30 pixels) high;
  `mdcap-recognize` reads its own fixture in the process; and a third opens the real overlay
  over the runner's desktop with a page of its own, reads it with the overlay's `Ctrl+T` event,
  copies a dragged range, covers the address and checks that no window of ours was activated.
  They are `#[ignore]` for PCs without that language and fail here if it ever goes missing.

- Pins and an update: `mdcap-app --test pins` runs `mdcap --quit --wait`, which Setup runs before it
  replaces anything, while a pin is on the screen. The pin's process ends, the launch gate is free,
  and the pin comes back with "Bring pins back at start" on and not with it off. With another process
  of mdcap open, which stands for a window, it answers busy and the pin stays, without a tray
  program and with the real one and its standby child, which stays too. The test ends every
  mdcap of the account, so it does nothing outside a hosted runner.
- Screen readers: `mdcap-capture` `spoken::tests` opens a notice, listens to UI Automation as a reader
  does, and gets the event with the new words from a window that is a status bar with a polite live
  setting, which is gone again when the window goes. The thread that
  announces starts only where Windows says that something listens, which it does on the runner. `shot::annotate::spoken::tests` reads the overlay's window names back while its state
  changes, and the scrolling test does the same for its bar and its result. No reader runs.
- The updater asks GitHub for the newest release twice, once through the library and once through
  `mdcap-app update --check` in a profile of its own (`mdcap-update` `http::tests`,
  `mdcap-app --test update`). They need the network and a published release that carries `hub.txt`.
- Scrolling capture: `shot::scroll::tests::live_scrolling_joins_the_screen_without_taking_focus`
  opens the real overlay over a window of the test's own, starts the capture, scrolls that window
  and joins what the screen shows, once by hand and once with the automatic mode's wheel messages.
  The stored page must equal the window's page in every pixel, with the bar lying over the region
  in the second run, so it also proves that mdcap's windows are left out of the copies. It checks
  that `Esc` leaves nothing behind, that the page is in the library before it is copied, and that
  no window of ours was activated. `mdcap-app --test capture_modes` presses `S` in the program
  itself. Keys, the system clipboard, other programs' windows and smooth scrolling are not covered.

Columns of `runner-tests.csv` are those of `scripts/live-batch-tests.csv`. Add a row
only for a test that passes on the runner without printing `SKIP`.

## Live job (informational)

Runs on `main` and on demand only. It installs FFmpeg and a virtual audio endpoint
(`LABSN/sound-ci-helpers`), then runs each cargo test row of
`scripts/live-batch-tests.csv` that is not excluded once, with a two-minute limit per
test, and writes a pass / skipped /
fail / timeout table to the job summary. It never fails the workflow.

## What the hosted runner cannot test

Measured on 2026-12-12:

- **Recording.** The recorder stops at `D3D11CreateDevice` (0x887A0004): the runner has no
  hardware Direct3D 11 device, and no hardware H.264 MFT (`NoEncoder(H264)`).
- **Window capture through Windows Graphics Capture** fails with 0x80070057.
- **Desktop duplication and HDR.** The `warm` tests and the real WGC conversion test pass
  only by printing `SKIP`.
- Recorder audio, editor playback and the codec rows follow from the above.

These still need the live batch on a real PC ([live-batch.md](live-batch.md)).
Ordinary tests that need hardware D3D11 skip themselves on the runner, so a green run
does not cover them either.

## Budgets job (informational until the numbers are in)

Runs on every push, beside the check job. It builds `mdcap.exe` and `mdcap-app.exe` the
way `scripts/release.ps1` does (`cargo build --release --locked -p mdcap -p mdcap-app`,
without the release build id) and runs `.github/ci/budgets.ps1`, which measures two rows
of the Budgets table in `DESIGN.md`:

- **Executables under 6 MB together.** The size of both release executables.
- **Ten idle minutes at zero processor time.** It starts the resident as a named test
  instance (`--instance ci-budgets`, with its own library, keys file and log, so a real
  installation is left alone), waits for the standby child, lets start-up settle for 30
  seconds, then samples the processor time and private memory of the resident and every
  child before and after ten idle minutes. It quits with `--quit` and kills whatever is
  left.

The table goes to the job summary, and `budgets.json` plus the resident's log to the
`budgets` artifact. On the runner the standby child is the no-GPU one, because the runner
has no hardware Direct3D 11 device; the warm standby that holds a device needs the PC.

First run, 2026-12-16: `mdcap.exe` 1.20 MB and `mdcap-app.exe` 23.28 MB, 24.48 MB
together. The target in `DESIGN.md` leaves out the helper's encoders, which this does not
separate, so the job sets no size limit yet. Over ten idle minutes the resident used 0 ms
of processor time and the no-GPU standby child 15.6 ms (one clock tick); each grew by
56 KiB of private memory.

2026-12-23, with text recognition: `mdcap.exe` 1.70 MB and `mdcap-app.exe` 29.70 MB, 31.40 MB
together. The commit before it measured 1.70 and 25.49 MB. The resident used 0 ms and the
standby child 15.7 ms (one clock tick) over ten idle minutes, as before.

Later on 2026-12-23, with the recording options, cleanup and the capture modes merged in:
`mdcap.exe` 1.72 MB and `mdcap-app.exe` 30.24 MB, 31.96 MB together. The resident used 0 ms and
the standby child 15.6 ms; private memory went from 1852 to 1848 KiB and from 2828 to 2964 KiB.

With the updater (2026-12-23): `mdcap.exe` 1.74 MB and `mdcap-app.exe` 30.47 MB, 32.21 MB together.
Resident and standby child both used 0 ms; private memory went from 1788 to 1844 KiB and from 2800
to 2824 KiB.

With pins, scrolling capture and the names for screen readers as well (2026-12-23): `mdcap.exe`
1.75 MB and `mdcap-app.exe` 31.21 MB, 32.97 MB together. Resident and standby child both used 0 ms;
private memory went from 1796 to 1852 KiB and from 2820 to 2848 KiB.

`-MaxTotalBytes` and `-MaxIdleProcessorMs` turn a number into a failure, and `-Strict`
also fails on a missing standby child or a process that starts or exits while idle.
Without them the script only reports, and it fails only when it cannot measure.

## The updater

Every push runs the updater's tests: the manifest and the state without a system, the download and
its checks with a fake transport, WinHTTP against a server on the runner's own address (redirects,
sizes, a silent server, no server), a Setup's stand-in (`cmd.exe`) run with the manifest's
arguments, and the check of the real newest release named above. The hand-off from the closing window
is run in its parts: whether an unsaved annotation lets the window close, with Settings open, for the
user and for the updater; the runner's arguments as the closed window makes them and as the runner
reads them, with the lock held; and the runner as a process (`mdcap-app --test update`), which waits
for the lock, runs nothing where Setup did not install mdcap or Hub updates it, and leaves why.

The real Setup was tried once, on 2026-12-23, by a temporary workflow that is not kept (run
51337556006, script `.github/ci/updater-e2e.ps1` at commit 95b9111). It built the release
executables, made Setup as 0.5.0 and as 99.0.0 from them, installed the first, and:

- the resident of a new installation looked for updates by itself and logged "nothing newer";
- with the main window open, Setup answered busy: nothing was installed, the tray, which Setup had
  asked to quit, was running again, and the open window went to Updates and said why (since then
  Setup asks nobody to quit while a window is open, so the tray and the pins stay; the test of pins
  and an update above covers that part);
- with the window closed, Setup installed 99.0.0 silently, the tray was back, and Settings ▸ Updates
  opened and said so;
- a Setup changed after its download was not run, and the page said that too;
- "Restart to update", pressed through UI Automation, asked GitHub for the 99.0.0 Setup and told
  that it is not there; "Check now" then said "This is the newest version" and withdrew the offer.

That run was before the review's fixes of the same day: the manifest's SHA-256 on the runner's command
line, the updater's close with Settings open, and the words for the exit codes 3 to 5.

What no test runs in one piece is the end of a real window's process with a prepared Setup: that
`update::after_window` is reached once the window has gone, that Windows starts the runner from it,
that the lock ends with the process, and that a runner in an installed copy goes on to Setup. The
runner's test does not install, because the uninstall entry is the real user's.

Not shown by any of it: a download of a real newer release from a press to the new version, the
tray's notice on screen, a proxy, and a network with a sign-in page.

## Flaky tests, fixed on 2026-12-16 and 2026-12-23

Recorder tests failed now and then on the hosted runner. Each had a cause, and each is
fixed without retries. Fifty runs of the `mdcap-app` unit suite on the
runner gave these failures on `main` before the fix and none after it:

| Test | Failures in 50 runs before |
|---|---|
| `record::video::pipeline::start_tests::h264_opens_its_gate_at_once` | 26 |
| `record::video::pipeline::start_tests::a_late_first_picture_does_not_move_the_gate_or_trim_the_sound_before_it` | 10 |
| `record::video::pipeline::start_tests::a_fallback_to_h264_keeps_all_sound_and_pictures_from_the_one_gate_in_one_file` | 3 |
| `record::tests::quiesce_drains_the_encoder_after_stop_fails` | 1 |
| `record::tests::a_broken_pipe_during_discard_confirmation_keeps_the_recording` | 1 |

- The three `start_tests`. The runner sometimes does not schedule the test's picture
  source for 60 ms or more. The pacer then correctly repeats the newest picture past a
  checkpoint and skips a picture that arrives within one slot of it, which the tests'
  exact list did not allow. One failure was a real pacer bug: after flushing a held
  picture, the next slot was counted from the tick's time rather than the picture's, so
  a picture just after it could be skipped and lost. The pacer now counts from the
  picture (`mdcap-model`, `pacing.rs`), and the tests compare the file against the
  delivered pictures under the pacer's rules.
  On 2026-12-23 the first of them failed once more, with 9 of the 10 pictures it wants in
  its 1.5 seconds. The take now goes on until there are 10.
- `record::tests::quiesce_drains_the_encoder_after_stop_fails`. A fragment write still
  in flight at the injected stop failure was acknowledged after the failure's snapshot,
  so the count was one higher. The test fixture now lets in-flight writes settle before
  it returns the injected error.
- `record::tests::failure_to_record_discard_intent_leaves_discard_for_startup_without_publishing`.
  Dropping the recorder waits only 250 ms for its worker, so start-up recovery could run
  while the worker still held the take's lease, and recovery skips a leased take. The
  test now waits for the lease to be released before it runs recovery. It failed in
  earlier CI runs, not in these fifty.
- `a_broken_pipe_during_discard_confirmation_keeps_the_recording` failed once in the fifty
  runs on `main`, with no message kept, and passed all fifty after. Cause found on 2026-12-23:
  its second client sent only snapshot requests until a new fragment appeared, and the recorder
  lets a client go that has sent nothing else for 5 seconds, 300 ms in the test build. The
  fixture's fragments sometimes took longer. The client now watches first, as the tray does.
- Sound tests of the recorder (`record::audio`) could fail with "prepare sound" (found on
  2026-12-23): the setup thread has one second, and a busy runner may not schedule it in that
  time. The tests now give it ten. The shipped limit is unchanged and has its own test.
- `h264_opens_its_gate_at_once` failed once more on 2026-12-23: the test's picture source got to
  hand out two pictures in 1.5 seconds, and the checks need ten. The take of the `start_tests`
  now goes on until there are ten. What held the thread up for that long was not found.

A failure in any of them is now worth reading, not rerunning.
