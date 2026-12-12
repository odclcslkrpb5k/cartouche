# M0 spike (throwaway)

Measurement code for docs/plan.md §10 M0. Not held to the standard. Results: docs/perf-baseline.md.

- `x11/`: `spike-x11`, the toolkit-free viewer with startup variants (`--variant`), raw or decoded input.
- `gtk/`: `spike-gtk`, the GTK 4 comparison. Build it with `Dockerfile.gtk`, since the host has no GTK headers.
- `probe/`: `spike-probe`, the on-screen flicker probe and first-frame timer (runs on the real desktop).
- `decode/`: `spike-decode`, decode and scale timings.
- `fixtures/gen.sh`: regenerates the synthetic fixtures (ImageMagick and Pillow). The outputs are not committed.
