# M5 image export

The input contract is tightly packed, top-down sRGB RGBA8 with straight alpha. PNG and JPEG run in
the calling process. `mdcap-app codec --worker` handles WebP, AVIF, JPEG XL and animated WebP. The
`worker` feature is linked by mdcap-app. The tray executable has no codec crate dependency.

## Encoders

| Format | Crate and policy |
| --- | --- |
| PNG | The workspace's existing pure-Rust `png` crate writes RGBA and an sRGB chunk. |
| JPEG | `jpeg-encoder` 0.7.1 writes baseline JPEG in Rust, with 4:4:4 from quality 85 upward to preserve coloured UI detail and 4:2:0 below. The encoder composites against the chosen background in linear light. `moxcms` generates the embedded sRGB ICC profile. The exported JPEG is EXIF-free. |
| WebP | `libwebp-sys2` 0.2 provides the reference encoder for both modes, with sharp chroma conversion in lossy mode and exact hidden RGB in lossless mode. Alpha uses lossless compression. A bounded writer receives C encoder output. The static feature uses vendored libwebp through Cargo's `cc` build script on the stock MSVC toolchain. Its build honors Rust's static CRT target feature. |
| AVIF | `avifenc-rust` 0.1.2 uses rav1e for lossy colour and its Rust intra backend for exact RGB and alpha. Lossless colour uses the identity matrix and signals sRGB. The speed preset is 9. This crate supports true lossless coding alongside a pure-Rust, assembly-free build. |
| JPEG XL | `jixel` 0.5.16 is pure Rust with permissive licensing. It supports Modular lossless and VarDCT lossy with lossless alpha. The helper uses its Fast preset and two threads. |

Independent test decoders are `zune-jpeg`, `image-webp`, `avif-rust` with its decoder-only build,
and `jxl-oxide`. PNG uses its existing crate's decoder.

## Protocol and limits

Each request starts one hidden worker, which exits after its reply. Its inherited pipes carry a
32-byte versioned request and a length-prefixed reply. Pixels are in an unnamed, pagefile-backed
section. The parent fills it, duplicates a read-only handle into the child and sends that handle
in the request. There is no discoverable endpoint or temporary pixel file. Geometry, frame count,
section length, duration and reply length are validated before use. Input is bounded to 128 MiB per
frame and 256 MiB total. Output is bounded to 128 MiB and the requested cap, whichever is smaller.

Before transmitting the request, the caller puts the worker in a Windows Job Object with a
1 GiB private commit limit, a 30-second process user-CPU limit, a single active process and
kill-on-close. The 45-second wall deadline covers preparation, worker startup, the exchange and
any retry. Cancellation and expiry terminate the worker. A crash, broken pipe or malformed reply
permits one fresh process within the same deadline. A typed codec failure returns directly.
The worker publishes no files.

Animated WebP takes decoded frames with ascending presentation timestamps on a millisecond
timeline. At each cadence tick, it uses the last frame at or before that tick. Adjacent ticks
using the same frame share a duration, and the final duration ends at the trim boundary. Frames
are box-downsampled with alpha-weighted colour and fit inside the requested dimensions without
enlargement. The output loops and uses independent full-canvas frames. The API accepts 1–30 fps,
up to 120 seconds and 1,200 selected frames, subject to the shared input and output budgets.
Exceeding the export byte cap returns `SizeLimit`. The caller can submit a new request with
different options.

## Save As and trim integration

For screenshot Save As, send the final composited SDR pixels from the shot or editor export
worker to `mdcap_codec::encode` or `encode_with`. Composite redactions and applicable annotations
before encoding. Store format, quality, lossless, cap and JPEG background through the settings
layer using `mdcap_model::image_export::ImageOptions`. Use `ImageFormat::extension` for file naming
and `ImageFormat::supports` to drive the lossless control. Show `estimated_size` while the exact
encode is pending. Cache the resulting bytes against the image revision and options, show their
actual size and publish those same bytes through the library's atomic writer. Invalidate stale
estimates and cancel their helper requests when options change.

The recording trim worker can use `mdcap_codec::encode_animated_webp` after decoding the actual
selected presentation range. Include the frame already visible at the range start, supply the
resolved trim bounds and canvas options, and pass the UI cancellation token through
`EncodeContext`. Publish the resulting .webp through the same atomic export path used for MP4.
The API takes SDR frames. An HDR export path can supply its tone-mapped SDR preview or use a
future HDR-specific input contract.

## Release size

Windows x64 static-CRT release, compared with `2860a98`. `dumpbin /imports` reported the same DLL
sets as the baseline for both executables, including delay-load imports. Both passed the release
script's architecture, version and static CRT checks.

| Executable | Baseline bytes | M5 bytes | Delta bytes |
| --- | ---: | ---: | ---: |
| `mdcap.exe` | 1,164,288 | 1,164,288 | 0 |
| `mdcap-app.exe` | 9,363,968 | 18,433,024 | +9,069,056 |
