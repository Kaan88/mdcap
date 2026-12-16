# mdcap-mux verification notes

The two `tests/fixtures/s4-nvidia-*` files are first clean samples from the 1280 × 720,
60 fps CFR killed takes in S4 run `mux-1796449631776`. FFmpeg's OBU muxer extracts the
AV1 sample. The HEVC fixture combines `killed.header` (the MFT's Annex B parameter sets)
with the first IDR's payload, replacing the sample's four-byte NAL length with a start code.
The fixtures contain the synthetic S4 test pattern. An ordinary test feeds both through
the writer and recovery scanner, and parses the initial and rewritten video descriptions
with `mp4parse-patched` against pinned sequence and parameter-set bytes. With FFprobe
available, both outputs decode to the same pinned PTS on the movie timeline.
`main10-conflicting-vui.hevc` is a 64 × 64 black image encoded by FFmpeg/libx265 as
Main10 with full range, BT.2020 primaries and matrix, and BT.709 transfer. The writer
refuses its conflicting signal before emitting any MP4 initialization data.

`tests/fixtures/nvidia-srgb-review.aunits` contains nine 320 × 180 NV12 test-pattern
frames encoded at 60 fps by this PC's hardware H.264 MFT. Each unmodified Annex B access
unit is preceded by its four-byte big-endian length. Frames 0, 3 and 6 are IDRs. The raw SPS
transfer code is 0. Tests verify SPS syntax round trips on these bytes and on controlled
HRD, cropping and scaling-list cases. FFprobe reports sRGB, BT.709 primaries and matrix,
and limited range in recovered and progressive clips. FFmpeg's decoded frame hashes match
the original Annex B stream. That decoded check is its own test
(`decoded_h264_pixels_are_identical_in_progressive_and_recovered_files`). It is ignored in
the ordinary suite, fails when FFmpeg or FFprobe cannot be run, and has a row with both
tools in `scripts/live-batch-tests.csv`. The sample-level comparison runs everywhere.

The AV1 key fixture is also the reference for the key frame check: its frame header (frame
IDs, one tile, 14 bytes) is read to its end, and every shortening of its frame OBU is
refused.

The public entry points are documented in `src/lib.rs`. The S4 tests used compressed output from the GeForce RTX 4070 Ti SUPER's three Media Foundation encoders and stereo output from Microsoft's AAC encoder. The recorder kept its own journal of timestamps and clean-point flags. The checks below compare the files with that journal, FFprobe, FFmpeg and the Media Foundation source reader. [Measured runs and reproduction command](../../spikes/s4-encoder/REPORT.md#muxer-against-the-real-encoder)

| Original question | Status and evidence |
|---|---|
| Box framing, full-box fields, sample tables and chunk offsets | **Verified on these files.** The crate's parser tests cover short, extended and end-of-file sizes. FFprobe found the expected packet positions, timestamps and sync flags in fragments and ordinary files. SHA-256 identified the selected video and audio packets after each rewrite. Both normal-stop indices produced identical files. |
| Fragment headers, flags, defaults and data offsets | **Verified for the emitted layout.** Every `moof` has the next sequence number and an `mdat`. A committed `tfdt` bounds the preceding run on its track. Video can hold until that boundary even if a duration edit was lost, and audio can have a gap. Both decoders reached the retained prefix where available. |
| `avcC` extension, cropping and its profile list | **Verified for High profile 100.** FFprobe and the real SPS agree on 8-bit 4:2:0 and both dimensions. The config contains the original SPS/PPS, four-byte NAL lengths and extension bytes `fd f8 f8 00`. **Still open** for the other high profiles, their complete applicability list and chroma/depth variants. |
| `hvcC` field order, reserved bits, temporal fields, complete arrays and choice of `hvc1` | **Verified for the two Main encodes.** The decoder read both levels. The config has 4-byte lengths and complete VPS/SPS/PPS arrays identical to the MFT bytes. Video packets contain no repeated parameter sets. The crate's controlled tests cover the packed temporal-fields byte and reject configuration changes mid-take. Live Main10 and multilayer playback remain open. |
| `av1C` marker/version, depth/chroma fields, presentation delay and sample OBUs | **Verified and fixed.** Config headers were `81 0e 0c 00` and `81 09 0c 00`, followed by the MFT sequence OBU verbatim. The binding forbids tile-list OBUs and composition offsets. It discourages delimiters, padding and redundant frame headers. The writer strips those OBU types, rejects nonzero AV1 offsets and requires the sequence OBU before the first frame header of a sync sample. A regression uses a 343-byte real AV1 key unit. Other operating points, film grain, higher depths, and nonzero decoder presentation delay remain open. [AV1 sample format](https://aomediacodec.github.io/av1-isobmff/#av1sampleformat) |
| `esds`, AAC AudioSpecificConfig and `mp4a` | **Verified for 48 kHz, stereo, AAC-LC.** FFmpeg decoded the raw MF access units with this descriptor and FFprobe recovered the expected profile, rate and channel count. The descriptor unit test checks tags 3/4/5/6, their lengths and fields. Version 0's sample-rate field held `48000 << 16`. Explicit-frequency configs, other channel layouts and the zero entry rate above 65535 Hz remain open for player testing. |
| `colr`, `mdcv` and `clli` | **Verified for SDR.** Every sample entry carried limited-range BT.709 `nclx`. FFprobe reported matching primaries, transfer, matrix and range. FFmpeg's independent writer uses plain boxes, G/B/R primaries, 16-bit chromaticities and 32-bit luminances for `mdcv`, and two 16-bit values for `clli`. The crate has a field-level HDR test. **Still open** for actual full-range/HDR10 playback, BT.2020/PQ display and YouTube ingestion. [FFmpeg MOV writer](https://ffmpeg.org/doxygen/trunk/movenc_8c_source.html#l02943) |
| Late starts, composition offsets and `elst` | **Fixed.** A 1 kHz movie clock rounded a 594-tick audio delay to 576 ticks on rewrite. The 10 MHz movie clock preserves it. An explicit clock origin now preserves a first video PTS of 137 ms and first audio PTS of 149.375 ms. A separate real-IDR test with controlled positive offsets showed that an edit subtracted the first PTS on finish. Finish now preserves the decode and composition timeline, and the track header includes the last presentation's duration. |
| Brands, front index and auxiliary indices | **Verified on all file forms.** The major brand was `isom`; compatible brands included `mp41`, `iso6` for fragments or `iso2` for ordinary files, and `av01` for AV1. The AV1 binding requires `av01` and recommends a structural brand, giving `iso6` as an example. Finished files held `ftyp moov mdat`. No file advertised `sidx` or `mfra`. [AV1 brands](https://aomediacodec.github.io/av1-isobmff/#general-requirements-brands) |
| Recording timestamp order and legacy composition offsets | The writer requires unreordered video on all codecs. The S4 probe found explicit DTS equal to PTS in every output sample. The scanner and progressive rewriter retain support for legacy H.264 and HEVC composition offsets. FFprobe checks an ordinary H.264 rewrite with a controlled positive offset. |
| MFT parameter sets and timestamps | **Verified on this driver.** The normal-run journal's clean points carried AVC SPS/PPS, HEVC VPS/SPS/PPS or the AV1 sequence OBU. FFprobe's decoded picture flags matched. The adapter also reads `MF_MT_MPEG_SEQUENCE_HEADER` when the first clean point lacks in-band configuration, and for later AV1 keys if needed. This fallback was not needed on the recorded streams. |
| Frame durations, finish and recovery | **Verified.** Video uses 90 kHz. Absolute time conversion preserved irregular slot gaps to one tick. The final sample lasted to the specified stop. An actual process kill retained complete GOPs. Removing one byte from its last complete `mdat` made the scanner discard that entire fragment. The source reader and FFmpeg read the resulting prefix. |
| Key-frame cutting, unchanged payloads, A/V after cuts and recovery | **Verified for short clips.** Two disjoint ranges were snapped inward and outward against an independently computed list of encoder keys. Both packet streams kept their original payload hashes and the expected timestamps. Wall-clock audio alignment over an hour and cuts through open GOPs remain open. |
| Real players | FFmpeg decoded both streams throughout. MF counted compressed pictures for all codecs and decoded H.264 in the sandbox. The installed AV1/HEVC Store decoders are visible in the owner's normal session. The earlier owner decode used the original S4 spike files. The report gives the separate headless VLC checks. **Still open** for Windows Media Player / Films & TV, browser playback and visual HDR inspection. |
| Files above 4 GiB | **Still open on disk.** The large-offset unit test exercises `co64` and 64-bit `mdat` sizing with synthetic offsets. The disk budget rules out a physical 4 GiB recording in this spike. |

A fixed sample entry describes one recording. Changing its codec parameters or resolution midstream still requires a new sample description or a split. The normal finish copies consecutive source ranges and moves the index to the front. The default writer anchors time at the first accepted video key. Call `FragmentWriter::new_at` to retain a known delay between the recording clock's origin and that picture.

The recorder removes pauses from both clocks before submitting samples. With sound, stop feeding PCM at the end of a whole 1,024-sample block. Use that block end as the video checkpoint and first resumed key timestamp, and resume PCM timestamps continuously from that same block end. Leave the AAC encoder running across the pause to avoid the quiet interval caused by a drain and restart. Drain only at stop, including stop while paused, and submit the drained packets before finishing the muxer.

The S4 probe at 48 kHz measured two whole pre-pause packets still buffered in the encoder, or 42.667 ms. Buffered sound is absent from the live file and is lost if the process crashes while paused, which is accepted. Those packets retain their pre-pause timestamps and can arrive after the checkpoint or after the resume key. The first AAC packet stamped at the resume point becomes available after about 64 ms of resumed PCM.

A checkpoint that splits a known packet reports that packet's end as the retry time in absolute 100 ns units. Boundary checks use the submitted packet times with two audio ticks of slack. The muxer clamps rounded overlaps up to that tolerance. Larger overlaps, duplicates, and late straddlers return a nonfatal drop outcome and increment `dropped_audio()`. One `dropped_audio()` increment per pause is a symptom that the recorder broke the whole-block or continuous-timestamp contract. Expected start and finish trims count separately in `trimmed_audio()`.

A video key arriving within one nominal frame snaps to the checkpoint. A later key keeps its timestamp, counts in `late_resumes()`, and extends the last picture before the pause up to the 32-bit MP4 duration limit. A second checkpoint or finish can extend that picture and flush complete audio while waiting for a key. A video boundary without a picture uses a duration-is-empty `tfhd` and a `tfdt`. ISO BMFF defines this empty track fragment with no track runs. [ISO/IEC 14496-12:2015, §§8.8.8 and 8.8.12](https://hezhaojiang.github.io/slave/MP4/ISO-IEC-14496-12-Base-Format-2015.pdf#page=72)

The recorder must use `sink::FragmentFile` and send `FragmentBatch::take(&mut writer, bytes)` from each successful video, checkpoint or finish operation through one ordered queue. This includes batches with duration edits and zero bytes. The sink opens its own file for writing and keeps a single write cursor. It appends and syncs the timing boundary before seeking back to attempt the duration edits. If a patch is missing or torn, the scanner uses the next whole fragment's track boundary to recover the video hold and cap overlapping sample durations.

A fragmented clip (published by rename on low disk space, or a recovered part) is read by `reader_frag::read_fragmented_index`, which drives `scan::Scan` by ranges and never reads media data. Each fragment's samples are checked against that fragment's own `mdat` when it commits. A torn or damaged tail is ignored; the result's `whole_end`, `problem` and `lost_bytes()` let trim and export warn when much of the file was lost mid-way rather than at a torn last box. The movie passes the same `reader::validate` as a finished index: track IDs not 0 or `u32::MAX` and distinct, at most `MAX_SAMPLES` per track, video present.

The scan's limits bound the memory a crafted file can claim, and they apply to recovery too: at most `scan::MAX_TRACKS` (8) picture and sound tracks in the header, else no movie; a fragment of more than `scan::MAX_FRAGMENT_SAMPLES` (1 Mi) samples, or with a zero-size sample, counts as damaged; a fragment that would take a track past `reader::MAX_SAMPLES` ends the walk. Recovery preserves the original bytes on these failures. The writer never comes near these: it holds at most `fragment::MAX_HELD_SAMPLES` (a quarter of the fragment cap) for one fragment, starts a new fragment at the next key frame once half of that is held whatever the cutting rule, and at the limit refuses non-key pictures (then waits for a key) and drops sound as `AudioDrop::TooManyHeld`.

The recording-layout scan expects contiguous fragments after `moov`. It reports an EOF tear only when the incomplete fragment starts at the validated end and the available header or media ranges agree with that layout. The size of an earlier intact fragment does not limit the size of a torn fragment. The general fragmented clip reader still accepts padding boxes.

The library tombstones an unfinished recording whose named folder is gone. Recovery retires a leftover marker for an already-deleted recording once its folder is gone. R14c owns recording discard, and R14e owns retrying its cleanup when a deleted recording still has files.

The `56930bc` golden files were generated with the committed writer at `56930bc`. The on-grid and 619-unit cases are byte-identical to HEAD. In the 521-unit case the current writer moves two AAC starts forward by one tick and writes four 1,024-sample durations. HEAD wrote durations of 1,023, 1,024, 1,025 and 1,025. The current writer preserves the media payload bytes and video index in that case.

The index reader (`reader::Reader`, for trim and export) accepts a `moov` of up to 512 MiB (`reader::MAX_MOOV`), about 90 hours at 143 fps with sound, and at most 64 Mi samples per track (`reader::MAX_SAMPLES`, about 130 hours at 143 fps). Fragment headers keep the separate 64 MiB `scan::MAX_HEADER_BOX` cap. The first video sample of a read file need not be a sync sample. The per-sample `mdat` bounds check is linear in the number of `mdat` boxes; finished files have one.

Several kept pieces (`cut::cut_frame_ends`, `build_frame_ends`) are placed back to back: each
run starts at the key frame before its piece and ends on a decode-safe frame, runs that
overlap after snapping are joined by the wider span, and sound packets are placed at their
distance from their own run's start. The edit list limits the movie to the sum of the runs.
