# Cartouche: implementation plan

Status: draft 3, 2026-12-12.
- The M0 spike is done (docs/perf-baseline.md) and the stack is confirmed.
- Draft 2 was red-teamed by three reviewers, each briefed separately: performance, display and
  design, and build, rules and process. §13 lists what changed and why.
- Owner decisions still open are in §11.

A small, fast image viewer for Linux. Viewing only: no editing, no saving, no metadata panes.

**Target host:**
- Xubuntu 26.04.1, **X11**, xfwm4 4.20 with its compositor;
- 1920×1080 at 60 Hz and 96 dpi;
- i7-8650U (4 cores, 8 threads, powersave governor, turbo).

The X server offers Composite, MIT-SHM (including shared pixmaps), Present, SYNC and RECORD.

**What xfwm4 advertises:**
- `_NET_WM_SYNC_REQUEST`, `_NET_REQUEST_FRAME_EXTENTS`, `_NET_WM_WINDOW_OPACITY`,
  `_NET_WM_BYPASS_COMPOSITOR`, `_NET_WM_USER_TIME`, `_NET_STARTUP_ID` and `_NET_WORKAREA`;
- **not** `_NET_WM_FRAME_DRAWN`.

Its settings include `unredirect_overlays=true` and `placement_mode=mouse`.

A *cartouche* is the oval frame that encloses a name in Egyptian hieroglyphs, and the ornamental
frame round a title on a map: a frame around the thing that matters.

## 1. Goals and budgets

In priority order:

1. **Opening speed:** the shortest time from `exec` to the first frame on screen with the image
   drawn correctly.
2. **No flicker, no jank:** nothing reaches the screen until the image data, size,
   orientation, colour and scaling are final. That means no blank window, no background flash,
   no low-resolution preview replaced by a sharp one, no resize after the window appears, and
   no torn or half-drawn frame.
3. **Minimal UI:** the window holds the image and nothing else. State goes in the window title.

**Not here: video** (owner, 2026-12-26). Cartouche plays pictures that move: silent, short, held in memory,
with no timeline. What has sound, or wants seeking, is for an app of its own in the same family.

Goal 2 limits how goal 1 is met. A progressive "show something, then refine" approach is ruled
out by design (§4.3), not by tuning.

Budgets are medians and p90s from `exec` to visible, measured by `m0b-idle.sh`-style runs: an
idle host, n ≥ 30, interleaved, probe on. They're reports, not gates (§6). The baseline is the
M0b idle run (perf-baseline.md). Targets are for M2's real pipeline. Above the floor, everything
is decode-bound, so the targets come from removing work measured there: no Lanczos for small
reductions, a vectorised oriented write, less CPU contention during the window manager's map.

| Case | M0b idle baseline, median / p90 | M2 target, median / p90 |
|---|---|---|
| Floor: pre-decoded 1280×853 | 79 / 90 ms (WM-bound) | ≤ 80 / 95 ms (hold) |
| PNG 1920×1080 | 116 / 130 ms (WM-bound) | ≤ 105 / 120 ms |
| 12 MP baseline JPEG, 4:2:0 | 166 / 184 ms | ≤ 150 / 170 ms |
| Real photo 3278×5120, Adobe RGB | 176 / 188 ms | ≤ 160 / 175 ms |
| Same photo, progressive | 499 / 516 ms | ≤ 480 / 510 ms; the stretch decoder is the real lever |
| GTK 4 Cairo floor, for reference | 259 / 275 ms | — |

**Gated work counters** are deterministic, so they gate. This is the Engineer control; wall
clock is Protect.
- X round trips before `map_window`: at most a committed number.
- Frames presented before the first correct frame: 0.
- Window geometry changes after map at open: 0.
- Pixels decoded before the first frame: at most the scaled-decode size.
- `frame_ready − wm_ready`, the counterpart of Galley's `loader_wait_us`: always reported, so
  it's always known which side is on the critical path.

## 2. Stack

**Rust, no GUI toolkit, X11 directly through `x11rb`.** Confirmed by M0: 70 ms median to the
image on screen, against GTK 4's best of 221 ms, with zero flicker frames in either
(docs/perf-baseline.md).

Why, measured against the goals and the ladder:

- **No toolkit (Eliminate).** On this host GTK 4's floor is 221–274 ms. It loads 111 shared
  libraries; the x11rb binary loads 3. Removing the toolkit removes its startup cost and every
  repaint path we don't own.
- **`x11rb` speaks the X protocol in pure Rust (Substitute).** No Xlib, no `dlopen`.
- **Pure-Rust decoders (Substitute) narrow the memory-safety bug class, but don't remove it.**
  fast_image_resize and moxcms use SIMD `unsafe` internally. Containment
  is in §7 ("Panics and containment"), and it is weaker than "a panic is caught".
- **X11 only** (owner, 2026-12-12). A Wayland backend would replace only `display`.

Candidate crates. Each is pinned exactly (`=`) and justified in `docs/dependencies.md`
(TC-3, TC-7):

| Need | Crate | Note |
|---|---|---|
| X11 protocol | `x11rb` | `shm`, `present`, `sync`, `randr`; no `allow-unsafe-code`. The probe also needs `composite`, `damage` and `record`, but the probe is outside the workspace (§3) |
| Shared-memory segment | `rustix` (`memfd`, `mmap`) | the one `unsafe` exception (§7) |
| JPEG (baseline and progressive) | `paranoid-jpeg` with DCT scaling, four threads (from 2026-12-20; §11) | No `unsafe`, output equal to libjpeg-turbo's, work metered. It replaced `jpeg-decoder`, which M0b had chosen over zune by instruction count |
| PNG and APNG | `paranoid-png` (from 2026-12-21; §11) | No `unsafe`, samples equal to libpng's, work metered. It replaced `png`, which stays for encoding only (copy) |
| GIF | `paranoid-gif` (from 2026-12-20; §11) | No `unsafe`, indices equal to giflib's, work metered. It replaced `gif` |
| WebP | `paranoid-webp` (from 2026-12-23; §11) | No `unsafe`, pixels equal to libwebp's, work metered. Animation frames are blended and cleared by us, in libwebp's arithmetic. It replaced `image-webp` |
| TIFF | `paranoid-tiff` (from 2026-12-22; §11) | No `unsafe`, samples equal to libtiff's, work metered. Uncompressed, PackBits, LZW, Deflate, fax (Group 3, Group 4, modified Huffman) and JPEG; strips and tiles; grey and palettes of 1 to 16 bits, RGB, CMYK, YCbCr; the full-resolution page. Refused by name: old-style JPEG, Lab, signed and floating-point samples. It replaced `tiff` |
| BMP, ICO and CUR, TGA, QOI, PNM | `paranoid-bmp`, `-ico`, `-tga`, `-qoi`, `-pnm` (from 2026-12-23; §11) | No `unsafe`, work metered, a file cut short shown as far as it goes. An icon's picture past showing gives way to its next best. Refused by name: a JPEG or PNG inside a BMP, fax packing, 64 bits a pixel. They replaced our own decoders (M3), which gave the same pixels |
| PSD and PSB | `paranoid-psd` (from 2026-12-24; §11) | No `unsafe`, work metered. The picture of all layers that Photoshop puts in; in a file saved without it, the thumbnail, and the title says "preview". Layers are not read |
| XCF | `paranoid-xcf` (from 2026-12-24; §11) | No `unsafe`, work metered. The layers put together as GIMP does. GIMP 3's effects are left out, and the title says "shown in part" |
| AVIF | `paranoid-avif`, `paranoid-av1` (from 2026-12-24; §11) | No `unsafe`, work metered. HDR toned down to sRGB. Still and animated, on up to four threads. A layered picture shows its sharpest layer, or the one the file asks for |
| HEIC, a build option | `paranoid-heic`, `paranoid-hevc` (from 2026-12-25; §11) | Built in only with the `heic` feature of `cartouche`, off by default: HEVC is under patents. No `unsafe`, work metered. HDR toned down to sRGB. Still and animated (from 2026-12-27), on up to four threads. Pictures laid over each other (`iovl`), or cut and turned again (`iden`), are shown whole (from 2026-12-26) |
| JPEG XL | `paranoid-jxl` (from 2026-12-24; §11) | No `unsafe`, work metered. Still and animated. HDR toned down to sRGB. A lossy picture is decoded at a half, a quarter or an eighth where that is enough |
| Camera raw | `paranoid-raw` (from 2026-12-24; §11) | No `unsafe`, work metered. The largest JPEG the camera put in the file, through our JPEG path; the title says "preview". The sensor's data is not developed |
| SVG and SVGZ | `paranoid-svg` (from 2026-12-23; §11), fonts found by `fontdb` | No `unsafe`, work metered, memory bounded. Rendered at the target size, never above the intrinsic size; an intrinsic size past the limits is drawn smaller, not refused; SVGZ inflated by us with a 64 MiB cap. **Text is drawn** (owner, 2026-12-13): system fonts, memory-mapped, scanned once per helper only for an SVG with text, starting at probe so the scan overlaps the window manager's map. Measured on the owner's desktop (659 fonts): 43-170 ms warm to cold, against 350-780 ms reading fonts whole. Generic families map to installed fonts (fontdb alone took fontconfig's first preference even when absent). The search for a character the asked font lacks is capped a drawing. Embedded raster images are drawn; linked files are never opened. It replaced `resvg` |
| Colour | `moxcms` | at the target size only (§4.3) |
| Resampling | `fast_image_resize` | 3-channel, sRGB space for the first frame (§4.3) |
| Errors | `thiserror` | |

Rust **1.99.1** is pinned, the version the Rust appendix was checked on, as in Jackstay.

## 3. Repository layout

```
Cargo.toml              workspace; [workspace.lints]; every member [lints] workspace = true
rust-toolchain.toml     1.99.1
deny.toml, clippy.toml
Dockerfile              build image (§8)
check, dev              the gate; run anything in the pinned container
crates/
  format/               Format trait, Source, PixelFormat, ImageInfo, Metadata blobs, Limits
  metadata/             one parser for EXIF, ICC and XMP blobs from any container (§5)
  format-jpeg/ ...      one crate per format family (§5)
  formats/              the registry: the only crate that names every format crate
  pipeline/             sniff → probe → plan → decode → resample → colour → orient+write; no X
  display/              the x11rb adapter
  app/                  main, the state machine, keys, folder navigation, caches
  cp3/                  release-profile fixtures for CP-3 (§7)
  lint-canary/          one deliberate violation per lint, outside default-members (§7)
probe/                  test-only X client (§6): outside the workspace, with its own lockfile
fuzz/                   cargo-fuzz: outside the workspace, with its own lockfile
tools/                  gate steps, planted bugs, bench-startup, fixtures generator
docs/                   plan, dependencies, perf-baseline
```

### Crate boundaries

- **`display` is the only workspace crate that uses x11rb.** This is an Eliminate fix, enforced
  by cargo-deny `wrappers` plus a `confined` grep for re-exports (as Galley does). The probe is
  outside the workspace, so feature unification can't change the app's x11rb features. The
  release is built with `-p app`, and the gate asserts its resolved feature set.
- **Each `format-*` crate depends only on `format`, `metadata` and its decoder crate.**
- **Adding a format is drop-in (owner's requirement):** one crate, one registry line and a
  fixtures directory. Each check below can fail, and each is planted in `prove-checks` (TS-5):
  - `unused_crate_dependencies` is denied on `formats`;
  - a test compares the `format-*` members in `cargo metadata` with the registry's runtime list,
    in both directions (TS-6);
  - per-format fixture-count floors;
  - the per-format no-panic attribute block is checked by the gate (§7).
- **One fuzz target walks the registry**, with a seed corpus per format. That eliminates "a
  format without a fuzz target" as a check anyone needs.

### The spikes

`spikes/` is excluded from the root workspace. It is deleted at the start of M1, behind a git
tag `m0-spike` (Eliminate). The production probe is written fresh against §6, not grown from the
spike's. Until then the exemption is a recorded deviation in CLAUDE.md.

## 4. Architecture

### 4.1 Startup path

```
main thread                                  worker thread
-----------                                  -------------
parse argv
spawn worker(path) ------------------------> open, read head, sniff, probe → ImageInfo
connect to X; ONE pipelined batch:              (dimensions, orientation, ICC/EXIF blobs)
  atoms, _NET_SUPPORTED, _NET_WM_CM_Sn owner,
  _NET_CURRENT_DESKTOP, _NET_WORKAREA,
  RandR monitors, QueryPointer
wait ImageInfo  <---------------------------
monitor = RandR monitor under the pointer
box = workarea(current desktop) ∩ monitor − frame extents
  (asked with _NET_REQUEST_FRAME_EXTENTS only if
   supported; otherwise last-known or estimated)
size = fit(image, box), clamped to a minimum client size
create SHM pixmap of that size (ShmCreatePixmap)
send target + segment ---------------------> scaled decode → resample → ICC → orient, written
create window: final size, background None,      straight into the segment as BGRX (the layout
  position hints centred on that monitor,        derived from the visual's masks and byte order)
  _NET_WM_USER_TIME, _NET_STARTUP_ID,
  _NET_WM_BYPASS_COMPOSITOR = 2
if compositor: opacity 0, map now
wait frame done <---------------------------
set background_pixmap = SHM pixmap; ClearArea (one small request: no Expose wait, no upload)
if compositor: remove opacity; else: map now (the server paints correct pixels at map)
after first frame: startup-notification "remove"; advertise _NET_WM_SYNC_REQUEST;
  fetch the keymap; list the folder; start idle work (§4.5)
```

- **The window is created at its final size and never resized at open.** It is sized for the
  work area on the monitor under the pointer and asks for that size (USSize); the window
  manager places it by its own policy, as the owner's `placement_mode=mouse` (owner,
  2026-12-16: the window used to set USPosition, centred in a work area that spans every
  monitor, which overrode xfwm4's placement). The centred position it is created at counts
  only without a window manager. A **minimum client size**, configurable per axis with a default of 128×128 (§4.9),
  keeps a tiny image (2×2, say) from making a tiny window. It leaves room for the window
  manager's buttons and some of the title. The image sits centred in the background colour.
  Whether the window manager's own minimum frame width can still grow the window after map was
  tried in M2 (2026-12-13, Xvfb, floor blank): xfwm4 keeps 1×1, 10×10 and 60×10 clients at
  their planned size and draws its frame around them, so the floor never needs raising there.
  The floor stays the owner's choice of look, not a workaround.
- **With a compositor (`_NET_WM_CM_Sn` has an owner):** map at once with
  `_NET_WM_WINDOW_OPACITY` 0, so the window manager's ~65 ms of framing overlaps the decode.
  Remove the opacity after the first draw. **The opacity guard is required on xfwm4.** M0b
  showed xfwm4 drawing the frame and title bar of an undrawn window up to 126 ms before its
  content, and opacity 0 hides the frame too (perf-baseline, M0b). Compositors that fade
  windows in are a known residual (§12).
- **Without a compositor:** the frame is set as the window's `background_pixmap` before map, so
  the server paints correct pixels during the map itself. This is the measured `bgpixmap`
  variant: a 69.6 ms floor with the best tail, p90 79 ms. M0b confirmed it with compositing
  off: mapping at once showed the frame around a see-through client for up to 150 ms, while
  `background_pixmap` before map showed both together. It costs about 25 ms on 12 MP, the lost
  overlap. It's a Substitute fix: correctness comes from the server, not from timing.
- **Drawing is `background_pixmap` plus `ClearArea`, not a client upload on Expose.** The worker
  writes into a shared pixmap, so the draw is one small request whenever the window manager's
  server grab ends. M0 measured `put_image` waiting behind the grab (PNG: rendered at 61 ms,
  drawn at 91–96 ms). Fallback when MIT-SHM is missing or attaching fails (ssh, VNC, a container
  with its own IPC namespace): `put_image` into a pixmap with BIG-REQUESTS.
- **The sync counter is advertised at window creation.** M0b: xfwm4 sends no sync request at
  map, and visible time didn't change.
- **The frame-extents request is kept:** it costs 0.8–1.0 ms. A wrong estimate made the window
  manager resize the window after map. A window manager that advertises the request but doesn't
  answer within 100 ms gets decorations assumed large (16, 16, 48, 16 px), so the window errs
  small and still fits. One that doesn't support it gets none. The timeline records which
  (`extents=wm|estimated|none`), and xtest requires `wm`.
- **Visuals and pixel layout.** The pixel layout comes from the visual's masks and
  `image_byte_order`. Depth 24 and 32 TrueColor are supported. Depth 30 and 16 (VNC) are
  refused with a clear error naming the visual (decided in M2; tested in `display::layout`).
  Drawing them is a later addition if anyone asks.
- **Nothing in the viewer draws text.** No fontconfig, no D-Bus, no locale or keymap work before
  the first frame.

### 4.2 Frames, buffers and presentation

- **`Frame` is the only thing that reaches the screen.** Only `pipeline::render` can build one,
  and it carries the geometry and view state it was rendered for. `display::present` refuses a
  frame of the wrong size. This check is **necessary, not sufficient:** the "current size" is the
  last ConfigureNotify, and the server may already be at another size. It is paired with the
  rules below. Repainting from the retained pixmap on Expose isn't a "present" and is never
  refused.
- **Buffers.** At least two SHM pixmaps. One is reused only after its `ShmCompletion` or
  `PresentIdleNotify`, and the `Frame` type owns the buffer state, so writing into a segment the
  server or compositor is still reading can't happen (Engineer). An abandoned decode (§7) owns
  its buffer for life.
- **After the first frame,** later presents are one `CopyArea` of a finished pixmap, animation
  on absolute deadlines. `PresentPixmap` with a target MSC, planned here first, was assessed on
  2026-12-21 and not adopted:
  - *Tearing:* none to remove on the target host. The server runs a `CopyArea` whole, and the
    window stays composited, fullscreen included.
  - *Judder:* almost none to remove. What a target MSC takes away is the spread in when presents
    land, not the rounding of a delay to 60 Hz, which it shares. Measured lateness (M6, below) spreads
    over 0.4 ms at 50 fps and 1.2 ms at 300 ms frames. Resampled in a model of a 60.05 Hz
    display, at delays from 16 to 100 ms, that shows at most 0.14% of frames (the 50 fps
    lateness) or 1.3% (the slower) one refresh longer or shorter than ideal timing would. The
    model leaves out the compositor's own timing, which was not measured.
  - *Dragging:* motion events are already reduced to the latest before each render.
  - *Cost:* a second present path with its own idle events and buffer lifetimes. Copying at a
    vblank may also reach xfwm4 a refresh late; expected, not measured.

  Reopen it if judder is seen on screen, or for a host with no compositor, where a `CopyArea`
  can tear.
- **Gravity.** `bit_gravity = Center` while resizing. During a resize the background is the
  background colour (§4.9), so newly exposed areas are that colour, never garbage.
- **Resize.** Basic `_NET_WM_SYNC_REQUEST` (counter, 64-bit value from the ClientMessage, set
  after the frame for exactly that ConfigureNotify is drawn) only paces xfwm4's interactive
  resize. It doesn't make the compositor hold the old frame, because xfwm4 has no
  `_NET_WM_FRAME_DRAWN`. The counter is also set when no ConfigureNotify follows, so the window
  manager never waits out its timeout. How a resize looks is an owner decision (§11).
- **Fullscreen is pre-staged.** The target size is known from RandR, so:
  1. render that frame;
  2. set it as `background_pixmap` with ForgetGravity;
  3. send `_NET_WM_STATE_FULLSCREEN`.

  The server repaints the resized window with the right pixels inside the resize itself.
  `_NET_WM_BYPASS_COMPOSITOR = 2` keeps xfwm4 from unredirecting the fullscreen window
  (`unredirect_overlays=true`), so it stays composited and tear-free. Leaving fullscreen is the
  mirror image.
- **Next/previous keeps the window's size.** A new image is fitted inside the current window.
  The size floor for a tiny first image is an owner decision (§11).

### 4.3 Decode, scale and colour

**Order, chosen on M0 and red-team numbers:** scaled decode → resample → ICC to sRGB at the
target size → orientation folded into the final BGRX write into the SHM segment.

- **Colour at the target size:** moxcms takes 61–72 ms at full resolution and 1.5–2.3 ms at the
  target. A profile whose conversion leaves a 16-level colour cube unchanged (sRGB, common in
  camera files) is skipped after that 4096-pixel probe, so no whole-frame pass runs.
- **Resampling** is 3-channel (RGB) and in sRGB space, with alpha premultiplied where present.
  Linear light took 88–94 ms against 22–24 ms. The same space is used for every later re-render,
  so an image never changes look between the first frame and a zoom or resize. JPEG's DCT
  downscaling is in gamma space too, and that's documented, not hidden. Lanczos overshoot is
  clamped.
- **Filter:** Lanczos3 for reductions, chosen in M2 by measurement. In the warm pipeline,
  1920×1080 to 1860×1046 takes 13.3 ms with Lanczos3, 12.5 with Box, 11.4 with Catmull-Rom and
  11.0 with Bilinear (2026-12-13): the cost is mostly fixed, not the filter's taps. Against
  Pillow's Lanczos at the bench scales, Catmull-Rom is 1.0 level apart on average (max 9),
  Bilinear 2.4 and Box 2.6–4.1. Under 2 ms is not worth a softer image. Resampling RGB as RGBX
  (fast_image_resize's four-channel path) was slower, 23 ms.
- **Overflow checks** stay on in the release profile for every crate (ER-7). Turning them off
  for jpeg-decoder and fast_image_resize changed neither decode nor resample time measurably
  (2026-12-13), so the shipping profile costs nothing here.
- **Memory first-touch:** the shared frame is mapped with `MAP_POPULATE` on a helper thread
  while the decode runs, so the write finds its pages (the write of a 1860×1046 frame went from
  6 ms to 3.3 ms). The margins alone are filled, not the whole frame first. A successful helper
  is reaped after the present, and exits without freeing its memory. malloc huge pages
  (`glibc.malloc.hugetlb=1`) saved 2–3 ms in each of decode and resample under Xvfb; not adopted
  until the desktop baseline shows its p90 (memory compaction can stall).
- **JPEG decoder:** `paranoid-jpeg` (2026-12-20, §11; `jpeg-decoder` until then, chosen in M0b
  over zune-jpeg by instruction count) with DCT scaling, the smallest of 1/8, 1/4, 1/2 or 1/1
  that covers the target on both axes, for baseline and progressive alike. The size hint is in **stored** (pre-orientation) axes, or orientations 5–8
  pick the wrong scale; a property test covers it.
- **Entropy decoding is the wall.** About 70% of a scaled baseline decode is Huffman, and about
  half of a progressive one is AC refinement. libjpeg-turbo needs 1.5–1.9 times fewer
  instructions. Closing that gap means writing our own entropy decoder (a lookahead-table bit
  reader and AC refinement), a milestone-sized Substitute fix. That's an owner decision (§11).
- **No progressive display, and no embedded previews.** The camera's MPF or EXIF preview is
  dropped. It is stale after edits, export pipelines strip it, and showing it then the real image
  would break goal 2.
- **Bit depth:** 16-bit and float sources are resampled at full precision and quantised to 8 bits
  once, at the end (dithering decided in M3).
- **Alpha** is composited after resampling over the transparency underlay (§4.9; owner,
  2026-12-12): a black-and-white checker by default, a colour, or a tiled image. The margins
  around the image are the separate `background` colour.
- **The monitor is assumed sRGB in v1.** `_ICC_PROFILE` on the root is absent on this host.
  Reading it later costs one property read.

### 4.4 Correctness of what is shown

- **Orientation** comes from the shared metadata module, wherever the container keeps it (§5).
  The size used to plan the window is the oriented size.
- **Every rule has a pixel test** against a reference made by an independent decoder (§9).

### 4.5 Viewing features (v1)

| Feature | Keys and mouse | Notes |
|---|---|---|
| Fit to window | `0`, `F` (Shift+f), `KP_0` | **fit never upscales** |
| Actual size (1:1) | `1`, `KP_1` | centred on the pointer if over the image |
| Zoom | wheel (owner, 2026-12-14), `plus`/`KP_Add`, `minus`/`KP_Subtract` | about the pointer; smooth below 300%, nearest-neighbour from 300% |
| Pan | drag, arrows when zoomed | copies from a pre-rendered pixmap at that zoom |
| Next / previous | Right/Left (not zoomed), Page Down/Up | the wheel zooms instead (owner, 2026-12-14) |
| First / last | Home / End | |
| Fullscreen | `f` (owner, 2026-12-26), `F11`, double-click without movement | pre-staged (§4.2) |
| Animation pause / play | Space | |
| Animation frame step | `period` / `comma` by keysym, from any level | backwards from the frames held (§5) |
| Close the window, immediately | `q`, `w`, Ctrl+Q, Ctrl+W (owner, 2026-12-12) | no confirmation, no teardown work first |
| Leave fullscreen | Escape | Escape doesn't close the window |
| Flip horizontally | `m` (owner) | a view transform, not an edit: the file is never touched |
| Flip vertically | `v` (owner) | as above; `v` and Ctrl+V are distinct by modifier |
| Rotate 90° clockwise | `r` (owner) | a view transform, like the flips |
| Rotate 90° counter-clockwise | `R` (Shift+r; owner) | as above |
| Tile | `t` (owner, 2026-12-13) | toggles a tiled view, for images under `tile_max` (below); M4 |
| Copy image | Ctrl+C (owner) | §4.8, M8 |
| Paste image | Ctrl+V (owner) | §4.8, M8 |

- **After the first frame, in idle time:**
  - decode at full resolution with zune into a mip pyramid, within the memory budget;
  - zoom renders only the viewport, from the nearest level at or above the target;
  - pan copies from a pixmap pre-rendered at that zoom, so nothing is resampled during a drag;
  - the first frame's DCT scale covers the monitor whenever that costs the same, so fullscreen
    needs no re-decode.
- **When a re-render is slow,** for example the first zoom on a large progressive JPEG, the old
  frame stays and the title shows work in progress. No intermediate frame is shown.
- **Memory budget,** in bytes, with a counter gate:
  - a rendered frame is up to 7.7 MB;
  - a 24 MP RGBA source is 96 MB, plus 33% for the pyramid;
  - neighbours are prefetched at display size only;
  - animation frames are cached at display size within a cap.

  Over budget, the full-resolution decode is skipped and zoom decodes on demand.
- **Folder navigation:**
  - The folder is listed after the first frame. Sort is natural and case-folded over `OsStr`
    bytes, so non-UTF-8 names work.
  - Navigation uses the symlink's own directory, not the target's. Hidden files are excluded
    unless the argument is one. Several argv entries form the navigation set.
  - The folder is sniffed in the background after the first frame. `12/48` appears in the title
    only once the count is known.
  - A file deleted between listing and open is skipped and noted. The folder is listed again on
    wrap-around.
- **Tiling (owner, 2026-12-13; M4).** `t` toggles the image repeated edge to edge, for
  textures and patterns:
  - offered only for images smaller than `tile_max` (default 1024×1024) on both axes;
  - turning it on doubles the window on both axes, to show a 2×2 grid; growing the window shows
    more tiles, and maximising or fullscreen fills the screen with them;
  - tiles are at 1:1, anchored at the window's top-left corner, so the grid never moves while
    the window grows.

  Proposed until the owner says otherwise: a doubled window that would not fit the work area is
  sized to fit instead; `t` again restores the window to its size before tiling; on an image at
  or above `tile_max`, `t` does nothing and the title says why for a moment. Transparent pixels
  show the transparency underlay, as untiled. View transforms (`m`, `v`, `r`, `R`) apply to each
  tile. Every tiled frame is still presented whole (goal 2).
- **Keyboard without xkbcommon.** ICCCM keysym selection covers Shift, Lock, NumLock with the
  keypad, and group/Mode_switch. Under a non-Latin group, group 1 is the fallback for letters.
  The table is refreshed on MappingNotify. Keys are bound by keysym, so `.`/`,` work on any
  layout.

### 4.6 Minimal UI: no text in the window

- **The window title carries state:** `name.jpg — 4032×3024 — 37%`, `— 12/48`,
  `— paused 3/17`.
  - It's updated on pause and step, never per animation frame, since each update repaints the
    decorations.
  - `_NET_WM_NAME` is UTF-8. `WM_NAME` gets a lossy Latin-1 copy (ICCCM `STRING`).
  - Names are sanitised: control characters and bidi overrides such as U+202E are replaced, so
    a file name can't spoof the title.
- **Errors** (owner, 2026-12-12):
  - The message goes in the **title**, and stderr gets the error's kind and code, not the path
    (DP-3).
  - The window shows **Cartouche's logo** centred on the background colour. This is
    ImageMagick `display`'s convention (logo on error, message on the console), improved by
    putting the message in the title.
  - The logo is compiled in as a pre-rendered raster at a few sizes, so the error path needs no
    SVG renderer and no font. Drawing text in the window is ruled out: it would bring in a font
    stack.
  - When `probe` fails, the window opens at a fixed 640×480.
  - The logo and icon (owner-approved, 2026-12-13): `assets/logo.svg`, a cartouche around a sun
    resting between two hills. `tools/gen-logo` renders the icon sizes (16 to 512, plus
    scalable) for M7's install, and the 128- and 256-pixel error-state rasters compiled into
    the app. The error frame shows the largest that fits with a 16-pixel margin, or the
    background alone in a smaller window; xtest's error scenarios check it pixel for pixel.
  - The GitHub social preview, `assets/banner.png` (1280×640), comes from `assets/banner.svg`
    through `tools/gen-banner`. It is uploaded by hand: GitHub has no API for it.
- No menus, toolbars, dialogs or on-screen controls, animation included (owner, 2026-12-12):
  keys only. `--help` lists the keys. The one configuration file is §4.9.

- **Flips and rotations** form one view transform. It is one of the 8 elements of the
  square's symmetry group, composed after EXIF orientation and applied in the same folded write
  (§4.3). Stored as a single enum, any sequence of `m`, `v`, `r` and `R` reduces to one of 8
  states. A property test checks the composition table, for example that `r` four times is the
  identity and `m` then `r` equals `R` then `m`.
  - **A flip re-presents from the cached screen raster,** with no decode.
  - **A rotation swaps the aspect ratio,** so the image is fitted again inside the unchanged
    window. When the cached raster is at least as large as the new fit, the frame is rendered from
    it with the final filter. When it isn't (a landscape image in a portrait window, rotated),
    the source is resampled again and the old frame stays until the new one is ready (goal 2).
  - The transform resets when the image changes. The title shows it, for example
    `— rotated 90°, flipped H`.
  - **Ctrl+C copies the image as shown,** with the transform applied (§4.8). Flip, rotate and
    copy cover most quick image edits without opening an editor. Cartouche still never writes a
    file.

### 4.9 Configuration (owner, 2026-12-12)

- One optional file: `$XDG_CONFIG_HOME/cartouche/config` (default `~/.config/cartouche/config`),
  `key = value` lines, `#` comments. It's parsed by a small strict parser of our own (no TOML or
  serde dependency). Reading and parsing it costs microseconds, done on the main thread while
  the worker probes the image.

  | Key | Default | Meaning |
  |---|---|---|
  | `min_width` | `128` | minimum client width in pixels; **blank = no floor on that axis** |
  | `min_height` | `128` | minimum client height in pixels; blank = no floor |
  | `background` | `#000000` | colour of the margins around the image |
  | `tile_max` | `1024x1024` | the largest image `t` tiles (§4.5): smaller on both axes (owner, 2026-12-13; M4) |
  | `transparency` | `checker` | what shows through transparent pixels: `checker` (black and white 16-pixel squares anchored at the image's top-left, which is white), `#rrggbb`, or an image file tiled at 1:1 from the image's corner (an absolute path or `~/...`; read only when an image has alpha; if it can't be opened, the checker, and the title says why) |

- **It's outside data (BD-1), parsed all or nothing.** An unknown key, a malformed value or an
  out-of-range number makes Cartouche ignore the whole file and use the defaults. It says so in
  the title (`— config error: line 3`) and on stderr, and still opens the image. A typo in the
  config shouldn't stop the viewer, and a half-applied config would be worse than none.
- There are no other settings in v1. A key is added only when trial and error shows a default
  can't suit everyone, as with these three.

### 4.8 Desktop integration (M8; owner, 2026-12-12)

- **Drag and drop in (XDND).** The window advertises `XdndAware` (version 5) and accepts
  `text/uri-list`. A drop runs the normal open process on the first `file://` URI:
  percent-decoded to bytes, never assumed UTF-8, with non-local URIs refused with a title
  message. Left/Right then step through that file's folder exactly as for a file given on the
  command line. Dropping several files makes them the navigation set, as several argv entries
  do. A drop runs the same "present only final frames" path, so the old image stays until the
  new one is ready.
- **Which files Left/Right visit, and how non-images are filtered out.** The folder is listed
  after the first frame and sorted by name: natural order (`img2` before `img10`), case-folded,
  over the raw `OsStr` bytes. A file is kept only if the format registry recognises its
  **content**, its magic bytes, never its extension (§5). TGA, which has no magic, is the one
  exception: kept only with a `.tga` extension and a fully valid header. The sniff reads at most
  the first 4 KiB of each regular file, in the background after the first frame, so it never
  delays opening. Until a neighbour has been sniffed, Left/Right sniff on demand, so
  navigation is correct before the background pass finishes. A file that sniffs as an image but
  then fails to decode is shown as an error in the title, and Left/Right go on past it.
  Directories, sockets, FIFOs and unreadable files are skipped without being opened.
- **Ctrl+C copies the displayed image at full resolution.**
  - Cartouche takes the `CLIPBOARD` selection and offers `image/png` (plus `TARGETS`).
  - The PNG is encoded **on request**, from a full-resolution decode with EXIF orientation and
    any flips applied, so that what is pasted looks like what is shown. Encoding happens on a
    worker thread, and the copy itself costs one `SetSelectionOwner`.
  - Large images are sent with the INCR protocol.
  - On close, if Cartouche still owns the clipboard, it hands the data to the clipboard manager
    (`CLIPBOARD_MANAGER` / `SAVE_TARGETS`, as Jackstay implements), so a copy outlives the
    window. Without a clipboard manager, the copy dies with the window. That is the X11 model,
    and it's documented.
  - Colour: the copy is sRGB-converted pixels with no ICC profile attached. Copying the original
    file's bytes is a possible later option.
- **Ctrl+V pastes an image from the clipboard.**
  - Cartouche asks the `CLIPBOARD` owner for `TARGETS` and picks the best image target it can
    decode: `image/png` first, then any other `image/*` the registry knows.
  - The data is received into memory (INCR for large transfers, with `Limits` applied to the
    declared and received size), then shown through the normal pipeline from a memory `Source`.
  - The title reads `<clipboard> — 1920×1080 — 100%`. Left/Right do nothing for a pasted image,
    since there's no folder.
  - If the clipboard holds no image, the current image stays and the title says so briefly.
- **`--from-clipboard`** runs the paste path at startup instead of opening a file. The selection
  round trips to the owner happen while the window manager frames the window, and the same
  first-frame rules apply. With no image on the clipboard, the window shows the error state
  (§4.6), and the process exits non-zero after the window is closed.
- **The clipboard is outside data (BD-1):** size-capped, parsed through the registry like any
  file, with a deadline on a clipboard owner that never answers.

### 4.7 Threads

- **Main thread:** X events and the state machine. It never blocks on a file or a decode.
- **Decode workers:** a small pool, with the current image first, then neighbours, then idle
  full-resolution work. Workers hold no locks shared with the main thread and communicate only
  through channels. This is an Eliminate fix: a poisoned lock can't turn one decoder panic into
  a viewer exit. Results are tagged with a generation counter, and stale ones are dropped.
- **Containment** is in §7.

## 5. Formats (v1)

JPEG, PNG and APNG, GIF, WebP (still and animated), TIFF, BMP, ICO and CUR, TGA, QOI, PNM, and
SVG and SVGZ. Not in v1: AVIF, HEIC and JPEG XL. AVIF came on 2026-12-24, by a decoder of our own (§11). HEIC,
a build option, came on 2026-12-25, by our own too. JPEG XL came the same day as AVIF, by our own too.

### The interface (draft 3)

```rust
pub trait Format: Send + Sync {
    fn name(&self) -> &'static str;
    fn mime_types(&self) -> &'static [&'static str];
    fn magic(&self) -> Magic;               // Strong(bytes) | Weak(bytes) | Content(fn) | None
    fn probe(&self, src: &mut dyn Source, limits: &Limits) -> Result<ImageInfo, FormatError>;
    fn decode(&self, src: &mut dyn Source, info: &ImageInfo, hint: StoredSizeHint,
              limits: &Limits) -> Result<Decoded, FormatError>;
}
pub struct ImageInfo {
    stored: Size,               // before orientation
    pixel: PixelFormat,         // Gray/GrayA/Rgb/Rgba × U8/U16/F32, Cmyk, Ycck (+ Adobe inversion)
    alpha: AlphaState,          // None, Straight, Premultiplied
    meta: MetadataBlobs,        // raw EXIF, ICC (reassembled), XMP, PNG gAMA/cHRM/sRGB
    frames: FrameCount,         // Known(n) | Unknown (GIF) | Still
    pages: Vec<PageInfo>,       // TIFF IFDs, ICO entries: the policy picks one
}
```

- **`Source` is seekable,** not a 64 KiB head. WebP's EXIF chunk comes after the image data, and
  JPEG ICC profiles span several APP2 segments.
- **`metadata` parses the blobs once,** for every container. It handles orientation from EXIF,
  with XMP as the fallback, and a per-format policy for which applies. A profile whose colour
  space doesn't match the pixels is ignored. EXIF `R03` (Adobe RGB, no ICC) is honoured.
- **Pages:** TIFF picks the full-resolution IFD (NewSubfileType 0, not the reduced-resolution
  subfile). ICO and CUR pick the best entry at or above the target, PNG-in-ICO included.
- **Animation:**
  - Covers loop count, GIF disposal including restore-previous (a saved canvas), APNG blend and
    dispose ops, the APNG default image that isn't part of the animation, and GIF frames larger
    than the logical screen.
  - Frames are composed in full before they're cached. Delays of ≤ 10 ms are clamped to 100 ms,
    as browsers do; a 20 ms delay stays 20 ms. A test checks this against browser behaviour.
  - Frames are scheduled on absolute deadlines.
  - No format here can be read backwards, so stepping back shows a frame still held, or replays from
    frame 0, which holds the frames before it anew (§11, 2026-12-26).
- **Sniffing:** the registry is ordered by magic strength. SVG is content-sniffed within the
  first 4 KiB (BOM, XML declaration and comments allowed), and SVGZ is gzip plus that check. TGA,
  which has no magic, is accepted only when the extension says `.tga` and the full header
  validates. A format without magic is exempt from "refuses every other format's fixtures".
- **Limits** cap dimensions, pixels and bytes. The file is refused before it is read if it is
  not a regular file or is over `max_bytes` (512 MiB), and `probe` refuses before any
  allocation. Third-party decoders don't all honour the limits they're given, so what they use
  is measured: `formats/tests/peak.rs` decodes a 12 MP file per format and holds its peak
  resident memory under a measured ceiling per output pixel (PNG 4, baseline JPEG 6,
  progressive JPEG 9, JPEG XL 30 bytes). It reads `VmHWM` after resetting it through
  `/proc/self/clear_refs`, so it needs no `unsafe`: a counting allocator would be a second
  exception. Each new format adds a large fixture and a ceiling. In the viewer, the helper's
  `RLIMIT_AS` (8 GiB) absorbs a decoder that runs away anyway (Protect).

## 6. Measurement

### First frame (report)

- **`tools/bench-startup`:**
  - an idle host, n ≥ 30 interleaved in ABBA order, with medians, p90 and a bootstrap 95%
    confidence interval on differences;
  - it records the CPU governor, frequency and thermal state, and refuses to run under load
    unless forced.
- **Two timers:** the app's own timeline, with no probe running, and the on-screen root-grab
  probe, which is host-only. The pair is the overhead control.
- **Cold cache:** `posix_fadvise(DONTNEED)` on the binary and the file.
- **Fixtures:** generated fixtures whose properties the generator checks (4:2:0 or 4:2:2,
  progressive, orientation, ICC), plus a small corpus with recorded licences:
  - a camera original with MPF;
  - an export with an Adobe RGB profile;
  - a mozjpeg progressive web image.

  None of them carries personal EXIF data (DP-1).
- **The phone-video calibration** of compositing to photon, done once, is Administer, and it's
  deliberate: xfwm4 offers no frame-timing feedback.
- **Instruction counts** would make decode gateable. They need `perf_event_paranoid` lowered on
  the host, which is the owner's decision (§11).

### The flicker gate: three independent layers

The probe must not share the app's assumptions. The red team showed that a probe that takes the
app's own first frame as "correct", or that copies xfwm4's damage rule, proves nothing.

1. **Protocol oracle (gated, deterministic; Substitute).** Under Xvfb in Docker, the X RECORD
   extension logs the app's requests on the server side. The gate asserts:
   - before the one full-frame present for the window there is no `background_pixel`,
     `ClearArea`, `PolyFillRectangle` or partial image write to it;
   - no `ConfigureWindow` after map;
   - with a compositor present, opacity 0 is set before map and removed only after the present;
   - without one, `background_pixmap` is set before map.

   It doesn't depend on the app's own counters.
2. **Pixel probe under Xvfb (gated, N runs; Engineer).** The probe acts as the compositing
   manager in a **strict** policy: a window is shown from map, opacity is honoured, and every
   Damage and map is snapshotted. Snapshots are compared with **reference renders made by
   ImageMagick, Pillow or rsvg-convert**, not with the app's own output. The title bar is
   watched too: a frame visible before its content counts as flicker (M0b). Scenarios: open,
   resize, fullscreen, next and previous, zoom and animation.
3. **On-screen root-grab probe on the real host (report).** This is the M0 tool, rewritten,
   against real xfwm4. It runs before each milestone closes.

- **Plants** are source patches applied to a copy of the tree, never runtime flags in the release
  build. They are: a background pixel; a frame drawn in two halves with a delay; wrong size then
  resize; wrong orientation; the opacity guard removed; and an upload before the background is
  set. Each must fail layer 1 or 2 for its stated reason.
- **M1 starts with a spike of xfwm4 and Composite under Xvfb in the image** (without D-Bus, with
  `docker run --init`), before the gate depends on it.

## 7. Paranoid Rust rules

The [Paranoid Rust appendix](https://github.com/odclcslkrpb5k/paranoid-typescript/blob/2f925ff0997968fb251b430bdbba0f41ed371e76/appendices/rust.md)
applies in full.

### The standard at 2f925ff (2026-12-25)

About 150 commits since `2223631`, all read. What they changed here:

- **CD-8, state replaced together is one value** (Eliminate): what belongs to the picture shown was 12
  fields of the session, reset one by one in three places. It is now one `Picture`, made whole for each
  new picture. No field had been forgotten so far.
- **SH-10, one gate at a time** (Engineer): `./check` takes a lock and refuses a second run in the same
  copy (step "one gate at a time"; plant `two_gates_at_once`).
- **SH-14** (Engineer): `inherit_errexit` in every script, without which a step that fails inside `$(...)`
  is passed over (check-structure §8; plant `errexit_lost_in_substitution`). `./dev` shows the output of
  the image build that failed, where it used to build again to show it.
- **TC-4, the age of every locked version** (Engineer): `tools/crate-ages`, a gate step, refuses one
  younger than 7 days, by the registry's own time (plant `young_locked_version`). The youngest of the 59
  was 14 days old.
- **DE-9, the installer from the files to be published** (Engineer): `tools/publish` runs it first in a
  clean container of the same Ubuntu, with no network.
- **TS-7, a file that is named is there** (Engineer): check-structure §9b (plant `named_file_missing`).
- **TS-5, SH-11, a mutant's verdict** (Engineer): the first failed test ends the others, and the last
  run's results go before anything can refuse the new run. A test that never ends fails after 3 minutes
  (`.config/nextest.toml`; plant `test_never_ends`).
- **TS-6, the fuzzer's own count** (Engineer): `tools/fuzz` wants its line `Done N runs`, and takes the
  targets' names from cargo-fuzz.
- **AD-2, unreviewed panics are marked** (Engineer): `panic-sites --record` marks each line it adds, and
  the gate refuses the mark.
- **Met before:** CD-10 and BD-11 (a decoder reads nothing outside its bytes, and an SVG opens no file
  it names), BD-10's meters (in paranoid-codecs), features in every step (`--all-features`), `Xvfb
  -noreset`, AG-17 (§11 records the owner's decisions).
- **Not for this project:** what concerns databases, rewrites (AD-8, AD-9), and files a user cannot
  get back (TS-25: Cartouche writes none).

### The standard at 2223631 (2026-12-20)

AD-2's own-function filter and `invoke`, CD-6's per-crate list through a linked clippy.toml, and
CD-9's check (no longer proposed), all from this project's proposals: met, as described in
"The standard at 9810935" below.

### The standard at b663537 (2026-12-20)

SH-14, from this project's proposal: every shell script is one compound command, read whole
before it runs. Met: all 23 under `tools/`, `.githooks/`, `check`, `dev` and `install.sh`,
checked by tools/check-structure §8 (plant `script_unwrapped`). Claude's hooks under `.claude/`
run for milliseconds and are left as they are.

### The standard at 9810935 (re-read 2026-12-20)

Changes since `beefb80` and where Cartouche stands. Six came from this project's own proposals.

- Met:
  - SV-20 (helpers fork from a long-lived thread): the decoder is spawned on the main thread.
  - TS-5 (a plant meant for a test must not fail at lint first): prove-checks asserts the step.
  - SH-7 (a benchmark names its measure): M0b counted instructions; the JPEG bar is wall time.
  - Git pins (TC-3): a full commit, required by the gate; a second commit of a git crate is
    refused too (plant `git_crate_twice`); tools find crate files through `cargo metadata`.
  - Dependency lints do not travel (TC-7): the `unsafe` scan runs on source at every pin.
  - Unsafe- and thread-affecting features (TC-7): listed in `docs/dependencies.md`.
  - Peak memory per process (TS-6): `peak.rs` refuses to run outside nextest's process per test.
  - CD-9 (a non-obvious constant says what it is and why, PROPOSED): the constants that lacked a
    comment have one.
  - AD-2's panic inventory (met 2026-12-20): `tools/panic-sites` builds each crate under the
    no-panic block to LLVM IR and lists the calls from its own functions to a panic entry point;
    the gate compares them with the reviewed `docs/panic-sites.txt` (plant `new_panic_site`).
    Adapted from paranoid-codecs'. It found one to remove: the SVG font scan's `thread::spawn`,
    which panics when no thread can be had (the helper's address-space cap); now
    `thread::Builder::spawn`, its error ignored.
    **From 2026-12-21 the standard's own `panic-sites` and `prove-checks`** (its `tools/rust`,
    pinned in the Dockerfile) replace the scripts here. The owner's condition: as good or better,
    rejected if they miss a bug or a class of bug that ours catch. Tried side by side: on a
    crate of 60 functions with a panic each, ours listed nothing theirs did not, and theirs 26
    that ours missed (plain indexing and arithmetic in small functions among them); on
    Cartouche, everything in our record is in theirs. On a toy gate with 17 planted bugs, theirs
    did as well or better on each: ours accepted three it should not have (a reason the gate
    prints anyway, one any failure meets, a killed gate), hung on one and stopped at one. What
    ours did and theirs does not, finding the crates by itself, tools/check-structure §3b now
    does (plant `panic_crate_forgotten`).
    **rust-checks joined them the same day** (hidden characters, unexplained constants, workspace
    lints, test floors, and a review on record for every tool pin), on the same condition, once
    three things ours caught and it missed were corrected there. It sees more than ours did: eight
    more kinds of hidden character, source code named as an image with a NUL in it, constants set
    from an expression. Every review is in docs/tool-reviews.md.
  - CD-6, a decoder reaches nothing outside its bytes (met 2026-12-20): each crate that reads
    outside data, but the pipeline, links its clippy.toml to `tools/decoder-clippy.toml`, which
    refuses hashed collections, clocks, files, the environment, output, exit, threads, the core
    count and fontdb's font loading (tools/check-structure §9; plants `decoder_reads_env`,
    `decoder_lint_unlinked`). Two exceptions, each an `#[expect]`: JPEG's core count, SVG's
    system fonts.
  - CD-9's check (met 2026-12-20; rust-checks since 2026-12-21): a constant set from a literal
    with no comment on it or its group is refused (plant `constant_unexplained`).
  - BD-10 for every decoder (2026-12-20; the last five 2026-12-23): each meters its own work in
    paranoid-codecs, whose gate holds its cost per unit, under our `Limits::max_work` (2^34 units,
    about 17 s). Here a conformance test holds that the limit reaches every decoder (plant
    `png_work_uncharged`), and a peak test that a few bytes claiming a large image cost no more
    than that image's one buffer. Deviation: buffers are sized by the image, within the limits, not
    by the target, except where a format has a reduced decode; the pipeline resamples after.

### Lints (Galley's set, plus what this project needs)

- **`[workspace.lints]`, with `[lints] workspace = true` in every member,** which the gate checks.
- **rust:**
  - `unknown_lints = { level = "deny", priority = -100 }`;
  - `rust_2018_idioms` at priority -1;
  - `unsafe_code = "deny"`. Not `forbid`: an `allow` under `forbid` is error E0453;
  - `unused_must_use`, `missing_debug_implementations`, `unreachable_pub`.
- **clippy:**
  - `pedantic` at priority -1;
  - `allow_attributes` and `allow_attributes_without_reason`: exceptions are
    `#[expect(lint, reason = "…")]` only (LN-8);
  - `panic_in_result_fn`, `unwrap_in_result`, `as_conversions` (pixel and geometry casts are
    BD-2 coercions), `wildcard_enum_match_arm`, `let_underscore_must_use`, `map_err_ignore`;
  - `dbg_macro`, `print_stdout` and `print_stderr`, with stderr reached through one sanctioned
    function (`disallowed_methods`, DP-3).

  `clippy.toml` carries the test-only allowances.
- **The no-panic block** (`indexing_slicing`, `arithmetic_side_effects`, `unwrap_used`,
  `expect_used`, `panic`, `string_slice`, `unreachable`, `todo`, `unimplemented`) goes at the top
  of `pipeline`, `metadata` and every `format-*` crate. The gate requires that exact block in each
  of them, with a plant.
- **The lint canary** proves each lint fires and each group's priority holds (CP-3). The gate
  greps clippy's output for `^warning`, because `-D warnings` misses clippy's configuration
  warnings.
- **Profiles:** `overflow-checks = true` in the root `[profile.release]`. The gate fails on
  "profiles for the non root package will be ignored". Benchmarks use the shipping profile (M0
  didn't).

### Unsafe

- **Our tree:** one `#[expect(unsafe_code, reason)]`, on the SHM mapping function in `display`.
  The gate fails on any `unsafe` elsewhere and on any second expectation. The plant is an
  `unsafe` call to an `unsafe fn`, not an empty block.
- **Dependencies:**
  - A gate step lists every locked crate whose source contains `unsafe` and compares the list
    with `docs/dependencies.md`, so a new entry fails until it's reviewed.
  - Likewise for crates with a `build.rs` or proc macros (TC-4).
  - Every requirement is an exact `=` pin (TC-3), checked by the gate.

### Panics and containment

What catching panics does **not** contain: allocation failure (abort), stack overflow (SIGSEGV;
deeply nested SVG, TIFF IFD chains), a panic in `Drop` during unwinding (exit 134), SIGBUS from
memory-mapped fonts, and endless loops. So:

- `panic = "unwind"`. Decodes run inside `catch_unwind` at the worker boundary: one image fails
  (ER-5). This is Protect.
- A decode past its deadline is abandoned. It keeps its buffer, the abandoned threads are counted
  and capped, and the viewer exits with an error past the cap.
- **The decode helper process: adopted in M2** (Substitute; owner, 2026-12-12, on the numbers).
  - **Cost:** spawning the binary measured 1.6-2.3 ms at load 12. It starts at the top of
    `main`, so its start overlaps the X connection; the main thread pays 0.23 ms. Desktop medians
    with it, at load about 3: floor 74 ms, PNG 1080p 110 ms, 12 MP JPEG 152 ms, the Adobe RGB
    photo 148 ms. That's no regression.
  - **As built** (`crates/app/src/helper.rs`): `cartouche --decode-helper file PATH` (or
    `pattern WxH`), its stdin one end of a Unix socket pair.
    - The helper sends the probe result.
    - The viewer sends the plan, with the frame's memfd as an `SCM_RIGHTS` descriptor.
    - The helper maps it (checked against the file's real size), renders, and answers done.
  - **Messages:** length-prefixed, at most 64 KiB, parsed all or nothing.
  - **Containment:**
    - the helper caps its address space at 8 GiB and dies with the viewer (`PR_SET_PDEATHSIG`);
    - the viewer gives the probe 10 s and the render 30 s;
    - a helper that dies, hangs or answers garbage is killed and reaped before the frame is
      touched, and the image shows as the background with the reason in the title.
  - **Fallback:** if the helper can't be started, a worker thread decodes (panics contained,
    the rest not). The gate's flicker step requires the timeline's `decoder=helper`, so a helper
    that silently stopped starting fails the gate.
  - **Tests:** unit tests with stand-in helpers that abort, hang, answer garbage and die
    mid-render. Plants: `helper_not_started`, `helper_kill_disabled`,
    `helper_codec_accepts_trailing_bytes`.
- **The panic hook** prints the location and our own messages, never a foreign panic's payload
  (ER-5, DP-3).
- **CP-3:** `crates/cp3` is a release-profile binary that drives `pipeline`'s real worker
  boundary. It asserts:
  - a decoder panic is caught and the process exits 0;
  - an overflow panics, which proves `overflow-checks`;
  - a double panic exits 134, recorded as residual.

### Boundaries (BD-1)

The command line, the file system, every image file and every X reply are outside data. Image
headers are parsed into `ImageInfo` once, and refused over `Limits` before allocation.

## 8. Build environment and gate

- **Docker (TC-9)**, as in Galley:
  - pinned base image, pinned rustup, prebuilt cargo-deny, nextest and cargo-mutants with
    sha256s;
  - `xvfb`, `xfwm4`, ImageMagick, Pillow, `librsvg2-bin` for reference renders, `shellcheck`;
  - `docker run --init`, the host UID, `CARGO_TARGET_DIR` inside the tree (TS-8).
- **The gate, `./check`:**
  1. clean tree;
  2. fmt, for the workspace, `probe/` and `fuzz/`;
  3. clippy `--locked`, plus the `^warning` grep and the lint canary;
  4. structural checks: `[lints]` opt-in, the no-panic blocks, the `unsafe` and `#[expect]`
     counts, `confined`, the registry checks, exact pins, the list of dependencies with unsafe
     or build scripts, hidden characters (CD-7), and shellcheck over `check`, `dev`, `tools/*`
     and `install.sh` (SH-14);
  5. nextest, with per-binary test-count floors above 0, failing on ignored tests (TS-10);
  6. cargo-deny (licences, advisories, bans, wrappers) on the workspace, `probe/` and `fuzz/`,
     with deny's graph compared against `cargo tree` (the dev-dependency licence gap). Advisory
     waivers carry an expiry date of at most 90 days and are refused when they match no finding
     (TC-10);
  7. release build with `-p app`, the feature-set assertion, `crates/cp3`, the third-party
     notices kept current, and `test-install`;
  8. Xvfb: the protocol oracle and pixel probe on every fixture and scenario, with screenshots;
  9. the tree is still clean;
  10. a stamp file.
- `prove-checks` plants a bug per control (tools/plants.txt, .sh) and asserts the gate fails at that step.
- **Not in the gate:** cargo-mutants (on `pipeline`, the adapters, `display`'s geometry and
  buffer state, and `app`'s state machine; `missed.txt` and `timeout.txt` read, not the exit
  status), fuzzing on a pinned nightly (`cargo fetch --locked`, `-max_len` above the largest
  limit, `-max_total_time=0` refused, `-timeout` set), and wall-clock benchmarks. Mutants and N
  minutes of fuzzing per target are in each milestone's definition of done.
- **Releases and install,** as in Galley:
  - `install.sh` into `~/.local`, a release named by commit, SHA256SUMS, an Ubuntu 26.04 check;
  - a desktop file whose MIME list the installer takes from the binary (from 2026-12-25; §11);
  - making Cartouche the default viewer is printed as a suggestion, never done.

## 9. Testing

- **Conformance, gated, for every registered format:**
  - fixtures match reference pixels **from an independent decoder** (libjpeg-turbo, ImageMagick,
    rsvg-convert), within a tolerance;
  - truncation at every 1/16 of the file never panics: it errors, or gives the readable part
    marked incomplete (JPEG, GIF, PNG; owner, 2026-12-21, §11);
  - zero and huge dimensions are refused at `probe`;
  - `probe` agrees with `decode`;
  - sniffing behaves as §5 says;
  - every orientation in every container that carries one.
- **Property tests (TS-16), on stable, in the gate:** every format's `probe`/`decode` on mutated
  inputs, the size planner (exact target, aspect within half a pixel, stored-axis hint), and the
  colour pipeline order.
- **Fuzzing:** one registry-walking target, each corpus replayed as a test that asserts how many
  inputs decoded (TS-6), with peak allocation asserted.
- **Display, through §6's layers 1 and 2:** open, resize, fullscreen, next and previous, zoom,
  pan, animation pause and step, errors, no compositor, and a small first image.

## 10. Milestones

**Definition of done for every milestone:**
- the gate is green;
- three independent reviews (correctness, performance against §1, flicker against §4.2);
- planted bugs caught;
- mutants and fuzz minutes as in §8;
- the host probe run;
- `perf-baseline.md` updated;
- screenshots compared.

- **M0: spike and decision.** *Done 2026-12-12:* x11rb chosen.
- **M0b: measurements the red team asked for.** *Done 2026-12-12.* Item 5, the idle n=30
  re-baseline, ran last: 240 runs with zero flicker, and budgets reset from it (§1). The rest ran
  on a loaded host (perf-baseline, M0b): opacity guard required, two-path startup confirmed with
  compositing off, extents request kept, sync counter harmless, jpeg-decoder for all JPEGs.
  Item 6 became an owner decision (§11). The items:
  1. the app timeline with the probe off, against with it on;
  2. SHM pixmap plus `background_pixmap` plus `ClearArea`, against upload on Expose, on PNG and
     12 MP;
  3. the cost of `_NET_REQUEST_FRAME_EXTENTS` and of advertising the sync counter before map;
  4. compositing off (needs the owner's go-ahead: it changes the desktop);
  5. a re-baseline on corrected fixtures and a real corpus, idle host, n ≥ 30, the shipping
     profile, with ICC and the §4.3 order;
  6. an entropy-decoder spike against djpeg at 1/4;
  7. zune against jpeg-decoder on real progressive files.
- **M1a: scaffold and gate.** *Done 2026-12-12:*
  - `spikes/` deleted behind the tag `m0-spike`.
  - The workspace: `format` (`Size`; `Orientation`, the 8-element view and EXIF group with
    property tests), `pipeline` (the integer size planner with the configurable floor, and the
    `contain` worker boundary), `display` (pixel layout derived from the visual), `app`
    (arguments and sanctioned output), `cp3` and `lint-canary`.
  - The pinned Dockerfile, `./check` (13 steps), the structural checks, whole-graph cargo-deny,
    third-party notices, test floors, and CP-3 (exit 0, 101 and 134 as required; the deliberate
    abort is made non-dumpable so the host's systemd-coredump keeps nothing).
  - The pre-push stamp hook, and Galley's push and wait guards.
  - The name guard (owner, 2026-12-26): this repository is public, so a commit whose lines or message name a
    private project or machine is refused (Engineer; `.githooks/pre-commit`, `.githooks/commit-msg`; plant
    name_guard_takes_messages). Which names is known to agora, outside the repository; without it nothing is
    checked. Names from before stay.
  - `tools/prove-checks`: 32 plants, each caught at its own step for its stated reason.
- **M1b: the flicker gate.** *Done 2026-12-12:*
  - **Spike:** Xvfb in the image offers Composite, Damage, Present, MIT-SHM, SYNC and RECORD.
    xfwm4 runs as the window manager under a private `dbus-run-session` (it needs Xfconf). Its
    compositor isn't needed: the probe plays the compositor, which keeps the gate independent of
    xfwm4's damage rule.
  - **The startup path in `display`** (§4.1):
    - two pipelined batches;
    - compositor detection through the `_NET_WM_CM_Sn` owner;
    - frame extents only when the window manager advertises them, with a 100 ms deadline;
    - the current desktop's work area;
    - a window created at its final size, with USSize (USPosition too until 2026-12-16; §4.1);
    - the frame in an SHM pixmap from a memfd: the one `unsafe` exception, `shm.rs`;
    - opacity 0 and an immediate map with a compositor, the background pixmap before map
      without one;
    - the first present as background pixmap plus ClearArea, which refuses a frame of the wrong
      size;
    - q, w, Ctrl+Q and Ctrl+W close the window.
  - **`cartouche --pattern=WxH`:** a generated image on that path. A worker renders into the
    shared frame and returns it by value before the present.
  - **`probe/`:** its own workspace and lockfile.
    - The RECORD protocol oracle (layer 1), with a unit test per rule.
    - The pixel probe (layer 2): strict compositor or none, every map, damage and opacity
      change captured and compared with `tools/reference-pattern`, an independent Python
      rendering. M1b's first live capture differed from it in 0 pixels.
  - **`tools/xtest`** (a gate step) runs both layers on both paths, for a pattern that fills its
    window and one that sits in the 128×128 floor.
  - **Six flicker plants** (source patches), each caught by the layer meant to catch it.
  - **A known limit:** the pattern renders in milliseconds, so the pixel probe's captures all
    follow the present. The hidden-window states it is built to watch become observable with
    M2's real decode times. Until then, ordering is proven by the oracle alone, which is
    deterministic.
- **M1 (as planned): scaffold and gate.** Delete `spikes/` behind a tag. Workspace, lints, canary, Dockerfile,
  `./check`, `prove-checks`, cargo-deny, structural checks, CP-3. The xfwm4/Composite/RECORD
  spike under Xvfb, then the protocol oracle and pixel probe in the gate.
- **M2: open one image.** `format`, `metadata`, the registry, JPEG and PNG with conformance and
  fuzzing. The pipeline in §4.3's order. The §4.1 startup path, both compositor paths, SHM
  buffers. The helper-process measurement and decision.
  **Status (2026-12-13): done.** Everything listed is built and gated; the decode helper is
  adopted (§7); three independent reviews (correctness, performance, flicker) were worked
  through, each fix with its rung. Desktop (perf-baseline, M2 and its re-measure): zero flicker
  in 150 runs; the 12 MP JPEG and the real Adobe RGB photo meet their targets; 24 MP went from
  258 to 230 ms. The floor and PNG meet theirs in the host's fast mode and miss in its slow one,
  where a new process runs 3–4 times slower from before `main` (CPU clocking on an idle
  `powersave` machine, not the viewer).
- **M3: the remaining still formats,** each proving the drop-in rule.
  **Status (2026-12-13): done.** GIF, WebP and TIFF through
  image-rs crates; BMP, ICO/CUR, TGA, QOI and PNM through our own decoders (paranoid-codecs since 2026-12-23); SVG and SVGZ
  through resvg (paranoid-svg since 2026-12-23). Every format: conformance fixtures against independent encoders and
  renderers (most decode exactly; lossy WebP matches libwebp bit for bit; SVG against librsvg
  within measured anti-aliasing tolerances), fuzz seeds and fuzzing (a real JPEG bug found and
  fixed), a peak-memory ceiling, and plants. SVG text is drawn (owner, 2026-12-13).
  **Palette TIFF (2026-12-16; paranoid-tiff does it all since 2026-12-22):** tiff 0.11 refuses it, so the adapter hands the crate a copy
  whose pages say grey (the `PhotometricInterpretation` entry rewritten in place, classic and
  BigTIFF, either byte order), reads the indices as grey samples (1, 2, 4, 8 or 16 bits) and
  looks them up in `ColorMap` as libtiff does (the high byte, or the entry itself when every
  entry is below 256). Fixtures: 8-bit raw and LZW from Pillow, 4- and 1-bit big-endian at an
  odd width from ImageMagick, all exact against Pillow; seeded and fuzzed (3 minutes, clean);
  plants for the bit order and the entry byte.
  **SVG text on the desktop (2026-12-13, idle, n=15 interleaved with a text-free SVG and the
  floor):** text costs about 25 ms of render in the helper (median 64 against 39 ms, slow clock
  mode, 14 and 12 runs), all of it hidden behind the window manager's map: exec to the correct
  image on screen was 140.9 ms with text, 140.3 without, 147.2 for the floor. The first open
  after the font files left the page cache took 310 ms (render 270 ms): the cold scan, once.
  No flicker in any run.
- **M4: window behaviour.** Tiling with `t` (§4.5). Resize per the owner's decision, pre-staged fullscreen, zoom and pan
  with the pyramid, title state, keyboard.
  **M4a (2026-12-13): the view keys.** The decode helper stays alive after the first frame as
  the image's renderer (a session, not one exchange): the viewer sends a new plan, view
  transform and frame, and the helper renders from its cached raster, decoding again only when
  the cache does not cover the new target. Everything that touches the file stays in the
  helper. Every later present uses a fresh SHM frame (no buffer reuse to get wrong), the title
  is set before it, and a failed re-render keeps the old frame with the reason in the title.
  `m`, `v`, `r`, `R` compose with EXIF; the title says the transform (`flipped V, rotated
  90°`). xtest presses `r` and checks every capture is the upright frame or the turned one,
  whole, on both startup paths.
  **M4b (2026-12-13): resize.** After the first frame (still drawn by the background-pixmap
  path), the window's background is the margin colour and frames are copied in with one
  CopyArea; bit gravity Center keeps the old picture centred, and newly exposed area is the
  margin colour, never a tiled copy. A burst of ConfigureNotify is coalesced to its last size.
  Drag steps render from the cached raster (owner, §11) and come back `soft` when it is smaller
  than the target; 200 ms after the drag goes quiet the frame is redone sharp. The
  `_NET_WM_SYNC_REQUEST` counter is created at window creation (its extension is prefetched in
  the startup batch, so no round trip is added) and set after the frame for a resize is drawn,
  or after 30 ms of quiet if none follows. xtest shrinks the 640×400 pattern to 320×200: until
  the new frame shows, every pixel must be the old picture's or the margin colour.
  **M4c (2026-12-13): fullscreen.** F11 or a double click toggles it; Escape leaves it and never
  closes the window. The target is the `RandR` monitor holding the window's centre. Its frame is
  rendered first and pre-staged as the background with forget gravity before
  `_NET_WM_STATE_FULLSCREEN` is asked for; when the awaited ConfigureNotify comes, the margin
  colour and centre gravity return and nothing is rendered again. Leaving is the mirror, back
  to the size before. xtest takes a 3000×2000 pattern (planned by xtest from the work area and
  decorations, with the planner's rounding) to a 1620×1080 rendering on the 1920×1080 screen,
  with a non-black margin colour so that an unpainted gap cannot pass for it.
  **M4d (2026-12-13): zoom and pan.** The keys and mouse of §4.5. Zoom is clamped between fit
  and 3200%, about the pointer (the window's centre when the pointer is outside); fit is the
  absence of a zoom, so a resize while fitted stays fitted, and a flip or turn fits again. The
  renderer draws only the viewport: the visible rectangle is mapped back through the
  orientation, cropped from the cached raster and resampled alone (nearest from 300%, Lanczos3
  below). The helper decodes again only when the zoomed size needs more pixels than its cache
  holds (a JPEG fitted by DCT scaling, then 100%). The title's percentage follows the zoom.
  **Not yet as §4.5 says:** no idle full decode, mip pyramid or pre-rendered pan pixmap. A pan
  step renders the viewport again from the cached raster (a drag step is `fast`, so a raster
  too small for it is upscaled softly and sharpened after 200 ms of quiet). Whether that holds
  a frame per refresh at intermediate zooms of large images is measured on the desktop, with
  M5's memory budget, before the pyramid is built.
  **Measured (2026-12-13, idle, the ignored test `pan_step` in `crates/pipeline/src/pyramid.rs`):** one step's render, a
  1920×1080 viewport of a 24 MP RGB raster, median of 15 in ms: 35% 34.0, 50% 19.6, 75% 15.0,
  100% 4.4, 150% 11.3, 250% 10.2, 400% 4.5. From 75% up it holds 60 Hz; below, the Lanczos
  reduction of a large area does not (about 30 Hz at 35%). Decision: the pyramid first (M5), so
  a reduction starts from the nearest level at or above the target; the pan pixmap is not
  needed while steps stay under a refresh.
  xtest presses `1` on a 2400×1800 coordinate-coded PNG with the pointer off-centre: the
  fitted frame is judged close to Pillow's reduction, the 100% frame exactly against the crop
  that keeps the point under the pointer still.
  **M4e (2026-12-13): tiling.** As §4.5 proposes. `t` doubles the window (within the client
  area) to a 2×2 grid at 1:1 from the top-left, pre-staged like fullscreen (the server tiles
  the staged background from the window's corner, so even a size the window manager trims
  shows tiles); growing the window or fullscreen shows more tiles; `t` again returns to the
  size before. An image at or above `tile_max` is not tiled and the title says why until the
  next redraw (not a timed message: no timer is needed for it). While tiled, zoom and pan keys
  do nothing; view transforms turn each tile. The title adds "tiled". xtest presses `t` on the
  64×48 fixture in the 128 floor: 256×256 of tiles, exactly as Pillow pastes them.
  **M4 is done** with this, apart from the desktop measurement of pan steps (M4d).
- **M5: folder navigation** with prefetch and the memory budget.
  **M5a (2026-12-13): the pyramid.** `pipeline::Pyramid` keeps the decoded raster and halvings
  of it (a 2×2 box filter, colours weighted by alpha so a transparent pixel's colour never
  bleeds; odd edges rounded up so a level covers what the base does), built when first needed.
  A render reduces from the smallest level at or above its target. The first frame is drawn
  from the fresh decode and never halves (goal 1); later renders (zoom, pan, resize) use the
  levels. A level-drawn frame is within 1.5/255 mean of the base-drawn one (test). Measured
  with the harness, base against level interleaved on a busy host (load 3.5 to 6.6): 20% 83.8
  against 17.5 ms, 35% 83.0 against 41.7, 50% 49.8 against 7.9; 75% and up unchanged (no level
  below the target). **Still open:** between levels (35%, 75%) a step is a Lanczos reduction of
  up to twice the window's pixels, about a refresh on an idle host. If the desktop shows that
  as jank, drag steps (`fast`) can use a cheaper filter and the 200 ms sharpening redo the
  Lanczos one; the pan pixmap is the larger alternative. The memory budget counts the levels
  (`Pyramid::bytes`), with M5's budget.
  **M5b (2026-12-13): next and previous.** Right/Left (when not zoomed), Page Down/Up, Home/End
  and the wheel (a burst within 150 ms is one step) move through the navigation set: the files
  given, or the folder of the one given (the path's own folder, so a symlink's; regular files;
  hidden ones only when the file given is hidden), in natural, case-folded order over the raw
  name bytes, ties to the bytes. The folder is listed at the first key that needs it, after the
  first frame; each candidate is sniffed on demand by content (4 KiB, the registry; TGA also by
  extension). Next and Previous wrap. **The window keeps its size** (owner, 2026-12-14) and the
  next image is fitted in it (no resize per image, goal 2). Proposed until the owner says
  otherwise: view and zoom start afresh; tiling stays on if the next image admits it. A file that fails shows the error
  frame and its reason, and the keys go on past it. Each image gets a new decode helper, and the
  old frame stays until the new one is whole. xtest: Right from the 64×48 fixture skips a text
  file named `.png` and shows the EXIF-6 fixture, turned. Still to come in M5: the background
  sniff and `12/48` in the title (M5c), relisting on wrap and deleted files, then prefetch, the
  memory budget and decoding off the main thread (M5d).
  **M5c (2026-12-13): the count, relisting, deleted files.** After the first frame a thread
  lists and sniffs the whole navigation set; the main loop takes the result without blocking
  (at each event, and every 100 ms while it runs) and merges it with anything already sniffed
  on demand. Then the title gains `n/N`, after the size. Wrapping around lists the folder again
  (files may have come or gone), keeping what is known. A file deleted since the listing is
  passed by, and the next title says so once. The RECORD oracle's rule "the title never changes
  after the first frame" now allows exactly one change: a ` — n/N` segment joining it (each
  title property compared with its own earlier value, by a fingerprint that ignores that
  segment; WM_NAME writes the dash as `?`).
  **M5d (2026-12-14): neighbours drawn ahead.** After an image is shown, the next and previous
  images are decoded and drawn, fitted to the window as it is, each on a worker thread through
  its own decoder, which is dropped when the frame is drawn (neighbours held at display size
  only). Right/Left take a matching frame (same file, same window size, not tiled) and present
  it at once through `Display::stage_ready` (a frame rendered off the main thread, its memfd
  shared with the server); one still being drawn is waited for. The shown image then gets its
  own decoder for zoom and resize. Budget: neighbours' frames, drawn or being drawn, stay under
  64 MiB (two 4K frames), or are not started. xtest requires the next image to have been drawn
  ahead (the viewer reports each navigation on its timeline output). **Not yet:** a miss still
  decodes on the main thread (an asynchronous miss needs the event loop to wait on workers as
  well as X).
  **The helpers' memory (2026-12-21):** the helpers drawing neighbours are charged, within 512
  MiB (§11), from before each starts until it has gone, including those the viewer has moved
  past (Engineer). Each is charged its file and 4 MiB (3.5 MiB measured) before it starts, and
  its format's own figure an image pixel once probed (`Format::peak_bytes_a_pixel`, which `peak.rs`
  holds the decoder to: JPEG XL 30 bytes, the others 9; measured peaks of those 1.7-5.9 bytes a
  pixel besides the file). One that does not fit is not drawn ahead. An
  overestimate, deliberately: a JPEG decoded smaller and an SVG drawn at the window are charged
  as if decoded whole.
- **M6: animation:** composition, checkpoints, deadlines, pause and step.
  **M6a (2026-12-14): the animation interface and GIF.** `Format::animation` gives an
  `Animation` (none for a still, the default): frames composed in full on the canvas, each with
  its delay after `clamp_delay` (10 ms or less is 100 ms), the passes in all, and a restart. GIF
  composes on an RGBA canvas, transparent where nothing is drawn; a frame's transparent pixels
  leave the canvas; after a frame shows, "background" clears its rectangle to transparent and
  "previous" restores the canvas saved before it. NETSCAPE's count is repeats after the first
  pass (ImageMagick writes `-loop 2` as 1). The fixture `anim/disposal.gif` exercises every
  disposal and the clamp; its references are ImageMagick's `-coalesce` frames. The fuzz target
  plays animations too. Next: APNG and animated WebP (M6b), then playback (M6c).
  **M6b (2026-12-14): APNG and animated WebP.** APNG composes the `png` crate's subframes on an
  RGBA canvas: source or straight-alpha "over" blending; after a frame shows, dispose to
  background or to the canvas before it ("previous" on the first frame counts as background); a
  default image that is not part of the animation is passed by; delays are num/den seconds (den
  0 is 100); `num_plays` 0 is forever. Animated WebP comes composed from `image-webp`
  (`read_frame`, which panics on a still, so only an animation with two or more frames gets
  there); its loop count is passes in all. References: the APNG fixtures are written chunk by
  chunk in tools/gen-fixtures and composed there from the APNG spec, because Pillow's reader
  blends "over" alpha linearly (its writer relies on it), so its frames are wrong wherever a
  translucent pixel lands on a translucent canvas; `over` is also checked against the spec's
  formula in a unit test. The WebP references are Pillow's (libwebp's animation decoder). The
  animations seed the fuzz corpus.
  **M6c-d (2026-12-14): playback.** The helper keeps the animation beside the file; the probe
  says whether the image animates (headers only). A render may name a frame: the helper
  advances to it, restarts for an earlier one (GIF and APNG have no keyframes), wraps past the
  end, and reports the index drawn, its delay, the frames in a pass once one has ended, and the
  passes. The viewer opens an animation on frame 0 and plays it on absolute deadlines (each
  frame due its delay after the last was due; resynced only when more than a frame late). The
  next frame is drawn and staged as soon as one is shown, and presented at its deadline, so
  every frame shows whole; anything else that renders drops it first. After its passes it stops
  on the last frame. Space pauses and plays; `.` and `,` step, paused; the title says `paused
  3/17` (or `paused 3` before the count is known) and is never updated per frame. Prefetched
  neighbours start on frame 0. xtest plays the four-frame GIF in the floor: every capture must
  be one of its frames, whole, and three must show. **Not yet:** stepping back replays from
  frame 0 (no checkpoints). Presents are `CopyArea` at the deadline, not `PresentPixmap`
  with a target MSC (assessed and not adopted, §4.2).
  **Frame cache (2026-12-14).** During the first pass each frame shown is kept on the server
  (`Display::keep`: a pixmap copied from the presented one); once the pass is counted and every
  frame is held, the animation plays from them (`present_kept`, one `CopyArea`) and the helper
  draws nothing. All or nothing within 96 MiB (48 frames of 1024×512; three 4K frames): one too
  many empties the cache and playback stays on rendering. Any change of look (resize, zoom,
  view, tiling, fullscreen, another image) empties it; Expose repaints from the frame showing,
  and a kept frame released while showing is first copied into the window's own pixmap. xtest
  requires the looping animation to play from the cache (the viewer says so on its timeline).
  A step (`.`, `,`) to a kept frame presents it directly: stepping back no longer replays from
  frame 0 while the animation fits the cache (only one too large for it still replays). The
  flicker gate steps it (2026-12-15): the four-colour animation plays until its frames come
  from the cache, then Space, `.` and `,`; each step must show the frame the viewer names, and
  the title `paused n/4`, and `,` must land on the frame before.
  **Tiling while maximized, tested (2026-12-15):** the size tiling asks for is a pure
  function (`tiled_size`: doubled within the client area, never smaller, none when the window
  manager owns the size), unit-tested for a maximized window, one maximized on one axis that
  could still grow, and the rest. A flicker-gate scenario that maximized the window through
  xfwm4 was dropped: under Xvfb xfwm4 ignored the request in about one run in three (window
  managed, focused, its active window stale), and a check that fails one run in three is worse
  than none.
  **Opening off the main thread (2026-12-15).** An image not drawn ahead (a jump past the
  neighbours, a drop, a paste) is opened on a worker through its own decode helper, which
  draws its first frame at the window's size and is kept for zoom and resize; the old frame
  stays and the window keeps answering meanwhile. The main loop looks for it at each event and
  every 10 ms while it is under way, and presents it whole (`stage_ready`). A newer navigation
  replaces it; one drawn for another window size is opened again at this one; after 200 ms the
  title says what is opening. xtest: Home from the middle of five files shows the first, whole,
  and the viewer says it was not prefetched.
  **Fixed (owner's test, 2026-12-16):** an image opened this way could not be drawn again
  (paste, then `t`: "the decoder crashed"). The helper asks to die with its parent
  (`PR_SET_PDEATHSIG`), and on Linux that parent is the *thread* that started it: started on
  the worker, it was killed as the worker ended. It is now started on the main thread and only
  probed and drawn on the worker (Eliminate: the worker starts no process). xtest: paste then
  `t`, and Home past the neighbours then `t`, must tile, judged by the title; plant
  opening_helper_on_worker. Copy and prefetch start helpers on threads too, but use and drop
  them on that thread. Owner, same test: a paste takes the window out of tiling, at its size
  (xtest; plant paste_keeps_tiling).
  **Desktop measurements (2026-12-16, idle).** Pan steps with the pyramid, a 1920×1080
  viewport of a 24 MP raster, median of 15 (base, then level): 20% 30.5 → 7.8 ms, 35% 33.4 →
  17.1, 50% 19.6 → 5.0, 75% 15.0 (no level), 100% 5.4, 150% 11.9, 250% 11.2, 400% 5.5. Every
  zoom pans within a 60 Hz refresh but 35%, a hair over (its level is 3000 wide for a 2100-wide
  target); the cheaper filter for drag steps (M5a) remains the option if it shows. Animation
  timing on the desktop, each present against its deadline (the viewer's timeline, played from
  the frame cache): 300 ms frames, 33 frames, late by median 0.85 ms, max 1.88 ms; 20 ms frames
  (50 fps), 498 frames, median 0.28 ms, p99 0.48 ms, max 0.50 ms. Presents land well within a
  millisecond or two of their deadlines; what the compositor adds to photon is not measured
  (xfwm4 gives no frame-timing feedback, §6).
  **Copying an animation (2026-12-16):** Ctrl+C copies the frame showing, paused or playing
  (the helper composes that frame in full), not the still image, and never more than
  that one frame (owner, 2026-12-26: "Ctrl+C should only ever copy out a single frame"); tested against ImageMagick's
  composition of the disposal GIF's frame 2.
  **The gate under load (2026-12-15).** The clipboard scenarios failed now and then while other
  sessions loaded the host. Reproduced with busy loops in the container, and explained by the
  probe naming the viewer's exit status and the viewer saying on its timeline what closed it: a
  stuck `q`. xdotool types to the focused window through XTEST; the handoff viewer closes on the
  press, xdotool then failed on the vanished window before the release, and autorepeat sent `q`
  to every later window. xtest now turns autorepeat off and sends the release again. Also found
  under load: a large paste's 5 s covered the whole INCR transfer (now each answer has 5 s);
  the maximize request is sent until it takes; and the INCR paste test uses a 1.5 MB
  uncompressed PNG shown at 1:1. Every scenario then passed with eight busy loops on eight
  cores.
  **M6's checks (2026-12-14):** 103 of 103 plants caught; mutation testing of everything M6
  changed (`tools/mutants --since`, 175 mutants) left only equivalents: restarting earlier or
  later when stepping back gives the same frame (only the cost differs), an APNG's first frame
  always covers the canvas, the rounding term of `over` within its tolerance, and
  `render_ahead` returning nothing (prefetch is checked by the flicker gate's plant).
  **Timing in the gate (2026-12-14), one-sided.** xtest plays four solid frames of 300 ms; the
  probe (`--timing`) requires that no frame is replaced sooner than its delay less 100 ms (the
  capture lag) and that six changes show within the 8 s watch. Load only makes frames later,
  so a busy host cannot fail it; it catches racing, ignored or shortened delays and a stalled
  animation. Precise timing (on time to a few ms, jitter) needs the idle desktop and many runs:
  a measurement, not a gate step.
- **M7a (2026-12-14): install and releases, as Quoin and Galley do them.** `install.sh`
  (`curl -fsSL .../main/install.sh | bash`) installs the latest release into `~/.local` with
  no root: the binary, the desktop file (its `Exec` and `TryExec` the installed binary's full
  path) and the scalable icon, each copied beside its target and renamed over it. Releases are
  named by their 12-character commit; every download is checked against the release's
  SHA256SUMS; x86_64 and Ubuntu 26.04 are checked (`CARTOUCHE_ANY_OS=1` skips that);
  `CARTOUCHE_VERSION`, `CARTOUCHE_PREFIX` and `CARTOUCHE_FROM` as Quoin's. Making Cartouche the
  default viewer is printed, never done. `tools/publish` makes a release of the gate's build of
  HEAD (refused unless clean, stamped, the binary says HEAD's hash, on origin/main, and new);
  `tools/install` installs a checkout's build through `install.sh`, or uninstalls. Gate: the
  desktop file's MIME list must equal the registry's (conformance test; it caught four PNM types
  a grep had missed), and `tools/test-install` installs into a throwaway prefix and home,
  validates the desktop file (desktop-file-utils, now in the image), checks the paths, the
  icon, the binary, that no default changed, and that uninstall removes all three files. The
  README is now the user's: install, keys, configuration, building.
  **First release (2026-12-14): `7c2be61ad081`**, published by `tools/publish` after the owner
  tested the local build (fixes from that testing: crops past the image, tiling while
  maximized, the wheel zooms, no file opens the logo window, the window's icon). Installed
  from GitHub with `curl | bash` into a throwaway prefix: checksums verified, three files.
  **Second release (2026-12-15): `04db04098f2b`**, with M8 (copy, paste, drag and drop),
  after the owner tested the build; installed from GitHub into a throwaway prefix.
- **M7: ship.** Logo and icon (also the error-state image, §4.6), desktop file, install,
  releases, README, third-party notices.
- **M8: desktop integration (§4.8).** Drag and drop in, Ctrl+C copy (INCR, clipboard-manager
  handoff), Ctrl+V paste, `--from-clipboard`. The probe's scenarios cover a drop and a paste
  with no flicker, and protocol tests run against a fake XDND source and a fake selection owner
  under Xvfb.
  **M8a (2026-12-14): Ctrl+C.** One `SetSelectionOwner` on CLIPBOARD, at the key press's
  time; the PNG is encoded on a worker through a decode helper of its own (full resolution, the
  file's orientation and the view applied, fast compression) and handed back through a sealed
  memfd (the helper socket's messages stay capped at 64 KiB). Requests: `TARGETS` (TARGETS,
  image/png), `image/png` (waiting up to 10 s for the encoder), anything else refused. Over
  256 KiB the PNG goes by INCR, piece by piece as the requestor deletes each. The title says
  "copied" once. On close, while holding the clipboard, a running clipboard manager is asked
  for `SAVE_TARGETS` and its requests answered until it confirms or 3 s pass. xtest: `r` then
  Ctrl+C by xdotool, pasted by xclip (added to the image): the PNG fixture comes back turned and
  exact, the 3200×1600 photo (6.8 MB, by INCR) at full size close to libjpeg-turbo's decode.
  The handoff is tested against the probe's fake clipboard manager (`cartouche-probe manager`:
  takes `CLIPBOARD_MANAGER`, answers the viewer's `SAVE_TARGETS` by fetching `image/png`,
  confirms, writes the PNG): Ctrl+C then `q`, and the manager must hold the file's pixels. The
  owner confirmed the handoff to Jackstay.
  **M8b (2026-12-15): Ctrl+V and `--from-clipboard`.** The window asks the clipboard's owner
  for `TARGETS`, then the first it offers of `image/png` and every other type the registry
  decodes; the answer is received whole or by INCR, within 5 s and the 512 MiB file limit (data
  from outside), with other events set aside meanwhile. The bytes are held in a sealed memfd
  that the decode helper opens by its `/proc` path (no temporary file), shown as `<clipboard>`;
  Left/Right then do nothing. With no image on the clipboard the image stays and the title
  says so. Pasting while holding the clipboard ourselves uses our own copy (asking the server
  would ask ourselves). `--from-clipboard` pastes before the window shows, through a connection
  and hidden window of its own; with nothing to paste the window shows the logo and why, and the
  exit status is 1 once closed. xtest (xclip owning the clipboard): Ctrl+V in the logo window
  shows the PNG fixture whole in the unchanged window; `--from-clipboard` opens on it and, with
  the clipboard empty, on the logo; the copy test's 6.8 MB PNG pastes by INCR. The probe's
  `--ctrl` holds Ctrl for a key.
  **M8c (2026-12-15): drag and drop in.** The window is `XdndAware` (version 5). Enter notes
  the source and whether it offers `text/uri-list` (its `XdndTypeList` when it offers more than
  three types); Position is answered with a Status accepting a copy of a URI list; Drop fetches
  the list from `XdndSelection` (whole or by INCR, within 5 s and 1 MiB) and answers Finished.
  The URIs are percent-decoded to bytes (never assumed UTF-8); `file:///` and
  `file://localhost/` are taken, anything else refused in the title. The first local file opens
  through the usual path, Left/Right then going through its folder, or through the files
  dropped if several. xtest: the probe's fake XDND source (`--drop URI`, on a connection and
  thread of its own while the watch captures) drops the PNG fixture on the logo window, which
  shows it whole. `UiEvent` is no longer `Copy` (a drop carries its list).
- **Stretch, after v1:** our own pure-Rust JPEG entropy decoder in its own repository (§11).

## 11. Decisions from the owner

Answered 2026-12-12:

- X11 only.
- Formats: JPEG, PNG, GIF, WebP, SVG, TIFF, BMP and others, with modular, drop-in format support.
- Features: next/previous, zoom and pan, fullscreen, animation with pause, play and single-frame
  step.
- No toolkit (x11rb), confirmed by M0.
- Spike, then red team.

Answered 2026-12-12, after the red team:

- **Licence:** MIT, as in Galley.
- **Hooks:** Galley-style. A pre-push hook refuses a push whose tree has no gate stamp, and
  fail-closed Claude Code hooks refuse bypasses and unbounded waits.
- **Interactive resize:** each drag step is rendered from the cached screen-sized raster with the
  final filter. It sharpens only when the window grows past that raster.
- **Host settings for M0b:** xfwm4's compositing may be turned off briefly, then restored.
  `perf_event_paranoid` will be lowered by the owner, so decode can be gated on instruction
  counts.

Added 2026-12-12 (requirements for later milestones):

- Drag and drop in, then Left/Right through that folder sorted by name; Ctrl+C copies the image
  at full resolution; Ctrl+V pastes a clipboard image, titled `<clipboard>`; `--from-clipboard`
  does the same at startup. All in M8, §4.8.
- `q`, `w`, Ctrl+Q and Ctrl+W close the window immediately. `m` flips horizontally, `v`
  vertically, `r` rotates 90° clockwise, `R` counter-clockwise. Ctrl+C copies what is shown,
  transform included. In M4, §4.5.
- Sort: natural order, confirmed.
- A copy outlives the window through the clipboard-manager handoff, confirmed.
- **Minimum window size:** configurable per axis, default 128×128, blank meaning no floor on that
  axis (§4.9).
- **Background:** black by default, configurable (§4.9).
- **Errors:** the logo on the background colour, the message in the title (§4.6).
- **Animation:** keys only, no on-screen controls.
- **Moving between images (2026-12-14):** the window keeps its size; the next image is fitted in
  it (M5b).
- **The wheel zooms (2026-12-14):** about the pointer, with or without Ctrl ("zoom in right
  here"); it no longer steps through the folder (§4.5's wheel navigation is withdrawn).
- **No file (2026-12-14):** the window opens on the logo, and the title says "nothing to show"
  (it used to print that and exit).
- **Our own JPEG entropy decoder:** not in the MVP. A stretch goal after v1, shipped as a separate
  crate in its own repository, since a fast pure-Rust JPEG decoder is useful beyond Cartouche.
- **paranoid-codecs (2026-12-19):** that decoder lives in `odclcslkrpb5k/paranoid-codecs`, shared
  with Mainsheet: `paranoid-jpeg` (output equal to djpeg 2.1.5, sample for sample) and
  `paranoid-pixels` (one shared raster type, and the halving and pyramid copied from
  cartouche@7f3fd79). Cartouche adopts both together, and only once the JPEG decoder passes the
  speed gate against the current decoder on instruction counts. Until then nothing in Cartouche
  changes and no git dependency is allowed. Adoption needs a `deny.toml` allow-git entry for that
  repository and re-derived JPEG conformance tolerances. Its instruction counts come from
  callgrind; they are not comparable with the `perf` counts in `docs/perf-baseline.md`.
- **The JPEG bar, revised (2026-12-20):** Cartouche measures paranoid-jpeg itself, against the
  jpeg-decoder build it ships (its SIMD paths on), in wall time on this machine. Safety is worth a
  small cost: losing about 20 ms to have no `unsafe` code is acceptable; a hit a person would
  notice is not.
- **paranoid-codecs order (2026-12-20):** PNG and GIF are the next formats Cartouche adopts from
  it. BMP, TGA, PNM, QOI and ICO stay in Cartouche and are tightened here (a fuzz target per
  format, metered work). No JPEG 2000.
- **paranoid-jpeg adopted (2026-12-20):** pinned at `2936b40`, four threads. Measured against
  jpeg-decoder's SIMD build, medians of interleaved runs: opening at 1/2, baseline +1 ms (5 MP
  photo), +9 (12 MP), +16 to +23 (24 MP); progressive 4-16 ms faster; full size +1 to +16 ms
  baseline, 20-28 ms faster progressive. Every JPEG conformance fixture now matches libjpeg-turbo
  exactly (tolerance 0, was 4; the 1/2 fixture against libjpeg-turbo's own scaled decode). A
  truncated JPEG is refused rather than shown part grey.

- **paranoid-gif adopted (2026-12-20):** under the owner's order and bar above, all of
  paranoid-codecs pinned at `cb6067c` (JPEG's code unchanged since `2936b40`). Measured against
  `gif` 0.14.2 as Cartouche called it, medians of interleaved runs, first frame: +1 ms (4K
  screenshot, 800×600 animation), +26 ms (18%) on a 12 MP photo GIF; a 60-frame animation 13%
  slower in all (about 0.7 ms a frame). The owner accepted the 12 MP cost: "at some point we
  need to stop chasing milliseconds and move on". Identical pixels on every image. A frame cut short is
  refused rather than shown part transparent. PNG waits: at `cb6067c` it is within 20 ms on 1080p
  and 4K screenshots but 2-2.5× slower on 12 MP photos (+190 ms). At `a1c8257` (2026-12-21,
  idle, owner's laptop) screenshots and 1080p are within 10 ms, 12 MP photos still +49 to +116 ms
  (1.4-1.9×; 1.45-1.65× the crate's instructions at lower IPC): PNG still waits.

- **paranoid-png adopted (2026-12-21):** "Make the switch", on the numbers below. All of
  paranoid-codecs pinned at `692964e` (JPEG, GIF and LZW code unchanged since `cb6067c`; the
  pin is one rev ahead of the idle-measured `baa3732`, adding in-place 16-to-8-bit cuts and faster
  Sub and Average, measured no slower). Idle, the owner's laptop, against `png` 0.18.1 as Cartouche
  called it, medians of 9 in-process: the owner's real 16.8 MP photo +12 ms RGB (6%), +9 ms
  RGBA, +11 ms grey; screenshots within 3 ms; 1080p +8 ms; synthetic noise photos up to +48 ms
  (12 MP RGB) and +75 ms (24 MP), the worst case. Page faults equal to the png crate's. A PNG
  whose data ends early is refused rather than shown part black, as JPEG and GIF are.

- **The helpers drawing neighbours ahead: 512 MiB (2026-12-21)**, the owner's choice of 256 MiB,
  512 MiB or 1 GiB. Both neighbours of a 24 MP photo are drawn ahead; an image of 50 MP or more
  is decoded when it is reached.

- **Damaged files are shown as far as they go (2026-12-21):** "A damaged file that can be 50%
  rendered is still 50% better than nothing." This reverses the refusals recorded above for
  JPEG, GIF and PNG, which were ours, not the owner's. The readable part is shown at the image's
  own size, the rest as the decoder leaves it (JPEG grey; PNG black, or transparent with alpha;
  GIF transparent), and the title says "damaged, shown in part". A file of which nothing can be
  read (every pixel the same) still gives the reason. An animation plays its whole frames and
  stops at the damaged one; a damaged first frame is shown in part. Goal 2 stands: a frame is
  still presented once, whole and at the right size. Data corrupted in the middle is shown too
  since paranoid-codecs `6422739`, but a JPEG whose changed bytes happen to be valid codes
  decodes as whole, so the title does not always say so. TIFF
  joined on 2026-12-22, strip by strip; WebP, SVG and the five small formats on 2026-12-23, so it
  now holds for every format.

- **paranoid-codecs at `6422739` (2026-12-21):** fixes wrong pixels in three kinds of file
  (a JPEG quantisation table redefined after a component's first scan, JFIF with an Adobe
  marker, a PNG transparency key with high bits), and refuses PNG data with no zlib header; each
  has a fixture or test here that failed at `692964e`. Failed allocations are errors, not
  aborts. Against `692964e`, interleaved, n=15 on a machine in use, identical pixels: see
  `docs/perf-baseline.md`.

- **Every format moves to paranoid-codecs over time (2026-12-21):** the decoders Cartouche wrote
  (BMP, TGA, PNM, QOI, ICO) first, then those it takes from other crates; Cartouche switches to
  each once it is measured and gated here. This replaces "BMP, TGA, PNM, QOI and ICO stay in
  Cartouche" (2026-12-20). TIFF is on the list; fax TIFFs are wanted, at low priority.

- **paranoid-tiff adopted (2026-12-22):** the first of those moves, at `a8d3312`, which every
  paranoid crate here moves to. Every fixture is exact, with fax, JPEG in TIFF and a damaged
  strip added. Four crates go: `tiff`, `half`, `crunchy` and `weezl`. `805ff41` was refused on speed
  (the owner's 16.8 MP photo 235 to 670 ms slower); `a8d3312` is faster than `tiff` on every
  compressed photo and at most 9 ms slower on an uncompressed one. GIF gains as much from the same LZW: the 12 MP
  photo 253 to 145 ms (docs/perf-baseline.md).

- **paranoid-svg adopted (owner, 2026-12-23):** "Yes, switch." At `a48ff2b`, which every paranoid
  crate here moves to. 44 crates go, `resvg`, `usvg` and `tiny-skia` among them. Of 14,489 drawings
  under /usr/share, 113 differ from resvg in more than 1% of pixels; when 117 did, librsvg was
  nearer to the new one in 101 and to the old in 2. 115 large ones take a quarter less time in all;
  the owner accepted 6 that take over 20 ms longer, 34 ms at most (docs/perf-baseline.md). Embedded
  images are now drawn. **Left out is not damaged (`Extent`):** a sound drawing can lack something,
  a linked file (never opened) or a character no font has. It is shown, even if empty, and the title
  says "shown in part". Taken as damaged, 11 of Inkscape's own icons would have been refused. The
  two are told apart by a type, not a flag (Eliminate), and since `8e39b5c` the renderer says which
  it was, so an SVG cut short is called damaged.

- **paranoid-webp adopted (2026-12-23),** the next of the moves, at `8e39b5c`. 97 files made with
  libwebp decode exactly, and 6 hand-built animation frames within one level of its own animation
  decoder. Most files open faster than with `image-webp`, none more than 13 ms slower
  (docs/perf-baseline.md). `image-webp`, `byteorder-lite` and `quick-error` go. A WebP cut short is
  shown as far as it goes.

- **The five small formats adopted (2026-12-23),** BMP, ICO, TGA, QOI and PNM at `eda0191`, which
  ends the moves: every format is now decoded by paranoid-codecs. 187 files (BMP, ICO and PNM found
  on the owner's machine, and our fixtures) decode to the same pixels as with our own decoders; so
  do all of BMP Suite's that both read but one with odd bit fields, which ours read wrong, and 13
  more open. They take a tenth to a half of the time (docs/perf-baseline.md). A file cut short is
  shown as far as it goes, and a BMP's ICC profile is used. The work meter, byte reader and buffer
  helpers go from `crates/format`, with nothing left to use them (Eliminate); their tests, the
  per-decoder fuzz targets and the timing step are paranoid-codecs' own.
  Since `33efd57`, an icon cut off before the first pixel of its largest picture gives a smaller
  one, where it was refused.

- **Text of more scripts in SVG (2026-12-24),** at `42dc6c7`: the nine main scripts of India,
  Sinhala, Thai, Lao, Tibetan, Burmese and Khmer are set as HarfBuzz sets them, where such text was
  left out. Of the 14,489 drawings under /usr/share one changes, Inkscape's i18n.svg, now whole; the
  time is the same. A sample of each script was looked at, and Thai set beside Pango's in four
  fonts: alike, the marks lost in Noto Looped Thai included, which is that font's own fault. CMYK
  JPEGs inside a drawing have their colours.

- **New formats (owner, 2026-12-24):** "Proceed", to camera raw, then Photoshop (PSD, PSB), then
  GIMP (XCF), each its own change. HDR, EXR and DDS wait until they are wanted. All at
  paranoid-codecs `3d369d0`, whose image decoders are unchanged since `42dc6c7`.

- **Camera raw (2026-12-24):** the JPEG the camera put in the file is shown, always the largest (the
  small ones are often of another shape), at the turn the raw file states. `Extent::Preview` makes
  the title say "preview". Many raw files are TIFF by their form, so raw is asked first, with
  a millisecond of work to tell. One without a JPEG is shown through TIFF if that can, as before.
  Six of seven real files (Canon CR2, CR3 and CRW, Fujifilm, Panasonic, Sony) show, equal to
  libjpeg-turbo; the seventh, a DNG, has none and says so. TIFF refused all seven.

- **Photoshop (2026-12-24):** the picture of all layers that Photoshop puts in a file, or its
  thumbnail where there is none (`Extent::Preview`; the title's word is "preview" for both this and
  camera raw). Profiles are used for RGB, palette and grey up to 16 bits; inks, Lab and 32 bits come
  as sRGB. All 679 files of psd-tools' tests open: 634 are within 2 levels of ImageMagick. The
  others: 32 bits, which it does not take as light; thumbnails, where it shows a blank; Lab, where
  ours is near LittleCMS's; a kept selection it takes for alpha; and one damaged file it refuses.

- **GIMP (2026-12-24), at `a382968`:** the fixtures are GIMP 3.2's own files, each with GIMP's own
  picture (`tools/gen-xcf-fixtures`, run where GIMP is; the build container has none). The profile
  stored in a file is always used: with it, ordinary files are within 1 level of GIMP's sRGB
  picture. Those of linear light with a profile other than sRGB's are 2 levels off on average, for
  the decoder takes sRGB's curve for all; without the profile they were 11 off.

- **AVIF (owner, 2026-12-24: "Proceed"), at `e7ba917`:** libavif 1.3.0's exact output, rounded, on
  five fixtures it made (values just between two may go either way); four lossless ones equal what they were made of, one of
  them turned by the file. 236 public samples open: 219 and 2 with a profile whole, 14 with
  something left out (layers), 1 damaged, on purpose. Not optimised yet: 12 MP alone took 1.5 s
  (4:2:0) and 2.3 s (4:4:4), 48 MP 7.3 s. The other decoders are unchanged since `a382968`.
- **AVIF, faster (2026-12-24), at `f1cd4ba`:** every one of 238 files gives the same samples as
  before. The decoder alone, best of three, the old and the new by turns: 12 MP 1.1 to 0.6 s (4:2:0)
  and 1.8 to 0.9 s (4:4:4), 48 MP 6.2 to 3.9 s, a grid of 18 MP 3.5 to 1.2 s.

- **JPEG XL (owner, 2026-12-24: "Add JPEG XL"), at `82f951e`:** the other decoders are unchanged since
  `f1cd4ba`. libjxl's exact output, rounded, on lossy fixtures (values just between two may go either
  way); lossless ones, one turned by the file, equal what they were made of. The 40 files of libjxl's
  conformance suite open whole, stills and animations; the first pictures are within 2 levels of
  djxl's, but for four inks (made RGB without their profile) and curves djxl leaves as stored.
  - **Work:** each frame of an animation may take what one picture may (`each_within`, from
    `2c5fdc9`; Engineer), and a pass as much as all of them together.
  - **Memory:** its samples are floats: 15 to 17 bytes a pixel for photos, 28 with transparency and
    noise, up to 84 in small files of many layers. So each format now says its own figure for the
    helpers' budget (Engineer; plant neighbour_charged_as_any_format), and a JPEG XL past about 17 MP
    is decoded when it is reached, not ahead.
  - **Speed,** the decoder alone on talos: a lossy photo 1.1 s for 12 MP and 2.3 s for 24 MP, 0.08 and
    0.17 s at an eighth; lossless 2.4 s for 12 MP; a JPEG stored anew 0.5 s for 12 MP.
- **AVIF on four threads, and an eighth for more JPEG XL (owner, 2026-12-24: "Yes, please"), at
  `2c5fdc9`:** 338 AVIF files, on one, three and four threads, and 67 JPEG XL files give the same
  samples as at `82f951e`; paranoid-font asks for its memory at once, and no other decoder has
  changed. The decoder alone on talos, best of several, the old and the new by turns: an AVIF stored
  as a grid 701 to 222 ms (12 MP) and 1264 to 408 ms (18 MP); one of a single frame, whose AV1 is
  still read on one thread, 690 to 601 ms (4:2:0) and 895 to 833 ms (4:4:4). A JPEG stored anew as
  JPEG XL, at an eighth: 504 to 32 ms (12 MP), 996 to 66 ms (24 MP); it was read whole before.
- **Inks (owner, 2026-12-24: refusing them "would be user-hostile"):** a CMYK or YCCK JPEG is shown,
  each ink made light by itself and then darkened by black, as CMYK TIFFs were, and the title says
  "approximate colors". So it now does for TIFF, and for Photoshop's CMYK, multichannel and duotone.
  A JPEG's inks are taken as inverted with or without Adobe's marker, as Pillow and ImageMagick do. A
  profile of inks is dropped, not applied to RGB. So is a
  JPEG XL with a black channel (from `04478fe`). Right colours need the profile's own tables.
- **JPEG XL at a half and a quarter (owner, 2026-12-24: before AVIF's layers and films), at
  `04478fe`:** only paranoid-jxl has changed since `2c5fdc9`; 67 files are the same whole. A
  lossy photo of 12 MP, the decoder alone on talos: 1120 to 502 ms at a half and 434 ms at a quarter; a
  JPEG stored anew 509 to 320 and 302 ms. Its colours, where it has a quarter as many of them, were
  softer than need be; from `41471a4` they keep what the file has (libjxl's `cafe` at a quarter: 3.4
  to 1.0 levels off on average), at the same speed. Memory for such photos is a third; 30 bytes a
  pixel stay for all, since lossless ones and those with transparency take as much as before.
- **Timing on another machine's desktop (owner, 2026-12-24):** the repo is on a server without a
  screen, so `tools/desktop-bench` packs the gate's build, the probe and the images, and runs them
  over ssh from a temporary folder. Nothing is built or installed there.

- **Animated and layered AVIF, and GIMP files faster (owner, 2026-12-25: "Yes, proceed"), at
  `fbee7b5`:** 338 of 350 AVIF files and all 7 XCF fixtures are the same as at `41471a4`, on one
  thread and on four; the other 12 are the layered ones, now whole. Eight sample animations play to
  their end. AV1 may store a frame smaller than others: it is drawn as large as they are, and one of
  another shape ends the film. Of a layered picture whose last layer is damaged a smaller one is
  shown, and the title says so. A file whose animation cannot begin is shown as a still.
  - **Speed:** films decode on one thread. On talos, busy with other work, a frame took 80 ms
    at 720p and 180 ms at 1080p, so a large one plays slower than it asks until its frames are kept.
  - **Memory:** AVIF was budgeted at 9 bytes a pixel, measured on 4:2:0 alone; transparent 4:4:4 takes
    17, and the first frame of such a film 22. It is now 18, and 24 for a film (Engineer), so
    of two 24 MP AVIF neighbours only one is drawn ahead.
  - **GIMP:** on up to four threads. For linear light the decoder now gives the profile with sRGB's
    curve in it, which its samples have. Against GIMP 3.2.2 (2026-12-25), three such files with
    Adobe RGB's colours and a curve of 2.2 are 0.3 levels off on average, and 15 at most; before, 1.2
    to 1.3 and 28. Three with sRGB's own colours are the same as GIMP's.
  - **HEIC:** paranoid-heic and paranoid-hevc are in that repository and not used here: HEVC is under
    patents, and that is the owner's decision.
- **Animated AVIF on four threads, at its true size (owner, 2026-12-25: "always adopt the latest
  paranoid-codec unless there's a compelling reason not to"), at `bb06d65`:** 350 AVIF files and the 7
  XCF fixtures are the same as at `fbee7b5`, on one thread and on four, and so are 15 films on one, two
  and four, with the work they take.
  - **Size:** a film is shown as large as its track says, if its first frame has that shape and is no
    larger; before, one that begins with a frame stored smaller opened as small as that.
  - **Speed:** on talos, busy with other work, a frame of a panned photo took 117 to 125 ms at 1080p
    and takes 74 to 84; at 720p 53 to 54 and 41 to 46. At 480x270 threads cost more than they give there: 9
    and 15 to 17 ms. Not measured on an idle machine.
  - **Memory:** the first frame of a transparent 4:4:4 film takes up to 26 bytes a pixel on four
    threads, 22 on one. The budget is now 28 (Engineer).
  - **GIMP's linear light:** the differences of up to 15 levels are in the darkest channel of very
    saturated colours, those at the edge of sRGB: there one step of an 8-bit Adobe RGB sample is ten
    levels or more of sRGB. It is rounding, in colours that look the same.
- **HEIC (owner, 2026-12-25: "Add it. Make it a build option that's off by default, but always turn it on
  when you build."), at `8921e92`:** the `heic` feature of `cartouche`, for HEVC is under patents and our
  licence gives no right to them.
  - **Off by default:** a plain `cargo build` has no HEVC in it; a gate step (`tools/without-options`)
    looks for it in the crates of such a build, and tests one (Engineer; plant heic_on_by_default).
  - **On in every build of ours:** the gate, `tools/quick`, the display tests, mutants, fuzzing. The
    release binary is built in one place, `tools/build-release`, for one made later in another way would
    take its place unseen; the install step fails if it does not open HEIC (Engineer; plant
    release_without_heic). `tools/publish` releases that binary, so a release would have HEIC in it too.
  - **The desktop file** lists what the binary says it opens (`cartouche --mime-types`), so the list is no
    longer kept by hand (Eliminate).
  - **Right:** libheif 1.21.2's output within 1 level on seven files it made. Of 61 files of phones,
    cameras and other programs' tests, 60 open: all but one that is a film. Three show in part: their
    picture is put together of others in a way not known here.
  - **Speed,** the decoder alone on talos on four threads, beside other work: iPhone photos of 12 MP 0.3 to
    0.9 s, Sony's of 33 to 50 MP 0.6 to 2.2 s. One of 200 MP takes 14 s and 1.8 GB, and 1.4 times the work
    other formats may do; HEIC may do twice as much.
  - **Also at `8921e92`:** the decoder says on how many threads a film is read, which a test now holds
    (Engineer; plant avif_film_on_one_thread). The other decoders' code is that of `bb06d65`.
- **paranoid-codecs `d8d6697` (2026-12-25):** from `8921e92`, mostly tests of AV1's
  headers and exact work. Two changes to its code, both read: a unit where a time begins is never left out
  for its layer, and a frame's references are no longer checked twice for size and colours (its header is
  still refused for both, `frame.rs`).
- **paranoid-codecs `12b7b2c` (2026-12-26):** from `d8d6697`, tests of AV1 that mutants showed were missing,
  and lines that did nothing taken out. One change for files that are not valid: a long number has at most
  19 zeros, as AV1 says, not 20.
- **Stepping back (owner, 2026-12-26: "Proceed"):** the server's cache holds a film whole or not at all, within
  96 MiB (M6). In a longer one every step back read the film from its first frame. The helper now holds the
  last frames it drew, up to 256 MiB (`animated.rs`: about ten of 4K, forty of 1080p). A step back to one of
  them reads nothing; a step to before them all reads from the first once, and holds those before it for the
  steps after (Eliminate, for the steps within them; plants step_back_reads_all_again,
  frames_held_without_end). A film that fits is read once, however often it plays.
  - **Speed,** a step back from frame 50 of a 1080p film, a release build on talos beside other work: AVIF
    5.4 to 5.8 s before, WebP 3.1 to 3.2 s; to a frame held, under a microsecond. Drawing it comes on top.
  - **Not chosen:** the state of each decoder kept every N frames. Every format would have to give it, and a
    step would still read up to N frames.
  - **Memory:** only the image showing holds more than one frame; neighbours drawn ahead draw their first.
- **HEIC of layers, at paranoid-codecs `eb0e26f` (2026-12-26):** from `12b7b2c`. Pictures laid over each other
  (`iovl`) and cut and turned again (`iden`) are now shown whole, in AVIF too: asked for here, for three files of
  other programs' tests showed in part. All its code was read. "Shown in part" is still said where such pictures
  are of different colours.
  - **Right:** a file of two pictures over a colour is within 1 level of libheif 1.21.2 (`tools/gen-fixtures` asks
    its library for one: `heif-enc` makes none). libheif leaves out a picture that begins left of the whole.
  - **Recognised:** libheif gives such a file only the brand `mif1`, which says nothing of what is in it, and it
    was not opened. It is now, by the HEVC settings (`hvcC`) in its first 4 KiB (Engineer).
  - **Memory:** two transparent 4:4:4 pictures of 12 MP over each other take 20 bytes a pixel, and not 18. The
    budget for drawing ahead is now 20 for HEIC and AVIF (Engineer; plant heic_layers_not_budgeted). Three made
    of each other would take more; the helper's own limit holds those.
  - **JPEG at the same commit:** a sequential scan whose header gives a wrong range of coefficients is read, as
    libjpeg and browsers read it, and not refused.
  - **Films** need HEVC's prediction between pictures, a large new part, and wait for the owner. No photo of a phone or
    camera tried here needs them.
- **paranoid-codecs `97ba1df` (2026-12-26):** from `eb0e26f`. HEIC and AVIF stills faster, asked for here as decoding
  is nearly all of their time to open (docs/perf-baseline.md, "HEIC"). By its own count a HEIC photo in one frame
  takes 47% fewer instructions and AVIF photos 12 to 19% fewer, with the same output; no new `unsafe`. Its changes to
  HEIF and HEVC were read. JPEG XL mixes spot inks of a single lossy frame into its light, as libjxl does.
- **The first paint was the bare margin colour, now and then (2026-12-26):** the flicker gate failed once in
  `animation-timing`, and it was the viewer. Since M4b the background became the margin colour in the same batch
  as the map. The window manager shows the window when it gets to that, and the server paints it with the
  background of that moment: black, until the repaint about a millisecond later. With a compositor too. The first
  frame now stays the background until the server says that it has painted the window (Expose), or the window
  changes size (Eliminate, for a window shown at the size asked for).
  - **Shown:** with xfwm4 held until the viewer had asked, and the viewer then stopped, every start was black on
    both paths. 120 ordinary starts, half of them on a busy machine, showed it in none. The gate now forces that
    order (`tools/viewer-held`; plant margin_before_first_paint).
  - **Left:** a window manager that gives another size, as tiling ones do, can show the frame tiled, where it was
    the margin colour, until the frame of that size is drawn.
- **The gate waits a minute for its lock (2026-12-26):** the plant helper_kill_disabled leaves a stand-in for a
  hung helper alive for 30 seconds, holding the gate's lock, and the gate refused at once: every plant after it
  in a full run was refused and not judged (Engineer).
- **paranoid-codecs `94b91b3` (2026-12-27):** from `97ba1df`. Nearly all of it is film and sound for Capstan, in
  crates that are not built here. HEVC now decodes films, and a still by the same code: about 7% fewer instructions
  by its own count. Timed here by turns, 24 times each on a machine with other work, decoding took a median of 327 ms
  and not 354 for a HEIC photo in squares, 722 and not 796 in one frame; an AVIF grid the same. One new crate comes with it,
  `paranoid-reel`: read, as was the way of a still picture through HEVC, but not the parts for films.
- **Animated HEIC, at paranoid-codecs `e37181e` (2026-12-27):** from `94b91b3`. A HEIC file that has a film now plays as an
  animated AVIF does, by the same reader of boxes: silent, frame by frame, on up to four threads. Its frames may be stored
  in another order than they are shown in, which the decoder sorts out. A large HEIC picture stored as one frame is now
  decoded on four threads too. The rest of the change is Matroska, WebM and hardware decoding, for Capstan, and is not
  used here. What is used was read: no `unsafe`, and no new crate.
  - **Right:** two films made by libheif 1.21.2 are within 1 level of what it shows of them, with their times and passes.
    They are in 4:4:4: of films with fewer colours than pixels it takes the nearest one, where ours are between.
  - **Limits,** as for AVIF, each with a plant (Engineer): each frame may take the work of one picture, and a pass that of all
    together; a damaged frame ends the film before it; a frame of another shape is not drawn. The rule for sizes is
    now one function for both formats (`cartouche_format::shown_size`; Substitute).
  - **Memory:** two transparent pictures laid over each other take up to 22 bytes a pixel on four threads, and not 20, which
    the memory test caught. HEIC and AVIF stills are now budgeted at 22 (Engineer).
  - **Speed,** timed by turns with the build before, 10 times each, on a machine with much other work: a 12 MP photo in one
    frame decoded in a median of 588 ms and not 944, and the fastest quarter in 507 and not 672; one in squares the same
    as before (325 and 329).

## 12. Known risks

- **The window manager owns about 65 of the floor's 70 ms.** A control with compositing off is
  in M0b.
- **Huffman decoding** bounds large baseline JPEGs. Real photos have no restart markers, so cores
  don't help. Speculative parallel Huffman decoding (2–3 times on 4 cores in the literature) is a
  researched, complex option.
- **Real progressive files** cost about 4 times their baseline equivalents (16 MP: about 215 ms
  in libjpeg-turbo, 293 ms in zune-jpeg). Scaling barely helps, and the first AC scans can only
  run in parallel up to about 1.4 times.
- **Compositors that fade windows in** (picom, for example) show partial-opacity frames on map,
  whatever we do. Recorded as a residual; it isn't on the target host.
- **Containment** doesn't cover abort, stack overflow or endless loops until the helper process
  is adopted (§7).
- **Owning X11** means owning keymaps, visuals, multi-monitor placement, focus-stealing
  prevention and startup notification. Each is in §4.
- **Accessibility** is near nothing without a toolkit. The title carries the state.

## 13. Changes from draft 2 (red team)

P = performance reviewer, D = display and design reviewer, B = build and process reviewer.

| Finding | Change | Rung |
|---|---|---|
| Without a compositor, the area shows garbage during the decode (D) | Detect `_NET_WM_CM_Sn`; `background_pixmap` before map | Substitute |
| Sync request doesn't hold the old frame in xfwm4; fullscreen is unredirected (D) | Rewrote §4.2; pre-staged fullscreen; `BYPASS_COMPOSITOR=2`; resize is an owner decision | Engineer |
| The present check is client-side, with a race against server state (D) | Recast as necessary, not sufficient; repaint on Expose never refused | Engineer |
| Writing into a segment still being read tears (D) | Two or more SHM pixmaps, reused after completion; the type owns buffer state | Engineer |
| Sizing: one desktop's workarea, multi-head, minimum frame size, focus stealing (D) | Current desktop ∩ RandR monitor, position hints, minimum size, user time and startup id | Engineer |
| Visual and byte order assumed (D) | Derived from the visual's masks and byte order | Engineer |
| Format trait too thin: metadata, pixel formats, animation, pages, stored-axis hint (D) | §5 rewritten; shared `metadata` crate | Engineer |
| Sniffing fails for SVG and TGA; folder count unknowable (D) | Magic strength, content sniff, TGA rule, background sniff | Engineer |
| Wrong animation delay clamp (D) | ≤ 10 ms → 100 ms, absolute deadlines, title not per frame | Engineer |
| Title: Latin-1, spoofing, invisible in fullscreen (D) | Sanitise, Latin-1 copy, glyph (owner) | Engineer |
| Keyboard and folder edge cases (D) | ICCCM selection, MappingNotify, debounce, `OsStr` sort | Engineer |
| 4:4:4 fixtures; real photo's ICC skipped (P) | `gen.sh` refuses non-4:2:0; real corpus; re-baseline in M0b | Engineer |
| Slow pipeline order (P) | Resample, then ICC at target size, then orientation folded into the write | Eliminate |
| libjpeg-turbo gap measured at the wrong point (P) | Corrected; entropy-decoder spike | Substitute |
| MPF previews break goal 2 and correctness (P) | Dropped; decoder chosen by SOF type | Eliminate |
| Upload waits on the WM's grab and on Expose (P) | Worker renders into a shared pixmap; `background_pixmap` + `ClearArea` | Eliminate |
| WM round trips before map unmeasured (P) | One pipelined batch; a counter gate; sync advertised after the first frame | Engineer |
| Budgets lax or on the wrong fixture; median only (P) | Rebased with p90; `frame_ready − wm_ready` | Engineer |
| Method can't resolve the budgets (P) | Idle host, n ≥ 30, ABBA, probe-off control, cold cache | Engineer |
| Zoom, 1:1 and fullscreen latency; no memory budget (P) | Idle full decode into a pyramid, viewport rendering, pan from pixmap, budget counter | Engineer |
| RGB→BGRA expansion, 4-channel resize, separate orientation pass (P) | 3-channel resize, one BGRX write into SHM | Eliminate |
| `forbid` plus `allow` doesn't compile (B) | `deny` plus a single `#[expect]`, counted | Engineer |
| Containment over-claimed (B) | Rewrote §7; no shared locks; capped abandons; helper process measured in M2; CP-3 binary | Engineer / Substitute |
| The probe gate isn't independent, deterministic or proven in Docker (B, D) | Three layers: RECORD oracle, strict pixel probe against independent references, host probe; source-patch plants; Xvfb spike in M1 | Substitute / Engineer |
| The probe breaks the x11rb boundary; feature unification (B) | Probe outside the workspace; `-p app`; feature assertion | Engineer |
| Lint set short of Galley's; no canary (B) | §7 lint list, canary, `^warning` grep, required no-panic blocks | Engineer |
| Dependency `unsafe` and build scripts unchecked (B) | List checks against `docs/dependencies.md`; exact pins | Engineer |
| No licence, no notices, fixture licences, self-referential references (B) | Owner decision; notices gated; independent reference decoders | Engineer / Administer |
| Drop-in checks unspecified (B) | `unused_crate_dependencies`, metadata comparison, floors, registry fuzz target | Engineer / Eliminate |
| Missing gate steps (B) | Hidden characters, shellcheck, test-install, fuzz crate checks, expiring waivers | Engineer |
| Wall-clock gate; M0 measured without `overflow-checks` (B) | Counters gate; re-measure on the shipping profile | Engineer |
| Spike lineage (B) | Excluded now; deleted at M1 behind a tag | Eliminate |
| Rust 1.99.0 against the appendix's 1.99.1 (B) | 1.99.1 | Administer |
