# Performance baseline

Numbers from the M0 spike (`spikes/`). Each milestone appends a section. A median more than 20%
worse than the previous milestone's is flagged.

Host: Xubuntu 26.04.1, X11, xfwm4 4.20 with its compositor, 1920×1080 at 60 Hz, Intel i7-8650U
(4 cores, 8 threads, AVX2), 31 GB RAM, load average 1.8–2.1 during every run (other work was
running). The disk cache was warm.

## M0 (2026-12-12): spike

### Method

- **`spike-probe`** spawns the viewer with `--t0` (`CLOCK_MONOTONIC` taken just before spawn),
  so process creation is counted. It covers the screen with a magenta backdrop window, raised
  before each run. It watches the root window for the new top-level window. It then grabs nine
  2-row strips across the client area from the root window as fast as it can, about every
  0.3–0.5 ms. Under xfwm4's compositor the root window holds what is on screen.
- **Each grab is atomic.** The nine `GetImage` requests are sent inside `GrabServer`. Without
  that, the compositor repainted between strips, and the probe saw half-old, half-new captures
  that were artefacts of the probe itself.
- **Classification:**
  - *backdrop*: at least 98% magenta, meaning the window isn't visible yet;
  - *final*: at most 0.5% of pixels differ by more than 8 per channel from the reference grab;
  - *other*: anything else, which counts as flicker.

  The reference is the last visible grab at least 30 ms before the window closes, so the closing
  transition is never taken as final. `--expect` also compares the final frame with the source
  pixels.
- **"Visible"** is the first grab that matches the final frame. The compositor presents on the
  next vblank, so add up to 16.7 ms of scanout. Configurations are interleaved run by run.
- **Control (`--no-grab`):** with the probe not grabbing, the X11 viewers' timings moved by
  about 1 ms. GTK's draw moved by about 15 ms, since it makes more X traffic, and GTK still
  loses by more than 150 ms.

### Validating the probe

| Plant | Result |
|---|---|
| `naive`: white `background_pixel`, draws only after Expose | white frames caught in 2 of 7 runs. It flickers only when xfwm4 composites before the draw lands, so a probe run against a plant needs many runs, or a deterministic plant such as drawing 200 ms late |
| `--expect` on every X11 variant | final frame pixel-exact (match 1.0000) |

### S1 and S2: floor, a pre-decoded 1280×853 image (n=15, interleaved)

| Configuration | Visible: min / median / p90 / max (ms) | WM maps frame (median) | Flicker frames |
|---|---|---|---|
| x11rb, image set as `background_pixmap` before map | 43.1 / **69.6** / 79.4 / 79.9 | 38.6 | 0 |
| x11rb, `background None`, CopyArea on Expose | 66.1 / **72.3** / 99.0 / 107.3 | 36.3 | 0 |
| x11rb, `_NET_WM_WINDOW_OPACITY` 0 until drawn | 67.6 / **84.2** / 98.0 / 110.3 | 38.3 | 0 |
| GTK 4.22, Cairo renderer, plain `gtk::init` | 195.9 / **221.5** / 236.9 / 252.7 | 140.9 | 0 |
| GTK 4.22, GL renderer (default) | 252.5 / **274.2** / 289.5 / 323.6 | 146.0 | 0 |

- **Decision rule (plan §10) met:** x11rb is 152 ms faster than GTK's fastest setup, and no
  frame was seen before the content.
- GTK's final frame differed from the source in 7.4% of pixels (`expect_match` 0.9257), so it
  isn't drawing 1:1. Every x11rb variant is pixel-exact.
- **Where the x11rb floor goes:**
  - `exec` to `main`: 1.0–1.2 ms;
  - X connection and atoms: 0.5 ms;
  - header and window created: 3.5 ms;
  - `map_window` sent at about 4–5 ms;
  - with the image already in a server pixmap, drawn by about 6 ms;
  - **xfwm4 then takes about 35–40 ms to reparent and map the frame, and about 65 ms before the
    first Expose arrives and the window is composited.**

  So the floor is the window manager's. The viewer's own share is about 6 ms.
- **GTK's binary loads 111 shared libraries; x11rb's loads 3** (libc, libm, libgcc_s). GTK's
  `gtk::init` finished at 80–100 ms, and its frame was mapped at about 140 ms.

### The important behaviour: xfwm4 doesn't show a window until it is drawn into

A window with `background None` that's mapped at about 5 ms but drawn only at about 175 ms
(after a 12 MP decode) was **never shown empty**. In 8 runs every grab before 178 ms showed the
backdrop, and the first visible frame was the final image. xfwm4's compositor waits for the
first damage on a newly mapped window. The `naive` plant flickers because the server's
background fill counts as that damage. Consequences:

- Mapping at once and drawing whenever the frame is ready is safe on this host. The window
  manager's 65 ms overlaps the decode.
- `_NET_WM_WINDOW_OPACITY` 0 until the first draw costs nothing measurable here (12 MP: 197.8 ms
  against 197.7 ms). It is kept as protection against compositors that show undamaged windows.
  That's an Engineer fix aimed at other hosts. It isn't needed for xfwm4.

### S4: decode and scale (single thread, `spike-decode`, median of 7, target fits 1916×1008)

| Fixture | zune-jpeg + Lanczos3 | jpeg-decoder full + Lanczos3 | jpeg-decoder **scaled** + Lanczos3 | libjpeg-turbo `djpeg` (incl. process) full / 1/2 / 1/4 |
|---|---|---|---|---|
| 12 MP baseline (4000×3000, 5.0 MB) | 215 (decode 149, resize 68) | 226 | **128** (at 1/2: 102 + 22) | 132 / 92 / 75 |
| 12 MP, EXIF orientation 6 | 178 | 225 | **111** (at 1/2) | — |
| 24 MP baseline (6000×4000, 5.7 MB) | 334 (207 + 114) | 396 | **178** (at 1/2: 137 + 38) | 182 / 109 / 87 |
| 24 MP progressive (8.0 MB) | 881 (752 + 119) | 930 | **766** (720 + 42) | 599 / 514 / 474 |
| Real photo, 3278×5120 (4.5 MB) | 248 (150 + 88) | 305 | **89** (at 1/4: 84 + 5) | 129 / 78 / 59 |
| PNG 1920×1080, 8-bit (`png` crate) | 35 (21 + 11) | | | |
| PNG 1920×1080, 16-bit | 65 (53 + 12) | | | |
| PNG 1280×853, no resize | 11 | | | |

- **Scaled DCT decode is the biggest lever for baseline JPEGs:** about 1.7–2.8 times faster
  end to end. `jpeg-decoder` picks the largest of 1/8, 1/4, 1/2 or 1/1 that is at least the
  target size.
- **Progressive JPEG is the slowest case** at 0.75–0.93 s. Scaling saves only the inverse DCT,
  and every coefficient scan must still be decoded. libjpeg-turbo is about 1.4 times faster here.
- **Pure Rust is within about 1.1–1.4 times of libjpeg-turbo.** Substituting C would not change
  the picture.
- **Filters:** Box and Bilinear save 5–25 ms over Lanczos3 after a full decode, and almost nothing
  after a scaled decode.
- **Rotating for EXIF orientation** costs 3–6 ms with the spike's per-pixel loop.
- **Parallelism didn't help.** `jpeg-decoder`'s `rayon` feature was slower (12 MP scaled: 156 ms
  against 128 ms), because entropy decoding is serial. `fast_image_resize`'s `rayon` feature
  changed little. None of the 8 real JPEGs checked has restart markers (DRI), so the decode
  can't be split across cores.
- **The synthetic fixtures are plasma plus noise,** so they carry high entropy. The real photo
  gains far more from scaling (1/4) than the synthetic ones (1/2). The synthetic numbers are
  pessimistic for Huffman decoding.

### End to end: decode to visible (n=8, interleaved, probe on)

| Fixture | Strategy | Visible median (min–p90) | Decode | Resize | Rendered → drawn | Flicker |
|---|---|---|---|---|---|---|
| 12 MP JPEG | map at once, opacity 0 until drawn | **198** (186–214) | 132 | 33 | 15 | 0 |
| 12 MP JPEG | map at once, draw on Expose | 198 (178–224) | 139 | 33 | 13 | 0 |
| 12 MP JPEG | decode first, background pixmap, then map | 206 (167–213) | 107 | 25 | — | 0 |
| Real photo 3278×5120 | map at once, opacity | **154** (125–169) | 109 | 14 | 13 | 0 |
| PNG 1080p | map at once, opacity | **103** (96–116) | 28 | 26 | 27 | 0 |
| PNG 1080p | map at once, Expose | 101 (92–121) | 30 | 23 | 34 | 0 |

- **Decode runs 20–30% slower when it overlaps the window manager's work** (12 MP: 132–139 ms
  against 107 ms when nothing else is happening). The CPU is shared with xfwm4, the X server and
  the probe.
- **Uploading the frame before the window manager has finished managing the window stalls,**
  because xfwm4 holds the server grab. For PNG 1080p, rendered at 61 ms and drawn at 91–96 ms.
  `put_image` over the socket costs about 3–6 ms on its own. MIT-SHM isn't measured yet.
- **The compositor shows the frame 8–12 ms after the draw.**

### Open measurements

- MIT-SHM against `put_image`, uploading into a pixmap while the window manager manages the
  window.
- A control with xfwm4's compositor off, to separate framing latency from compositing latency.
  It wasn't run because it changes the owner's desktop.
- The first launch after login (cold page cache).
- 24 MP baseline and progressive end to end, and multi-page TIFF, SVG with text, and animated
  GIF/WebP decode costs.

## M0 red-team corrections (2026-12-12)

Three reviews, each briefed separately, checked M0: performance, display and design, and
process. Their changes to the plan are in plan §13. Corrections to the numbers above:

- **Two fixtures were 4:4:4, not 4:2:0.** ImageMagick turns chroma subsampling off at quality 90
  or above unless told otherwise, and `gen.sh` only told it for `photo-24mp.jpg`. Cameras write
  4:2:0 (or 4:2:2), so the 12 MP and 24 MP progressive rows above are pessimistic. `gen.sh` now
  sets 4:2:0 explicitly and refuses any JPEG fixture that isn't 4:2:0 (Engineer). Re-run on the
  corrected fixtures (load 3–4.5, `spike-decode`, n=9):

  | Fixture (4:2:0) | zune + Lanczos3 | jpeg-decoder scaled + Lanczos3 | jpeg-decoder scaled + Box |
  |---|---|---|---|
  | 12 MP baseline | 173 (decode 108, resize 61) | **100** (74 + 24) | 94 |
  | 24 MP progressive | 632 (510 + 122) | 587 (553 + 32) | 577 |

- **Real progressive files cost far less than the synthetic noise.** The performance reviewer
  converted the owner's real photo to progressive losslessly with jpegtran (same coefficients).
  At load 2.2–6.9 it measured: libjpeg-turbo 215 ms, zune-jpeg 293 ms, jpeg-decoder 325–381 ms,
  against 45–87 ms for the baseline file. At 1/8 scale jpeg-decoder was within 15% of its full
  decode.
- **The libjpeg-turbo comparison was taken at the wrong point.** At the scaled operating point
  on the real photo, `djpeg` took 45 ms at 1/8 and 58 ms at 1/4, against jpeg-decoder's 80 and
  87.5 ms: a gap of 1.5–1.8 times, not 1.1–1.4. Huffman decoding is about 92% of a scaled
  decode.
- **jpeg-decoder without `rayon` is not single-threaded.** It starts a thread per component for
  the inverse DCT on outputs over 128×128. So "rayon was slower" compared rayon against std
  threads.
- **The real photo carries an Adobe RGB ICC profile.** Its 154 ms end to end skipped the colour
  conversion it needs. moxcms costs 61–72 ms at full resolution and 1.5–2.3 ms at the target
  size, so the conversion goes after the resample.
- **Linear-light Lanczos is slow:** 3000×2000 to 1512×1008 took 88–94 ms, against 22–24 ms in
  sRGB space.
- **The upload stall is confirmed as the window manager's server grab.** In every end-to-end
  configuration the upload's round trip completes at the same time as the first Expose
  (PNG 1080p: uploaded 90.4 ms, Expose 90.4 ms, after rendering at 63 ms). For the 12 MP image,
  rendered at about 170 ms, after the grab, `put_image` of 5.4 MB plus a round trip still took
  15 ms. That is the case for MIT-SHM.
- **Host noise is large.** The same binary on the real photo at 1/4 took 87.5, 107.6, then
  211.5 ms as load rose from 2.2 to 6.9. The CPU governor is powersave with turbo on (a 15 W
  U-series part). n=8 can't resolve a 14% budget. Later baselines use an idle host, n of at
  least 30, ABBA order, and record the governor and thermal state.

## M0b (2026-12-12): measurements the red team asked for

The host was **not** idle: a Firefox tab used about half a core throughout, and load ran 3.8–8.
Every absolute time here is inflated, xfwm4's own framing most of all: it mapped the frame at
70–93 ms, against 36–40 ms in M0. The *structural* results (which variant shows what, counts,
instruction counts) don't depend on load. The idle re-baseline (n ≥ 30) is still to do.

### Probe change: the title bar is watched too

The probe now also grabs a 1-row strip through the title bar, inside the same server grab.
`deco_lead` is how long the frame was visible before the correct content.

**This overturns an M0 conclusion.** M0 said xfwm4 doesn't show a window until it is damaged.
In fact, with compositing on, xfwm4 shows the **frame and title bar** of a `background None`
window while the client area still shows what was underneath. The M0 probe looked only at the
client area, so it classified that as "not visible yet":

| Variant (compositing on) | `deco_lead` max | Flicker in the client area |
|---|---|---|
| `expose` (map at once, no opacity), PNG 1080p | 28 ms | 0 |
| `expose`, 12 MP | **126 ms** | 0 |
| `shmbg` (map at once, opacity 0 until drawn), PNG and 12 MP | **0** | 0 |
| `shmbg-premap` (background pixmap set before map) | 0 | 0 |

So `_NET_WM_WINDOW_OPACITY` 0 until the first draw is **required** on xfwm4, not just
protection for other compositors. It hides the frame as well as the client.

### Compositing off (xfwm4 `use_compositing=false`, restored after; n=8)

| Variant | Visible median (ms) | `deco_lead` max |
|---|---|---|
| floor, `shmbg-premap` | **56.9** | 0 |
| floor, `shmbg` (opacity is ignored without a compositor) | 71.1 | 0 (the frame arrives instantly) |
| PNG 1080p, `shmbg` | 119.7 | **72.7** |
| PNG 1080p, `shmbg-premap` | 146.9 | 0 |
| 12 MP, `shmbg` | 187.0 | **150.2** |
| 12 MP, `shmbg-premap` | 211.9 | 0 |

Without a compositor, mapping at once shows the window frame around a see-through client for up
to 150 ms. Setting the background pixmap before map shows frame and image together. It costs the
overlap with the window manager's framing (about 25 ms on 12 MP). This confirms plan §4.1's
two-path design. Compositing itself adds about 13 ms to the floor (57 against 70 ms).

### Startup costs (compositing on, timeline medians)

- `_NET_REQUEST_FRAME_EXTENTS` round trip: **0.8–1.0 ms.** Skipping it with a hard-coded
  estimate (1, 1, 28, 1) gave a window the window manager then resized (`geom_changes=1`), and
  the probe lost the frame. Keep the request. A fallback estimate, used only when the window
  manager doesn't support it, must err small.
- Creating the SHM segment and pixmap (memfd, mmap, attach, `ShmCreatePixmap`): **0.1–0.2 ms.**
- Advertising `_NET_WM_SYNC_REQUEST` and its counter before map: **xfwm4 sent no sync request
  at map** (0 in 10 runs), and visible time was within noise. It may be advertised at creation.
- **SHM does not escape xfwm4's management grab.** A `ClearArea` sent while xfwm4 is managing
  the window still waits for it. Visible time is about max(drawn, window manager ready) plus one
  compositor frame. What SHM removes is the 5–15 ms upload (12 MP: rendered → drawn 6.6 ms with
  SHM, against 11.5 ms with `put_image`).

### Decoder choice, by instruction count (`perf stat`, all threads, per decode)

| File | zune-jpeg full + resize | jpeg-decoder scaled + resize | libjpeg-turbo `djpeg` 1/4 |
|---|---|---|---|
| 12 MP (4:2:0) | 756 M | **719 M** | 370 M |
| Real photo 3278×5120 | 928 M | **643 M** | 440 M |
| Real photo, progressive (jpegtran) | 2.12 G | **1.67 G** | 1.05 G |
| 24 MP progressive (synthetic) | 3.20 G | **2.97 G** | — |

- **jpeg-decoder scaled wins on every file, progressive included,** so the red team's "zune for
  progressive" isn't borne out here. Choosing the decoder by SOF type is dropped.
- **libjpeg-turbo uses 1.5–1.9 times fewer instructions.** That's the headroom for a better
  entropy decoder.
- **Profile of jpeg-decoder:**
  - baseline: about 70% Huffman (`decode_internal` with the block decode inlined, plus
    `HuffmanDecoder::decode` and `read_bits`);
  - progressive: about 49% in AC refinement (`refine_non_zeroes`).

### Pipeline v2 (plan §4.3 order) on the real photo with an Adobe RGB profile

Wall clock at load about 8, so read the ratios, not the totals:
- ICC to sRGB at the target size: **2.1–2.8 ms**;
- 3-channel resize: 3.5–4.9 ms;
- the oriented BGRX write: about 1 ms for 645×1008, and 10–12 ms for an orientation-6 image of
  1344×1008, because the spike's per-pixel loop isn't tiled (a target for M2).

## M0b item 5 (2026-12-12): idle re-baseline, n=30

`spikes/m0b-idle.sh`, 234 s.
- **Host:** Firefox closed. CPU 83–84% idle over a 2 s sample (Xorg, containerd and xfwm4 are
  the residual), so the run used `FORCE=1`. Load average 1.9–2.7. Governor powersave. **CPU
  package 83–87 °C**, so a 15 W U-series part is likely thermally throttled here.
- **Path:** compositing on; every viewer run used `shmbg`, the plan's compositor path.
- **Order:** configurations interleaved; probe on (overhead control below).
- **Result: 240 runs with zero flicker, `deco_lead` 0 and no anomalous captures.** The two
  glitches seen in the dry run on a busy desktop (2% and 6% of pixels) didn't recur, so they came
  from other windows drawing in that area.

| Case | Visible: min / median / p90 / max (ms) | WM frame map | Ready (rendered) | Drawn |
|---|---|---|---|---|
| Floor, pre-decoded 1280×853 | 71.6 / **79.2** / 90.2 / 111.8 | 33.3 | 7.6 | 51.4 |
| GTK 4 Cairo, same floor | 225.4 / **258.9** / 275.1 / 298.7 | 158.5 | — | 248.2 |
| PNG 1920×1080 | 98.8 / **115.7** / 129.9 / 146.6 | 57.0 | 62.1 | 99.5 |
| 12 MP baseline JPEG (4:2:0) | 137.8 / **165.6** / 183.7 / 201.2 | 45.8 | 146.2 | 151.3 |
| 12 MP, EXIF orientation 6 | 144.4 / **178.9** / 192.0 / 208.6 | 43.3 | 158.4 | 163.1 |
| 24 MP baseline JPEG | 245.0 / **258.3** / 286.6 / 294.7 | 49.0 | 238.4 | 244.3 |
| Real photo 3278×5120, Adobe RGB | 154.3 / **175.9** / 188.3 / 200.3 | 27.7 | 157.9 | 162.5 |
| Same photo, progressive | 444.8 / **498.9** / 515.9 / 540.6 | 25.4 | 479.6 | 482.9 |

GTK's frame showed up to 91 ms before its content (`deco_lead`), so GTK isn't flicker-free on
xfwm4 either.

**Two regimes:**
- **Window-manager-bound, when ready before about 60 ms** (floor, PNG): the draw is held while
  xfwm4 manages the window. The floor is ready at 8 ms but drawn at 51. The PNG is ready at
  62 ms but drawn at 99. Visible ≈ drawn + 15–30 ms. Only a faster window manager, or less work
  for it, helps.
- **Decode-bound** (every JPEG above): visible ≈ ready + 5 ms to draw + 12–15 ms for the
  compositor. Here every millisecond of decode counts.

**Decode inside the viewer, against the standalone benchmark (same idle run):**

| Case | In the viewer: decode / resize / write (ms) | Standalone (`spike-decode`, n=15) |
|---|---|---|
| PNG 1080p | 25.7 / 20.9 / 8.9 | 25.6 / 15.7 / 3.0 |
| 12 MP | 108.3 / 26.7 / 7.4 | 80.6 / 17.8 / 2.7 |
| 24 MP | 197.4 / 29.1 / 7.4 | 140.8 / 14.9 / 2.6 |
| Real Adobe RGB | 135.8 / 9.1 / 3.0 (ICC 3.8) | 98.1 / 4.6 / 1.0 (ICC 2.2) |
| Real progressive | 458.1 / 8.5 / 3.1 | 364.6 with zune ("auto"); the viewer used jpeg-decoder |

Work inside the viewer runs 30–40% slower than standalone, with resize and write doubling. The
decode shares the CPU with xfwm4, Xorg and the probe during the window manager's busiest 100 ms,
on a throttled package. Levers for M2:
- resize without Lanczos for small reductions (a 7% downscale of the PNG costs 16–21 ms);
- a tiled, vectorised BGRX write (7–16 ms, and orientation 6 doubles it);
- worker thread priority.

**Probe overhead control (`--no-grab`, n=15):** 12 MP rendered at 137.5 ms against 146.2 ms with
the probe grabbing (about 6%), and drawn at 142.6 ms against 151.3. PNG within noise (97.4
against 99.5 ms drawn). Probe-on numbers overstate decode-bound cases by about 9 ms.

## M2 (2026-12-13): the real pipeline on the desktop, n=15

`probe screen`, the real viewer through its decode helper, 7 configurations interleaved, 105
runs in 1 min 42 s. Firefox closed; load average 1.0–2.3. Compositing on (the opacity path).
**Zero flicker captures and zero title-bar lead in all 105 runs.** `-hp` runs give the helper
`GLIBC_TUNABLES=glibc.malloc.hugetlb=1`.

| Case | Visible: min / median / p90 / max (ms) | M0b idle median / p90 | M2 target |
|---|---|---|---|
| Floor: pattern 1280×853 | 65.4 / 109.2 / 114.2 / 128.6 | 79 / 90 | ≤ 80 / 95 |
| PNG 1920×1080 | 90.5 / 129.8 / 163.5 / 173.5 | 116 / 130 | ≤ 105 / 120 |
| PNG, huge pages | 105.3 / **112.2** / 136.9 / 161.8 | | |
| 12 MP baseline JPEG | 116.8 / 155.6 / 169.2 / 182.3 | 166 / 184 | ≤ 150 / 170 |
| 12 MP, huge pages | 115.2 / **147.2** / 155.6 / 156.5 | | met |
| 24 MP baseline JPEG | 187.5 / **229.7** / 241.8 / 246.0 | 258 / 287 | — |
| Real photo 3278×5120, Adobe RGB | 133.9 / **159.4** / 166.3 / 171.1 | 176 / 188 | ≤ 160 / 175, met |

**Huge pages are adopted** for the helper (`helper::tunables`): better median and p90 for both
the PNG and the 12 MP file, against the feared compaction stalls.

**This run started slower than the last.** Exec to `main` was 3.8 ms in every case, against
1.0 ms in the run of 2026-12-12 (`main` runs before any of our code, and under Xvfb it is the
same before and after this milestone's changes). The window manager's map came 16–40 ms later
too. Both are machine state, not code, as far as this run can tell, but the floor and PNG are
the window-manager-bound cases, so they took most of it.

**The floor case had stopped being a floor.** M0b's floor was a pre-decoded bitmap; ours renders
the test pattern, and that took 13 ms of per-pixel divisions in the helper (46 ms on the loaded
desktop). The pattern renderer now precomputes its columns: 2 ms. The floor and PNG are to be
measured again with that and huge pages on (two configurations, under a minute).

**Where the time goes, under Xvfb (timeline phases, medians):** PNG 1080p decode 20–24 ms,
resample 14.5, write 3.3 (6.0 before the populated frame); 12 MP decode 60, resample 14,
write 2.4 (4.3 before). The resample's cost is mostly fixed, not the filter (docs/plan.md §4.3).

**Mutation testing** (`tools/mutants`): 359 caught, 25 missed, 1 timeout, 78 unviable; 3 more
closed. The rest are equivalent or process-level (commit message of the M2 mutation commit).
**Fuzzing**: 600 s, 224,661 runs, no crash.

### M2 re-measure (2026-12-13, 11:48): two modes, set by the host

Floor (pattern now 2 ms), PNG and 12 MP, n=15 each, huge pages on, Firefox closed, load 0.5.
Zero flicker. Medians / p90: floor 106.8 / 111.7, PNG 126.1 / 130.3, 12 MP 149.1 / 163.7.

**Every run is in one of two modes, for the whole run:**
- **fast:** exec to `main` 1.0–1.7 ms, the helper's work 3–4 times quicker, the window manager's
  map 58–90 ms. Floor visible 61–73 ms (target ≤ 80), PNG 91–93 ms (target ≤ 105).
- **slow:** exec to `main` 3.8–4.7 ms (before any of our code runs), everything after it
  stretched by the same factor; the floor at 105–117 ms. 10 of 15 floor runs and 13 of 15 PNG
  runs were slow.

A whole-process factor of 3–4, starting before `main`, on an idle machine with the `powersave`
governor and `balance_performance`, is the CPU: a new process lands on a core still clocked down
or deep asleep. It also explains why runs with Firefox open (busier cores) were faster on
2026-12-12. Nothing the viewer does sets it. Confirming it would mean a run with the
`performance` governor or energy preference, which is the owner's machine setting to change.

Targets are reports, not gates (docs/plan.md §1, §6). In fast mode the floor and PNG meet
theirs; the decode-bound cases meet theirs in either mode.

## paranoid-codecs on the desktop (2026-12-20), n=15

`probe screen`, the released build `799a6a8` (jpeg-decoder, gif) against `f0924dc`
(paranoid-jpeg, paranoid-gif), 8 configurations interleaved, 120 runs in 2 min 14 s. Firefox
closed, load average 0.6 at the start. **Zero flicker captures and zero title-bar lead in all
120 runs.** Visible, in ms:

| Case | Old median / p90 | New median / p90 | Slow-mode medians, old → new (runs) |
|---|---|---|---|
| 12 MP baseline JPEG | 188.3 / 203.3 | 183.1 / 207.4 | 190.4 (13) → 188.2 (12) |
| 24 MP baseline JPEG | 212.8 / 231.2 | 219.4 / 243.3 | 215.2 (14) → 226.0 (12) |
| 24 MP progressive JPEG | 466.4 / 492.2 | 436.4 / 493.6 | 465.2 (14) → 451.5 (12) |
| 4K screenshot GIF | 175.8 / 180.8 | 174.9 / 184.6 | 175.8 (13) → 175.1 (14) |

Slow mode is a timeline `main` of 2.5 ms or more (see "M2 re-measure"); most runs were in it.
On screen the safer decoders cost nothing a person could notice: +11 ms at 24 MP baseline, the
size where the decode benchmark found +16 to +23 ms, and faster on progressive files.

## paranoid-png on the desktop (2026-12-21), n=15

`probe screen`, `4d83d07` (png crate) against `73f4ccf` (paranoid-png at `692964e`), 10
configurations interleaved, 150 runs in 2 min 40 s. Firefox closed, load average 1.4 at the
start. **Zero flicker captures and zero title-bar lead in all 150 runs.** Medians in ms; decode
is the helper's own `decode_us`:

| Case | Visible, old → new | Slow mode, old → new (runs) | Decode, old → new |
|---|---|---|---|
| 1080p PNG | 214.1 → 191.3 | 218.3 (9) → 191.3 (11) | 35.9 → 35.4 |
| 4K screenshot PNG | 209.4 → 201.4 | 212.5 (11) → 201.4 (11) | 34.3 → 35.9 |
| The owner's 16.8 MP photo, PNG | 275.9 → 313.7 | 276.1 (12) → 321.0 (11) | 193.9 → 205.9 |
| 12 MP synthetic noise, PNG | 223.1 → 284.7 | 233.2 (10) → 304.0 (10) | 136.9 → 177.5 |
| 12 MP JPEG (control, unchanged) | 161.2 → 182.1 | 161.4 (11) → 191.1 (10) | 87.6 → 93.1 |

The control's code is the same in both builds, yet its visible median moved 21-30 ms: at n=15
the visible times cannot resolve a gap below about 30 ms here. The decode column can, and
agrees with the in-process benchmark: +12 ms on the real photo, +41 ms on synthetic noise,
nothing on 1080p and screenshots.

## paranoid-codecs `692964e` against `6422739` (2026-12-21), in process, n=15

Interleaved, four threads for JPEG, identical pixels on every file. **The machine was in use**
(load about 2.5, Firefox open), so medians are good to about 20 ms at best. In ms, old → new:

| File | Half size | Full size |
|---|---|---|
| 12 MP JPEG | 65.7 → 64.7 | 101.8 → 102.3 |
| 24 MP JPEG | 122.2 → 123.8 | 204.1 → 198.6 |
| 24 MP progressive JPEG | 372.5 → 363.5 | 445.4 → 454.8 |
| Real photo, JPEG | 84.9 → 81.7 | 136.7 → 123.8 |
| Real photo, progressive JPEG | 295.3 → 274.3 | 340.1 → 359.8 |
| Real photo, PNG | | 234.4 → 253.7 (minimum 221.4 → 220.7) |
| 1080p PNG | | 25.3 → 28.5 (minimum 22.9 → 23.2) |
| 12 MP GIF | | 202.4 → 200.8 |

The one likely cost is full-size progressive JPEG, a few per cent (paranoid-codecs measured 4-6%
at `c7d4914` on its own machine). Not settled here: that takes an idle run.

## paranoid-codecs `a8d3312`: TIFF against `tiff` 0.11.3, GIF against `6422739` (2026-12-22)

In process, interleaved, n=9, median ms, identical pixels. **The machine was in use** (load about
3). Instructions a decode, which load does not change, in millions.

| File | Time, old → new | Instructions, old → new |
|---|---|---|
| Real 16.8 MP photo, uncompressed TIFF | 38.7 → 47.6 | 98 → 107 |
| the same, LZW | 506.2 → 319.0 | 2532 → 2178 |
| the same, Deflate | 411.9 → 289.8 | 1589 → 1299 |
| the same, grey, LZW | 220.5 → 152.0 | 1336 → 1210 |
| the same, RGBA, Deflate | 488.2 → 331.9 | 1985 → 1678 |
| 4K screenshot, uncompressed TIFF | 3.2 → 4.1 | 35 → 40 |
| the same, LZW | 66.3 → 48.4 | 328 → 258 |
| the same, Deflate | 32.9 → 28.7 | 172 → 193 |
| 12 MP photo GIF | 252.6 → 144.8 | 1554 → 831 |
| 800×600 animation GIF, all 60 frames | 520.3 → 280.5 | |
| 4K screenshot GIF | 38.5 → 19.7 | |

## SVG: paranoid-svg against `resvg` 0.51.0 (2026-12-23)

In process, alternating, 1800 px on the longer side, no fonts, the best of 3, over the 115 drawings
above 60 kB under /usr/share that both draw alike. **The machine was in use** both times.

| | `acc5c7f`, load about 3 | `a48ff2b` (adopted), load about 9 |
|---|---|---|
| Total, resvg → paranoid-svg | 12942 → 9519 ms | 19265 → 14465 ms |
| Median | 50 → 44 ms | 72 → 60 ms |
| Over 20 ms faster / slower | 34 / 6 | 34 / 8 |
| Most lost by one | 34 ms (97 → 131) | 142 ms (1995 → 2137), which gained 118 at load 3 |

The one with the least to spare is greybird.svg, a wallpaper of wide blurs: 575 → 601 ms.

## WebP: paranoid-webp `875e052` against `image-webp` 0.2.5 (2026-12-22)

In process, alternating, best of 7, load about 1, pixels equal to libwebp's from both. In ms. The
decoding is unchanged at `8e39b5c`, which was adopted.

| File | old → new |
|---|---|
| 24 MP, q80 | 656 → 557 |
| 12 MP, q80 | 337 → 301 |
| 12 MP with grain, q95 | 624 → 630 |
| 12 MP, lossless | 279 → 260 |
| 1080p screenshot, lossless | 39 → 31 |
| 3.7 MP wallpaper, lossless | 29 → 40 |
| 5.2 MP wallpaper, q95 (the most lost) | 36 → 48 |
| 80 icons and small pictures, together | 59 → 44 |

## The five small formats: paranoid-codecs `eda0191` against our own decoders (2026-12-23)

In process, alternating, best of 7, load about 4, equal pixels from both. In ms. A 9 MP photo with
grain unless it says otherwise; the new figures leave out widening grey to RGB, about 7 ms here.

| File | old → new |
|---|---|
| PPM, PGM, PBM | 186 → 13, 81 → 4, 58 → 6 |
| TGA: 24 bits, run-length, 256 colours, 32 bits | 128 → 24, 129 → 23, 122 → 14, 132 → 40 |
| BMP: 24 bits, 256 colours, 32 bits | 67 → 10, 69 → 27, 188 → 36 |
| QOI, 3 MP | 44 → 11 |
| 1080p screenshot: BMP, PPM, QOI, TGA run-length | 15 → 2, 49 → 3, 29 → 7, 28 → 5 |
| Icon to 256 px, of PNGs and of bitmaps | 2.1 → 1.0, 2.5 → 0.4 |

## The formats new since M8, on the desktop from another machine (2026-12-24), n=15

`tools/desktop-bench run flapper.local`: `1454142`, the gate's build, run over ssh from a temporary
folder on the same laptop, by turns with the release installed there (`799a6a8`). 14 configurations,
210 runs in 4 min. Firefox was closed only seconds before, load average 1.6 at the start. **Zero
flicker captures and zero title-bar lead in all 210 runs.** Visible, in ms:

| Case | Median / p90 | Installed, median / p90 |
|---|---|---|
| 12 MP baseline JPEG | 154.3 / 162.8 | 154.8 / 183.3 |
| 24 MP baseline JPEG | 228.5 / 241.5 | 215.9 / 223.8 |
| 24 MP progressive JPEG | 444.1 / 475.3 | |
| 1080p PNG | 168.7 / 185.6 | 171.0 / 182.6 |
| 12 MP CMYK JPEG, colours not halved | 239.3 / 252.6 | |
| 12 MP AVIF, one frame | 782.6 / 834.3 | |
| 12 MP AVIF, a grid of twelve | 427.6 / 477.5 | |
| 12 MP JPEG XL, lossy | 547.0 / 587.2 | |
| 24 MP JPEG stored anew as JPEG XL | 711.2 / 762.5 | |
| SVG, plain / with text | 132.4 / 158.5, 159.4 / 198.4 | |

- Most runs were in slow mode (see "M2 re-measure"), as before.
- 24 MP baseline is 13 ms behind the older release: real, see the next section.
- One run in 210 stands out: the first of the AVIF grid took 2188 ms, 2128 of them decoding, and the
  others at most about 480. It was the second window of all. Not seen again, see the next section.
- An AVIF of one frame is the slowest: AV1 itself is read on one thread.

## The two questions left open (2026-12-26), n=40

`probe screen` on the same laptop over ssh: `26a1b69` by turns with the release `799a6a8`, 210 runs in 4 min.
Firefox closed two minutes before, load average 0.9 at the start. **Zero flicker captures and zero title-bar
lead in all 210 runs.** Visible and the helper's `decode_us`, in ms:

| Case | Runs | Visible, median / p90 / max | Decode, median |
|---|---|---|---|
| 24 MP baseline JPEG, `799a6a8` | 40 | 203.6 / 221.1 / 230.7 | 133.2 |
| the same, `26a1b69` | 40 | 219.0 / 243.3 / 278.7 | 154.7 |
| the same again, `26a1b69` | 40 | 217.6 / 228.6 / 247.5 | 151.9 |
| 12 MP AVIF, a grid of twelve | 80 | 415 / 477 / 538.8 | 337 |
| the same, viewer and file newly copied each time | 10 | 390 / 407 / 452.0 | 311 |

- **24 MP baseline JPEG** opens 10 to 15 ms later than with jpeg-decoder, all of it decoding. That is the
  cost found when paranoid-jpeg was adopted (+16 to +23 ms; plan §11, 2026-12-20), within the owner's bar.
- **The 2188 ms run of the AVIF grid** did not come again in 90 runs, not with files just copied either. It
  came seconds after Firefox was closed, which goes on using processors while it ends; that is a guess.

## HEIC (2026-12-26), n=15

`probe screen` on the same laptop over ssh: `3fa50f9`, the release, five configurations by turns, 75 runs in
2 min. Firefox closed two minutes before, load average 0.5 at the start. **Zero flicker captures and zero
title-bar lead in all 75 runs.** Nearly all runs in slow mode (see "M2 re-measure"). In ms:

| Case | Visible, median / p90 | Decode, median |
|---|---|---|
| 12 MP HEIC in squares of 512, as an iPhone makes it | 492 / 588 | 424 |
| 12 MP HEIC, one frame | 997 / 1114 | 928 |
| 24 MP HEIC in squares of 512 | 812 / 912 | 710 |
| 12 MP AVIF, a grid of twelve | 400 / 442 | 332 |
| 12 MP baseline JPEG | 139 / 167 | 85 |

- **All of it is decoding:** 86 to 93% of the time to visible. What the viewer adds is as for any format.
- **One frame** is the slowest thing Cartouche opens that was measured: it is read on one thread. The photos of
  phones are in squares, read on four.
- The images are made by x265 at quality 60 from a synthetic picture, so real photos will differ.

## paranoid-codecs `97ba1df` against `eb0e26f` (2026-12-26), n=15

`probe screen` on the same laptop over ssh: `cc9c319` by turns with the release `3fa50f9`, 120 runs in 3 min.
Firefox closed two minutes before, load average 0.6 at the start. **Zero flicker captures and zero title-bar lead
in all 120 runs.** Visible in ms, and the mean of new less old, run by run, with its standard error:

| Case, 12 MP | Old, median / p90 | New, median / p90 | Visible, new less old | Decode, new less old |
|---|---|---|---|---|
| HEIC in squares of 512, as an iPhone makes it | 640 / 699 | 531 / 553 | -126 ± 9 | -124 ± 9 |
| HEIC, one frame | 1184 / 1250 | 906 / 979 | -247 ± 14 | -250 ± 12 |
| AVIF, a grid of twelve | 524 / 560 | 448 / 513 | -57 ± 15 | -48 ± 12 |
| AVIF, one frame | 474 / 545 | 497 / 545 | +4 ± 21 | +23 ± 19 |

- **HEIC opens a fifth sooner,** and the AVIF grid about a tenth. Of an AVIF of one frame no difference can be told.
- **The laptop was slower than three hours before:** the same release took 492 ms for the HEIC in squares then, and
  640 here. It slows within a run too: by its last third most cases decode a tenth to a quarter slower than in the
  first, in both sections, which looks like heat (not measured). So compare columns, not sections.
- An AVIF of one frame took 783 ms on 24 December, before one frame was read on
  several threads (paranoid-codecs `fbee7b5`).
