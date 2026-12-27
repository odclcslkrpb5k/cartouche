# Dependencies (TC-7)

Every external crate, why it's here, and what was reviewed. `tools/check-structure` compares the
two marked lists below with the crates actually linked into `cartouche` (normal and build
edges): a shipped crate whose source contains `unsafe`, or that runs code at build time (a build
script or proc macro, TC-4), fails the gate until it's listed here after review.

## Shipped in the binary

| Crate | Pin | Why |
|---|---|---|
| `x11rb` | `=0.14.0`, no default features, `shm` | the X protocol in pure Rust, with no Xlib and no `dlopen` (plan §2); only `crates/display` uses it |
| `rustix` | `=1.1.6` (`std`, `fs`, `mm`, `event`, `time`) | the memfd, `mmap` and `poll` behind the shared frame and the extents wait (`crates/display`); the monotonic clock for the measurement timeline (`crates/app`) |
| `png` | `=0.18.1`, no default features | PNG encoding only: the image "copy" puts on the clipboard (`crates/app`); `#![forbid(unsafe_code)]`. Decoding moved to paranoid-png (2026-12-21) |
| `paranoid-jpeg` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e`, `threads` | JPEG with DCT-scaled decoding (`crates/format-jpeg`), on up to four scoped threads. Our owner's own decoder, shared with Mainsheet (plan §11, 2026-12-20): no dependencies, no `unsafe`, output equal to libjpeg-turbo's, work metered and allocation fallible. Replaced `jpeg-decoder` 0.3.2, whose SIMD paths were `unsafe`; within 1-23 ms of it when opening, faster on progressive files |
| `fast_image_resize` | `=6.2.0`, `std` only | Lanczos3 resampling with premultiplied alpha (`crates/pipeline`) |
| `moxcms` | `=0.9.3`, default features | ICC profile to sRGB at the target size (`crates/pipeline`) |
| `paranoid-gif` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit as paranoid-jpeg) | GIF decoding (`crates/format-gif`). Our owner's own decoder (plan §11, 2026-12-20): no `unsafe`, indices equal to giflib 5.2.2's, work metered and allocation fallible, a frame cut short reported rather than hidden. Replaced `gif` 0.14.2: within 1-3 ms of it opening ordinary GIFs, 26 ms (18%) slower on a 12 MP one |
| `paranoid-png` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit) | PNG and APNG decoding (`crates/format-png`). Our owner's own decoder (plan §11, 2026-12-21): no `unsafe`, samples equal to libpng 1.6.57's, work metered, allocation fallible, damaged data reported rather than hidden. Replaced `png` 0.18.1 for decoding: on the owner's real 16.8 MP photo 9-12 ms slower (5-14%), within 3 ms on screenshots, 8 ms on a 1080p photo; up to 75 ms (28%) on a synthetic 24 MP noise image |
| `paranoid-webp` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit) | WebP decoding, lossy, lossless and animated (`crates/format-webp`), and in SVG. Our owner's own decoder (plan §11, 2026-12-23): no `unsafe`, pixels equal to libwebp's, work metered, a file cut short shown as far as it goes. Replaced `image-webp` 0.2.5: faster on most files, at most 13 ms slower (docs/perf-baseline.md) |
| `paranoid-tiff` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit) | TIFF decoding (`crates/format-tiff`), fax and JPEG in TIFF included. Our owner's own decoder (plan §11, 2026-12-22): no `unsafe`, samples equal to libtiff 4.7.0's, work metered, a damaged strip costing only itself. Replaced `tiff` 0.11.3, which had `unsafe`: 0.6 to 0.9 times its time on compressed files, 9 ms slower on an uncompressed 16.8 MP photo |
| `paranoid-bmp`, `paranoid-ico`, `paranoid-pnm`, `paranoid-qoi`, `paranoid-tga` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit) | The five small formats (`crates/format-bmp` and so on); paranoid-ico reads its entries through paranoid-bmp and paranoid-png. Our owner's own decoders (plan §11, 2026-12-23): no `unsafe`, work metered, a file cut short shown as far as it goes. Replaced the decoders in this repository: the same pixels, in a tenth to a half of the time (docs/perf-baseline.md) |
| `paranoid-psd` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit) | decodes PSD and PSB (`crates/format-psd`). Our owner's own (plan §11, 2026-12-24): no `unsafe`, work metered |
| `paranoid-xcf` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit), `threads` | decodes XCF (`crates/format-xcf`), putting its layers together as GIMP does. Our owner's own (plan §11, 2026-12-24): no `unsafe`, work metered |
| `paranoid-avif`, `paranoid-heif`, `paranoid-av1` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit), `threads` | decode AVIF, still and animated (`crates/format-avif`), the boxes it is made of and the AV1 frames in it. Our owner's own (plan §11, 2026-12-24): no `unsafe`, work metered |
| `paranoid-heic`, `paranoid-hevc` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit), `threads` | decode HEIC, still and animated (`crates/format-heic`), and the HEVC frames in them, only with the `heic` feature, off by default: HEVC is under patents (plan §11, 2026-12-25). Our owner's own: no `unsafe`, work metered |
| `paranoid-jxl` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit) | decodes JPEG XL, still and animated (`crates/format-jxl`). Our owner's own (plan §11, 2026-12-24): no `unsafe`, work metered |
| `paranoid-raw` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit) | finds the JPEG in a camera raw file (`crates/format-raw`), which paranoid-jpeg decodes. Our owner's own (plan §11, 2026-12-24): no `unsafe`, work metered |
| `paranoid-svg`, `paranoid-font` | git, `odclcslkrpb5k/paranoid-codecs` at `e37181e` (the same commit) | SVG drawing (`crates/format-svg`), text and embedded images included; `paranoid-font` only to ask whether a font has a character. Our owner's own renderer (plan §11, 2026-12-23): no `unsafe`, work metered, memory bounded, nothing opened. Replaced `resvg` 0.51.0 and 43 crates with it: about a quarter less time on large drawings, and nearer librsvg where the two differ (docs/perf-baseline.md) |
| `fontdb` | `=0.24.0`, `fs`, `memmap`, `fontconfig` | finds the system's fonts for SVG text (it came with resvg before) |
| `flate2` | `=1.1.11`, `rust_backend` | already shipped through png; used directly to inflate SVGZ with a size cap |

They pull in `paranoid-pixels` (the paranoid crates' raster type), `paranoid-reel` (which frames of a film to keep), `paranoid-lzw` (GIF's and TIFF's
LZW), `paranoid-inflate` (PNG's and TIFF's), `paranoid-ccitt` (TIFF's fax), and `paranoid-vector`,
`paranoid-xml` and `paranoid-unicode` (paranoid-svg's shapes, parsing and text), same repository and commit; `x11rb-protocol`, `gethostname`, `bitflags`,
`linux-raw-sys`; `fdeflate`, `flate2`, `miniz_oxide`, `crc32fast`, `adler2`, `simd-adler32` (the png
crate's deflate, and flate2's); `fontconfig-parser`, `roxmltree`, `memmap2`, `slotmap`, `tinyvec` and
`log` (fontdb's); `thiserror` and
`document-features` (fast_image_resize's errors and docs); `pxfm` and `num-traits` (moxcms's maths).

### Features that turn `unsafe` or threads on or off

`default-features = false` does not mean a crate's `unsafe` or its threads are off (Rust appendix,
TC-7): jpeg-decoder 0.3.2 kept its SIMD and its worker threads with no default features. Each
shipped crate with such a feature, and whether it is on (reviewed 2026-12-20, `cargo metadata`):

| Crate | Feature | On? | Why |
|---|---|---|---|
| `x11rb` | `allow-unsafe-code` | off | we ask for none; without it x11rb forbids `unsafe` |
| `paranoid-jpeg` | `threads` | on | ours: four scoped threads, measured (plan §11) |
| `paranoid-avif` | `threads` | on | ours: as many scoped threads as we ask for, four, measured (plan §11) |
| `paranoid-xcf` | `threads` | on | ours: the same |
| `fast_image_resize` | `rayon` (threads) | off | one resample at a time; its SIMD is runtime-dispatched and has no off switch |
| `moxcms` | `avx`, `sse`, `neon` and their LUT and shaper paths | on | its defaults, kept on purpose (below: the safe path's cost to goal 1) |
| `miniz_oxide` | `simd` (via `simd-adler32`) | on | png's default for it; reached only by encoding PNG (copy) and by SVGZ |
| `crc32fast` | `nightly` | off | |

The ones on come from another crate's defaults that its feature list does not let us turn off,
short of forking it.

### Reviewed: crates containing `unsafe`

Reviewed 2026-12-12 (M1b):

<!-- reviewed-unsafe: begin -->
- `x11rb`: `#![forbid(unsafe_code)]` unless its `allow-unsafe-code` feature is on, and it is off
  here. The matches are its XCB FFI backend (feature-gated, not built) and an example.
- `rustix`: the system-call layer (the `linux_raw` backend: inline assembly and raw syscalls),
  behind safe APIs. Widely audited (it's used by cargo, wasmtime and std's own tooling). Our one
  unsafe use of it is `mmap`/`munmap` in `crates/display/src/shm.rs`.
- `linux-raw-sys`: bindgen-generated kernel ABI types and constants. Its `unsafe` is in
  generated union and bitfield accessors, and only rustix calls it.
- `bitflags`: `unsafe impl` of bytemuck's `Pod`/`Zeroable` inside its macro, emitted only when
  the `bytemuck` feature is on, and it is off here.
- `gethostname`: its `unsafe` is in the `cfg(windows)` branch. On Unix it calls rustix's safe
  `uname`. x11rb uses it for X authority lookup.
- `fast_image_resize`: SIMD resampling kernels (SSE4.1, AVX2) behind runtime CPU detection;
  `unsafe` is intrinsics and unchecked row access inside the kernels, in 112 files. This is the
  largest unsafe surface we ship. Kept because resampling is on the critical path of every
  image (M0: 5-30 ms with SIMD). Its inputs are buffers whose sizes we check (`Raster::new`),
  and the conformance and orientation tests exercise it.
- `moxcms`: SIMD (AVX, SSE) transform paths, in 40 files. With its default features off it
  forbids `unsafe`, but measured 2026-12-12 a 1080p frame then took 22.4 ms against 7.4 ms, on
  every image with a profile, and `pxfm` and `fast_image_resize` would keep their `unsafe`
  anyway. So the defaults stay: a marginal safety gain at a real cost to goal 1. Its input is a
  parsed profile and a buffer of known size.
- `pxfm`: moxcms's maths functions; `unsafe` is runtime-dispatched FMA intrinsics (its
  `forbid(unsafe_code)` is commented out upstream).
- `paranoid-jpeg`: no `unsafe` at `cb6067c`, nor at `e37181e` (rechecked 2026-12-23); the one match is its crate comment saying so. Its
  workspace denies `unsafe_code` and its gate refuses any exception, but lints do not travel with
  a dependency, so a new pin is checked again here (reviewed 2026-12-20).
- `paranoid-gif`: no `unsafe` at `cb6067c`, nor at `e37181e`; the one match is its crate comment
  saying so (reviewed 2026-12-20), as for paranoid-jpeg. Its LZW, `paranoid-lzw`, has no match.
- `paranoid-png`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-21). Its inflate, `paranoid-inflate`, and `paranoid-pixels` have no match.
- `paranoid-tiff`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-22). `paranoid-lzw`, rewritten there, has no match.
- `paranoid-ccitt`: the same; TIFF's fax.
- `paranoid-webp`: no `unsafe` at `e37181e`; the one match is a comment (reviewed 2026-12-23). It
  is in `paranoid-svg` too, which has no match, nor have its other crates (`paranoid-font`,
  `paranoid-vector`, `paranoid-xml`, `paranoid-unicode`).
- `paranoid-bmp`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-23).
- `paranoid-ico`: the same.
- `paranoid-pnm`: the same.
- `paranoid-qoi`: the same.
- `paranoid-tga`: the same.
- `paranoid-psd`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-24).
- `paranoid-xcf`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-24).
- `paranoid-avif`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-24).
- `paranoid-av1`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-24).
- `paranoid-heif`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-25).
- `paranoid-heic`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-25).
- `paranoid-hevc`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-25). `paranoid-reel`, which it and paranoid-av1 keep a film's frames in, has no
  match (read 2026-12-27).
- `paranoid-jxl`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-24).
- `paranoid-raw`: no `unsafe` at `e37181e`; the one match is its crate comment saying so
  (reviewed 2026-12-24).
- `crc32fast`: `#![deny(unsafe_code)]`, with exceptions for its SIMD (PCLMULQDQ) CRC. PNG's
  chunk CRCs.
- `simd-adler32`: SIMD Adler-32 for zlib streams.
- `flate2`: `unsafe` in its C-backend bindings, which aren't built here (the `rust_backend`,
  miniz_oxide, is used).
- `miniz_oxide`: `#![forbid(unsafe_code)]`; the matches are in comments or tests.
- `adler2`: `#![forbid(unsafe_code)]`; the match is in a comment.
- `num-traits`: one `unsafe` in a float-bit helper.
- `proc-macro2`: compile-time only (proc-macro support); its `unsafe` runs in the compiler.
- `syn`: compile-time only (the parser proc macros use).
- `unicode-ident`: compile-time only (identifier tables for syn).
- `thiserror-impl`: compile-time only (thiserror's derive).
- `memchr`: SIMD byte search (roxmltree's tokenizer); one of the most used crates in Rust.
- `log`: the global logger's static and a racy level setter we never call; nothing is logged
  (no logger is installed).
- `fontdb`: memory-maps font files (its two `unsafe` blocks are the `mmap`s). A font file
  truncated while mapped would be a SIGBUS in the decode helper, which fails that one SVG, not
  the viewer. Mapped because reading 659 fonts whole took 350-780 ms against 43-170 ms mapped
  (measured on the owner's desktop, 2026-12-13). Reviewed 2026-12-13 (M3, SVG text).
- `memmap2`: the `mmap` wrapper fontdb uses; its `unsafe` is the system call and the slice over
  the mapping.
- `libc`: raw C library bindings, used here only through memmap2's `mmap`.
- `slotmap`: a slot-map container; its `unsafe` is the storage. fontdb's list of fonts.
- `tinyvec`: `#![forbid(unsafe_code)]`; the matches are in documentation.
<!-- reviewed-unsafe: end -->

### Reviewed: crates with build scripts or proc macros

<!-- reviewed-build: begin -->
- `rustix`: `build.rs` reads the target cfg and selects the backend (`linux_raw` with inline
  assembly here). It runs no external programs and touches no network.
- `crc32fast`: `build.rs` probes the compiler version for feature gates. No network, no
  external programs.
- `num-traits`: `build.rs` probes the compiler for `i128` support (autocfg).
- `proc-macro2`: `build.rs` probes the compiler's proc-macro API version.
- `quote`: `build.rs` probes the compiler's proc-macro API version.
- `thiserror`: `build.rs` probes the compiler for nightly backtrace support.
- `thiserror-impl`: a proc macro (thiserror's derive), run at compile time. By syn and serde's
  author, and very widely used.
- `document-features`: a proc macro that formats fast_image_resize's feature list into its docs;
  it runs at compile time only.
- `libc`: a build script that runs `rustc --version` and reads cargo's target variables to set
  `cfg` flags; nothing else.
- `slotmap`: a build script that checks the compiler version (`version_check`) to set one `cfg`.
<!-- reviewed-build: end -->

## Test tooling (never shipped)

| Crate | Why |
|---|---|
| `x11rb` in `probe/` (`composite`, `damage`, `record`, `xfixes`) | the flicker gate's probe (plan §6); its own workspace and lockfile, so these features never reach the viewer |
| `rustix` in `probe/` (`time`) | the monotonic clock behind `screen` mode's timing |
| `libfuzzer-sys` in `fuzz/` (`=0.4.13`) | libFuzzer for cargo-fuzz (plan §9); its own workspace; licence NCSA allowed for this crate only (`deny.toml`); its build script compiles libFuzzer's C++ |

## Development only (tests; never shipped)

| Crate | Why |
|---|---|
| `proptest` (`=1.12.0`, no default features, `std`) | property tests (TS-16): the size planner, orientation composition |
