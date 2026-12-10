# Recording discard intents

`tmp/<CaptureId>.recording-discard` records a durable discard request. The filename uses the canonical capture ID. The file is ordinary UTF-8, at most 4 KiB, with the library-relative recording directory as its entire contents and no trailing newline. The path must pass the recording-directory checks and agree with the matching `.recording` marker. Replay requires a journaled recording and an exclusive marker lease.

Write and sync `Deleted` before removing recorder-owned files. Sync the directory changes, retire the `.recording` marker, then retire the `.recording-discard` intent. The recorder and startup recovery share that order. An intent whose marker is already gone can be retired quietly under the journal lock. Startup recovery logs that cleanup and leaves capture files alone in this case.
