# Recording discard intents

`tmp/<CaptureId>.recording-discard` records a durable discard request. The filename uses the canonical capture ID. The file is ordinary UTF-8, at most 4 KiB, with the library-relative recording directory as its entire contents and no trailing newline. The path must pass the recording-directory checks and agree with the matching `.recording` marker. Replay requires a journaled recording and an exclusive marker lease.

Write and sync `Deleted` before removing recorder-owned files. Sync the directory changes, retire the `.recording` marker, then retire the `.recording-discard` intent. The recorder and startup recovery share that order. An intent whose marker is already gone can be retired quietly under the journal lock, except a full intent for a take the journal still shows as unfinished: that take lost its marker, so the intent waits until reconciliation (`unmarked.rs`) restores the marker and the replay completes the discard. Startup recovery logs that cleanup and leaves capture files alone in this case.

# Deletes from the library's page

`tmp/<CaptureId>.discard` is the marker of a screenshot's discard and of `delete_captures` (`acts.rs`), for screenshots and recordings alike. It holds the library-relative folder. Recovery (`recover_discards`) finishes a marked delete when the journal has the `deleted` record, taking the file names from `owned` by the kind of the capture's `created` record, and drops the marker when the capture is still live. A marker whose `deleted` record is only damaged stays for the repair. mdcap 0.5.0 and earlier read the marker of a recording as a screenshot's: it removes `meta.txt` and `thumb.png`, leaves the rest and keeps the marker, and a later version finishes the delete.
