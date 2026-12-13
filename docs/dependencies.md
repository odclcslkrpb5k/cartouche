# Dependencies (TC-7)

Every external crate, why it's here, and what was reviewed. `tools/check-structure` compares the
two marked lists below with the crates actually linked into `cartouche` (normal and build
edges): a shipped crate whose source contains `unsafe`, or that runs code at build time (a build
script or proc macro, TC-4), fails the gate until it's listed here after review.

## Shipped in the binary

| Crate | Pin | Why |
|---|---|---|
| `x11rb` | `=0.14.0`, no default features, `shm` | the X protocol in pure Rust, with no Xlib and no `dlopen` (plan §2); only `crates/display` uses it |
| `rustix` | `=1.1.6` (`std`, `fs`, `mm`, `event`) | the memfd, `mmap` and `poll` behind the shared frame and the extents wait (`crates/display`) |

They pull in `x11rb-protocol`, `gethostname`, `bitflags` and `linux-raw-sys`.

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
<!-- reviewed-unsafe: end -->

### Reviewed: crates with build scripts or proc macros

<!-- reviewed-build: begin -->
- `rustix`: `build.rs` reads the target cfg and selects the backend (`linux_raw` with inline
  assembly here). It runs no external programs and touches no network.
<!-- reviewed-build: end -->

## Test tooling (never shipped)

| Crate | Why |
|---|---|
| `x11rb` in `probe/` (`composite`, `damage`, `record`, `xfixes`) | the flicker gate's probe (plan §6); its own workspace and lockfile, so these features never reach the viewer |

## Development only (tests; never shipped)

| Crate | Why |
|---|---|
| `proptest` (`=1.12.0`, no default features, `std`) | property tests (TS-16): the size planner, orientation composition |
