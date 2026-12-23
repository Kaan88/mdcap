# M5 image export

The input contract is tightly packed, top-down sRGB RGBA8 with straight alpha. PNG and JPEG run in
the calling process. `mdcap-app codec --worker` handles WebP, AVIF, JPEG XL and animated WebP. The
`worker` feature is linked by mdcap-app. The tray executable has no codec crate dependency.

## Encoders

| Format | Crate and policy |
| --- | --- |
| PNG | The workspace's existing pure-Rust `png` crate writes RGBA and an sRGB chunk. |
| JPEG | `jpeg-encoder` 0.7.1 writes baseline JPEG in Rust, with 4:4:4 from quality 85 upward to preserve coloured UI detail and 4:2:0 below. The encoder composites against the chosen background in linear light. `moxcms` generates the embedded sRGB ICC profile. The exported JPEG is EXIF-free. |
| WebP | `libwebp-sys2` 0.2 provides the reference encoder for both modes, with sharp chroma conversion in lossy mode, lossless alpha and exact hidden RGB in lossless mode. A bounded writer receives C encoder output. Cargo forces `VCPKGRS_NO_LIBWEBP=1` so MSVC builds use the locked vendored libwebp 1.5.0 with the static CRT. |
| AVIF | `ravif` 0.13 uses rav1e for lossy colour and a separate auxiliary alpha item. The SDR request uses 8-bit output, speed 10, up to four threads per item, and maximum alpha quality. Quality 100 is the top of ravif's lossy scale. `ravif::Encoder::encode_raw_planes_10_bit` accepts native 10-bit input. HDR export will need its own input contract and explicit HDR colour signaling. |
| JPEG XL | `jixel` 0.5.16 is pure Rust with permissive licensing. It supports Modular lossless and VarDCT lossy with lossless alpha. The helper uses its Fast preset and two threads. |

Independent test decoders are `zune-jpeg`, `image-webp`, `avif-decode` backed by the rav1d port of
dav1d, and `jxl-oxide`. The AVIF regressions also use rav1d's strict compliance mode to decode
the primary and auxiliary alpha items separately. PNG uses its existing crate's decoder. NASM is
required for the Windows dav1d-based tests. The release encoders build with the MSVC toolchain.

## Protocol and limits

Each request starts one hidden worker, which exits after its reply. Its inherited pipes carry a
32-byte versioned request and a length-prefixed reply. Pixels are in an unnamed, pagefile-backed
section. The parent fills it, duplicates a read-only handle into the child and sends that handle
in the request. Geometry, frame count, section length, duration and reply length are validated
before use. The helper checks the signature and structure, then independently decodes the output
with image-webp, jxl-oxide or strict rav1d. It checks dimensions, exact alpha for WebP and JPEG XL
at every quality, and exact RGB for lossless output, including grayscale under zero alpha. It
checks every animation frame and delay. For AVIF it checks both items' spatial extent, AV1
configuration and pixel information against the request and decoder, and rejects unsupported
essential properties. The caller checks the returned format and container again before
publication. Input is bounded to 128 MiB per
frame and 256 MiB total. Output is bounded to 128 MiB and the requested cap, whichever is smaller.

The worker starts inside a Windows Job Object with a 1 GiB private commit limit, a single active
process and kill-on-close. Each attempt gets a process user-CPU limit of 30 seconds for WebP and
JPEG XL or 120 seconds for AVIF to account for parallel colour and alpha. Both attempts share one
45-second wall deadline, including verification. An explicit handle list limits inheritance to the
three standard I/O handles. Once the producer exits, the caller drains buffered reply data and
checks framing and status without waiting for the last writer to close. A crash,
broken pipe or malformed reply permits one fresh process within the same deadline. A typed codec
failure returns directly. The boundary provides crash and resource isolation for user captures.
The worker runs with the calling user's access to files, environment and network.

`Errand` runs another worker mode of `mdcap-app` under the same job, pipes, section and
restart rule. Text recognition (`--recognise`) uses it with its own request and reply, which are in
`mdcap-recognize`'s `wire` module. The encoders' protocol does not know about it.

Animated WebP takes decoded frames with ascending presentation timestamps on a millisecond
timeline. At each cadence tick, it uses the last frame at or before that tick. Adjacent ticks
using the same frame share a duration. A final delay of 1–10 ms extends the preceding frame so the
loop retains its duration. Trims shorter than 11 ms are invalid. Frames are box-downsampled in
linear light with alpha-weighted colour and fit inside the requested dimensions without
enlargement. The output loops and uses independent full-canvas frames. The API accepts 1–30 fps,
up to 120 seconds and 1,200 selected frames, subject to the shared input and output budgets.
Exceeding the export byte cap returns `SizeLimit`. The caller can submit a new request with
different options.

## Save As and trim integration

For screenshot Save As, send the final composited SDR pixels from the shot or editor export
worker to `mdcap_codec::encode` or `encode_with`. Composite redactions and applicable annotations
before encoding. Store format, quality, lossless, cap and JPEG background through the settings
layer using `mdcap_model::image_export::ImageOptions`. Use `ImageFormat::extension` for file naming
and `ImageFormat::supports(true)` to decide which formats can offer lossless. AVIF, like JPEG, is
lossy-only. Show `estimated_size` while the exact
encode is pending. Cache the resulting bytes against the image revision and options, show their
actual size and publish those same bytes through the library's atomic writer. Invalidate stale
estimates and cancel their helper requests when options change.

The recording trim worker can use `mdcap_codec::encode_animated_webp` after decoding the actual
selected presentation range. Include the frame already visible at the range start, supply the
resolved trim bounds and canvas options, and pass the UI cancellation token through
`EncodeContext`. Publish the resulting .webp through the same atomic export path used for MP4.
The API takes SDR frames. An HDR export path can supply its tone-mapped SDR preview or use a
future HDR-specific input contract.

## Redistribution

The installer and portable ZIP include `THIRD-PARTY-NOTICES.txt`. Regenerate it with
`scripts/third-party-notices.ps1` after changing a release dependency. The ordinary test suite and
release script check it against the resolved Windows dependency graph. Complete license and
attribution files retain their upstream text and whitespace with LF line endings. An independent
test scans source and data files across those crates and checks the Jixel BSD headers, the Harfrust
Unicode emoji attribution and the Adobe Glyph List notice. The allowlist records exact marker
matches and the reason for each exception. The embedded Unicode-3.0 text comes from the locked
`unicode-ident` 1.0.27 package and covers Unicode data across the release.
The toolkit license is embedded by Git revision for checkout and vendor layouts. The archives for
the two `profiling` packages, `alloc-stdlib` and `atomig-macro` omit their root licenses, so the
notice generator uses copies from the pinned source revisions.
[Profiling license](https://raw.githubusercontent.com/aclysma/profiling/8271551172eb6fa4cba47369aedd93790c623df9/LICENSE-MIT) · [alloc-stdlib license](https://raw.githubusercontent.com/dropbox/rust-alloc-no-stdlib/ae42d22078b98549e987d2f03d12df7b984fde47/LICENSE)

## Release size

Windows x64 static-CRT release, compared with `2860a98`. `dumpbin /imports` reported the same DLL
sets as the baseline for both executables, including delay-load imports. Both passed the release
script's architecture, version and static CRT checks.

| Executable | Baseline bytes | M5 bytes | Delta bytes |
| --- | ---: | ---: | ---: |
| `mdcap.exe` | 1,164,288 | 1,164,288 | 0 |
| `mdcap-app.exe` | 9,363,968 | 23,028,736 | +13,664,768 |
