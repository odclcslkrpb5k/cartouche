# Reviews of shared tools (AD-7)

One entry for each commit of the standard's tools (`tools/rust` in paranoid-typescript) that the
Dockerfile has pinned; the gate refuses a pin with none. The owner's condition for replacing a tool
of ours (2026-12-21): as good or better, and rejected if it misses a bug or a class of bug that ours
catches.

## 67314da9e0b0e8b22ce9fbacf269c9d4b45b3ca4

From: 58aea6bfae79b937116867d6676911a94d2b89c7
Ran: the source of rust-checks and the diffs of the other two, read; their tests; rust-checks beside our checks on 28 constants, 21 hidden-character files, 8 manifests and 3 test floors made to tell them apart, and on Cartouche; prove-checks on the toy gate again
Found: at a19c5fd rust-checks missed test files with no test that runs, source code named as an image, and constants holding a sentence; corrected there, and nothing ours finds is missed now. Two remarks left open there: one line a file for repeated NULs, and a [lints] table inside a multi-line string, which fools ours too. A floor of 0 is allowed there and refused here, by tools/check-structure

## 58aea6bfae79b937116867d6676911a94d2b89c7

From: none
Ran: the source of prove-checks and panic-sites, read; their tests; panic-sites beside our script on about 60 functions and on Cartouche; prove-checks beside ours on a toy gate with 17 planted bugs
Found: at 0287411 panic-sites dropped panics in std code that stayed out of line; corrected there. In prove-checks, a file git ignores outlived the plant that made it; corrected in a19c5fd
