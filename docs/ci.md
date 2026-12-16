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
- The live window-centre rule, two recorder reservation tests, the retarget-after-close
  window test, the missing-encoder error on WARP, export and the six FFprobe tests in
  `mdcap-mux`, and the symbolic-link retention test (the runner is elevated).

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

## Known flaky tests

These timing-dependent tests sometimes fail on the hosted runner and pass when rerun.
Rerun the failed jobs once (`gh run rerun <id> --failed`) before treating a failure as real:

- `record::pipeline_start_tests::a_late_first_picture_does_not_move_the_gate_or_trim_the_sound_before_it`
- `record::video::pipeline::start_tests::h264_opens_its_gate_at_once`: seen 2026-12-16 on
  `docs/loose-ends-2026-12` (a docs-only branch). It fails at the same assertion as the test
  above (`pipeline_start_tests.rs`, the sample times against the pictures the test recorded as
  delivered), so the two likely share one cause in that check.
- `record::tests::quiesce_drains_the_encoder_after_stop_fails`: seen 2026-12-14 on
  `annotate` (one fragment more than expected); passed on the rerun.
- A discard test in `crates/mdcap-app/src/record_tests.rs`.
