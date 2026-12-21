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
| `paranoid-jpeg` | git, `odclcslkrpb5k/paranoid-codecs` at `692964e` (its JPEG code unchanged since `cb6067c`), `threads` | JPEG with DCT-scaled decoding (`crates/format-jpeg`), on up to four scoped threads. Our owner's own decoder, shared with Mainsheet (plan §11, 2026-12-20): no dependencies, no `unsafe`, output equal to libjpeg-turbo's, work metered and allocation fallible. Replaced `jpeg-decoder` 0.3.2, whose SIMD paths were `unsafe`; within 1-23 ms of it when opening, faster on progressive files |
| `fast_image_resize` | `=6.2.0`, `std` only | Lanczos3 resampling with premultiplied alpha (`crates/pipeline`) |
| `moxcms` | `=0.9.3`, default features | ICC profile to sRGB at the target size (`crates/pipeline`) |
| `paranoid-gif` | git, `odclcslkrpb5k/paranoid-codecs` at `692964e` (the same commit as paranoid-jpeg; its GIF and LZW code unchanged since `cb6067c`) | GIF decoding (`crates/format-gif`). Our owner's own decoder (plan §11, 2026-12-20): no `unsafe`, indices equal to giflib 5.2.2's, work metered and allocation fallible, a frame cut short reported rather than hidden. Replaced `gif` 0.14.2: within 1-3 ms of it opening ordinary GIFs, 26 ms (18%) slower on a 12 MP one |
| `paranoid-png` | git, `odclcslkrpb5k/paranoid-codecs` at `692964e` (the same commit) | PNG and APNG decoding (`crates/format-png`), and ICO's PNG entries. Our owner's own decoder (plan §11, 2026-12-21): no `unsafe`, samples equal to libpng 1.6.57's, work metered (lent the caller's allowance), allocation fallible, damaged data reported rather than hidden. Replaced `png` 0.18.1 for decoding: on the owner's real 16.8 MP photo 9-12 ms slower (5-14%), within 3 ms on screenshots, 8 ms on a 1080p photo; up to 75 ms (28%) on a synthetic 24 MP noise image |
| `image-webp` | `=0.2.5`, no default features | WebP decoding, lossy, lossless and animated (`crates/format-webp`); `#![forbid(unsafe_code)]`; image-rs project. Measured: lossy output identical to libwebp 1.5's |
| `tiff` | `=0.11.3`, `deflate` and `lzw` only | TIFF decoding (`crates/format-tiff`); image-rs project. JPEG compression (it would add zune-jpeg, a second JPEG decoder), fax, WebP and zstd are off |
| `half` | `=2.4.1`, `std` | a dependency of `tiff`, pinned by us: from 2.5 it pulls in `zerocopy` and its proc macro, which tiff does not need |
| `resvg` | `=0.51.0`, `text`, `system-fonts`, `memmap-fonts` | SVG: `usvg` parses, `tiny-skia` rasterises, harfrust shapes text with system fonts found by fontdb (`crates/format-svg`). Text added by the owner's decision, 2026-12-13 (about 25 crates). Off: raster images (zune-jpeg and second copies of our decoders), svgz (we inflate with a cap) |
| `flate2` | `=1.1.11`, `rust_backend` | already shipped through png; used directly to inflate SVGZ with a size cap (usvg's own inflate has none) |

They pull in `paranoid-pixels` (the paranoid crates' raster type), `paranoid-lzw` (paranoid-gif's LZW) and `paranoid-inflate` (paranoid-png's), same repository and commit; `x11rb-protocol`, `gethostname`, `bitflags`, `linux-raw-sys`; `fdeflate`, `flate2`,
`miniz_oxide`, `crc32fast`, `adler2`, `simd-adler32` (the png crate's deflate, and flate2's); `usvg`, `roxmltree`, `svgtypes`, `kurbo`, `polycool`, `simplecss`, `data-url`,
`imagesize`, `filtra` (resvg's tree, parsing, geometry and filters); `weezl` (TIFF's LZW,
`forbid(unsafe_code)`); `byteorder-lite` and `quick-error` (image-webp's); `thiserror` and
`document-features` (fast_image_resize's errors and docs); `pxfm` and `num-traits` (moxcms's
maths).

### Features that turn `unsafe` or threads on or off

`default-features = false` does not mean a crate's `unsafe` or its threads are off (Rust appendix,
TC-7): jpeg-decoder 0.3.2 kept its SIMD and its worker threads with no default features. Each
shipped crate with such a feature, and whether it is on (reviewed 2026-12-20, `cargo metadata`):

| Crate | Feature | On? | Why |
|---|---|---|---|
| `x11rb` | `allow-unsafe-code` | off | we ask for none; without it x11rb forbids `unsafe` |
| `paranoid-jpeg` | `threads` | on | ours: four scoped threads, measured (plan §11) |
| `fast_image_resize` | `rayon` (threads) | off | one resample at a time; its SIMD is runtime-dispatched and has no off switch |
| `moxcms` | `avx`, `sse`, `neon` and their LUT and shaper paths | on | its defaults, kept on purpose (below: the safe path's cost to goal 1) |
| `tiny-skia` | `simd` | on | resvg's default for it; SVG only |
| `fearless_simd` | (none to turn off) | | filtra's SIMD for resvg's filters; SVG only |
| `base64` | `simd-unsafe` | on | usvg's default for it (data URLs in SVG); usvg offers no way to drop it |
| `miniz_oxide` | `simd` (via `simd-adler32`) | on | png's default for it; goes when PNG moves to paranoid-codecs (plan §11) |
| `crc32fast` | `nightly` | off | |

The ones on come from another crate's defaults that its feature list does not let us turn off,
short of forking it; all but moxcms's are reached only through SVG or PNG, the next to move.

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
- `paranoid-jpeg`: no `unsafe` at `cb6067c`, nor at `692964e` (rechecked 2026-12-21); the one match is its crate comment saying so. Its
  workspace denies `unsafe_code` and its gate refuses any exception, but lints do not travel with
  a dependency, so a new pin is checked again here (reviewed 2026-12-20).
- `paranoid-gif`: no `unsafe` at `cb6067c`, nor at `692964e`; the one match is its crate comment
  saying so (reviewed 2026-12-20), as for paranoid-jpeg. Its LZW, `paranoid-lzw`, has no match.
- `paranoid-png`: no `unsafe` at `692964e`; the one match is its crate comment saying so
  (reviewed 2026-12-21). Its inflate, `paranoid-inflate`, and `paranoid-pixels` have no match.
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
- `byteorder-lite`: `#![forbid(unsafe_code)]`; the matches are in its documentation (reviewed
  2026-12-13, M3).
- `tiff`: `bytecast.rs` views slices of plain numbers (`u16`, `f32`, ...) as bytes and back,
  sound for types where every bit pattern is valid; the other match is in its encoder, which is
  not used. Reviewed 2026-12-13 (M3).
- `half`: casts between `[f16]` and `[u16]` (`repr(transparent)`), and F16C intrinsics behind
  runtime detection. Reached only for 16-bit float TIFFs, which Cartouche refuses before
  converting. Reviewed 2026-12-13 (M3).
- `tiny-skia`: SIMD pipelines through its `wide` module (f32x4/x8/x16 and integer vectors)
  and pixel reinterpretation in `pixmap.rs` and `color.rs`, in 11 files. The rasteriser for
  every SVG; the inputs are a parsed tree and a pixmap whose size we check. Reviewed 2026-12-13
  (M3) at the level of what each use is for, not line by line; contained by the decode helper
  process and fuzzed through our adapter.
- `tiny-skia-path`: three unchecked constructors of finite floats after its own checks.
- `strict-num`: `new_unchecked` constructors for finite and normalised floats (`const unsafe
  fn`), called by tiny-skia after validating.
- `fearless_simd`: generated SIMD intrinsics (SSE2, SSE4.2, AVX2, AVX-512, NEON) behind its
  runtime level detection; resvg's filters use it.
- `bytemuck`: safe casts between plain-old-data types; its `unsafe` is the implementation of
  those casts, checked by its traits. One of the most used crates in Rust.
- `memchr`: SIMD byte search (roxmltree's tokenizer); one of the most used crates in Rust.
- `smallvec`: an inline-storage vector; its `unsafe` is the storage itself. Ubiquitous.
- `arrayvec`: a fixed-capacity vector; its `unsafe` is the storage itself. Ubiquitous.
- `svgtypes`: `#![forbid(unsafe_code)]`; the match is in its documentation.
- `arrayref`: macros that view slices as fixed arrays after a length check.
- `rgb`: pixel struct casts (bytemuck-style) to and from byte slices.
- `siphasher`: unaligned little-endian loads in its hash rounds.
- `log`: the global logger's static and a racy level setter we never call; nothing is logged
  (no logger is installed).
- `simplecss`: its one match is the text "No unsafe." in its documentation.
- `fontdb`: memory-maps font files (its two `unsafe` blocks are the `mmap`s). A font file
  truncated while mapped would be a SIGBUS in the decode helper, which fails that one SVG, not
  the viewer. Mapped because reading 659 fonts whole took 350-780 ms against 43-170 ms mapped
  (measured on the owner's desktop, 2026-12-13). Reviewed 2026-12-13 (M3, SVG text).
- `memmap2`: the `mmap` wrapper fontdb uses; its `unsafe` is the system call and the slice over
  the mapping.
- `libc`: raw C library bindings, used here only through memmap2's `mmap`.
- `harfrust`: `#![forbid(unsafe_code)]` in the library; the matches are function names
  (`rb_flag_unsafe`) and a comment.
- `font-types`: `unsafe impl` of bytemuck's marker traits for big-endian scalar wrappers, and
  one pointer cast over table data whose length its reader checked.
- `foldhash`: a fast hasher; unaligned reads in its hash loop.
- `base64`: `#![forbid(unsafe_code)]` is quoted in its documentation; the matches are in
  feature-gated code and docs.
- `once_cell`: lazy cells; its `unsafe` is the cell implementation. Ubiquitous.
- `slotmap`: a slot-map container; its `unsafe` is the storage. Used by usvg's text layout.
- `stable_deref_trait`: `unsafe impl` of its marker trait for std's owning pointers.
- `synstructure`: build-time only, a helper for derive macros (yoke-derive); emits code that
  implements marker traits.
- `tinyvec`: `#![forbid(unsafe_code)]`; the matches are in documentation.
- `unicode-bidi`: one `unsafe` block converting a validated level.
- `yoke`: self-referential borrowing over owned data; its `unsafe` is the lifetime erasure the
  crate exists to encapsulate. Used by the font crates for shared tables.
- `yoke-derive`: build-time only, the derive for yoke's traits; emits `unsafe impl`s whose
  safety the macro checks.
- `bytemuck_derive`: build-time only, bytemuck's derives; emits `unsafe impl`s after checking
  the type's layout.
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
- `bytemuck_derive`: a proc macro (bytemuck's derives, for font-types); reads only the type it
  derives for. Reviewed 2026-12-13 (M3, SVG text).
- `yoke-derive`: a proc macro (yoke's derive, for the font crates); reads only its input.
- `zerofrom-derive`: a proc macro (zerofrom's derive, for yoke); reads only its input.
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
