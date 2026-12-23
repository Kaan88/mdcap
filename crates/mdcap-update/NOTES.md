# The updater

Decisions and limits are in `DESIGN.md`, Updating. What the modules rely on:

- `manifest.rs` is Hub's grammar (`crates/hub-core/src/manifest.rs` in `Kaan88/mdhub`) for one
  application and one platform. `tests/samples` holds Hub's sample of 0.1.0 and the file that the
  0.5.0 release carries. When Hub adds a key, this reader has to learn it before a release uses it:
  an unknown key refuses the file.
- `http.rs` sets the time that is left before every call. WinHTTP has a separate limit for the
  first line of an answer (`WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT`, 90 seconds unless set);
  without it a silent server holds a request far past its deadline. `check::within` ends a check
  whatever WinHTTP does; a download has no such hard end, but its "Stop" does not wait for it. The
  next download in the same window does (`http::STEP`).
- An `Offer` carries its manifest's bytes. What is shown is what is downloaded, `found.txt` is only
  how a later window hears of it, and the runner checks the manifest beside it by its SHA-256.
- `stage.rs` holds nothing worth keeping. A file that cannot be read counts as missing, and the
  Setup's folder is emptied before each download and whenever nobody holds the lock.
- The tests' server is plain `http` on 127.0.0.1, which only a test build can reach.
