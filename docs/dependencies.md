# Dependencies (TC-7)

Every external crate, why it's here, and what was reviewed. `tools/check-structure` compares the
two marked lists below with the crates actually linked into `cartouche` (normal and build
edges): a shipped crate whose source contains `unsafe`, or that runs code at build time (a build
script or proc macro, TC-4), fails the gate until it's listed here after review.

## Shipped in the binary

None yet (M1a). x11rb arrives in M1b, the decoders in M2.

### Reviewed: crates containing `unsafe`

<!-- reviewed-unsafe: begin -->
<!-- reviewed-unsafe: end -->

### Reviewed: crates with build scripts or proc macros

<!-- reviewed-build: begin -->
<!-- reviewed-build: end -->

## Development only (tests; never shipped)

| Crate | Why |
|---|---|
| `proptest` (`=1.12.0`, no default features, `std`) | property tests (TS-16): the size planner, orientation composition |
