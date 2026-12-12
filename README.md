# Cartouche

A small, fast, flicker-free image viewer for Linux (X11), in Rust with no GUI toolkit.

In priority order, it aims for:

1. the shortest time from launch to the image on screen;
2. no flicker or jank: only complete, correctly sized, oriented and colour-managed frames are
   ever shown;
3. a minimal interface: the window is the image, and state goes in the title.

**Status:** planning. Nothing to install yet.
- [docs/plan.md](docs/plan.md) is the design.
- [docs/perf-baseline.md](docs/perf-baseline.md) holds the measurements behind it. On the target
  machine, a pre-decoded image is on screen in about 70 ms, against about 221 ms for the same
  image in GTK 4.
- `spikes/` is the throwaway measurement code.

Licence: MIT ([LICENSE](LICENSE)).
