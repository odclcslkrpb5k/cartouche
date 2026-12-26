# Reviews of shared tools (AD-7)

One entry for each commit of the standard's tools (`tools/rust` in paranoid-typescript) that the
Dockerfile has pinned; the gate refuses a pin with none. The owner's condition for replacing a tool
of ours (2026-12-21): as good or better, and rejected if it misses a bug or a class of bug that ours
catches.

## 2f925ff0997968fb251b430bdbba0f41ed371e76

From: 5a8147f19e31cc54417c7ba9dce738c72fc3e8ab
Ran: the diff, read (two commits change the tools: 50a5428 prove-checks, f31d654 panic-sites); their 73 tests; panic-sites on Cartouche, and with a function planted that can panic in two ways; --applies-only on our plants
Found: nothing. The panic list is the one 5a8147f made. Both planted panics were new lines, then marked unreviewed by --record, and --check refused them until read. {changed} gives the formatter only the files a plant changed: --applies-only takes 33 s beside a build. rust-checks has no change

## 5a8147f19e31cc54417c7ba9dce738c72fc3e8ab

From: 15ccb14763ffa8fcf5cf26bbd9bac6c45b5b4655
Ran: the diffs of 8b4695e, 1b045e7, 465162c and 5a8147f, read (only prove-checks changed); its tests; 465162c's --applies-only beside 15ccb14's on our 148 plants, with a wrong test name and a line too long put into two of them
Found: nothing missed that 15ccb14 catches. It also caught both of those, which only a run of the gate would have. At 1b045e7 we held it: counts that vary with the lockfile, and the formatter run on trees with no Rust changed; both corrected in 465162c. 5a8147f, which goes on past a wrong name in the table to try the plants, was asked for from here. It costs a gate run a minute or so more: 15 s became 38 s on a quiet machine, 69 to 106 s on a busy one

## 15ccb14763ffa8fcf5cf26bbd9bac6c45b5b4655

From: 09a8c6a82f02c4c72b93285a80d052fdba9e1b30
Ran: the diff, read; their tests; panic-sites beside 09a8c6a's list on Cartouche: none lost, five new
Found: nothing. It lists failed allocations in code std holds compiled (a byte vector's push, format!, String::clone), which 09a8c6a did not. Its README names four more std functions it still cannot see. prove-checks and rust-checks have no code changes

## 09a8c6a82f02c4c72b93285a80d052fdba9e1b30

From: 67314da9e0b0e8b22ce9fbacf269c9d4b45b3ca4
Ran: the diffs, read (12659f4, on the way, was never pinned here); their tests; panic-sites beside our old script on 44 functions, beside 67314da's on Cartouche, and on an allocation planted next to a reviewed one; every step of the gate that uses the tools
Found: nothing. 67314da's panic-sites missed that allocation, as another project found; this one names the call. test-floor now wants the exact count, which we asked for after our own floors went stale: a test added means `rust-checks test-floor --record` in the same change

## 67314da9e0b0e8b22ce9fbacf269c9d4b45b3ca4

From: 58aea6bfae79b937116867d6676911a94d2b89c7
Ran: the source of rust-checks and the diffs of the other two, read; their tests; rust-checks beside our checks on 28 constants, 21 hidden-character files, 8 manifests and 3 test floors made to tell them apart, and on Cartouche; prove-checks on the toy gate again
Found: at a19c5fd rust-checks missed test files with no test that runs, source code named as an image, and constants holding a sentence; corrected there, and nothing ours finds is missed now. Two remarks left open there: one line a file for repeated NULs, and a [lints] table inside a multi-line string, which fools ours too. A floor of 0 is allowed there and refused here, by tools/check-structure

## 58aea6bfae79b937116867d6676911a94d2b89c7

From: none
Ran: the source of prove-checks and panic-sites, read; their tests; panic-sites beside our script on about 60 functions and on Cartouche; prove-checks beside ours on a toy gate with 17 planted bugs
Found: at 0287411 panic-sites dropped panics in std code that stayed out of line; corrected there. In prove-checks, a file git ignores outlived the plant that made it; corrected in a19c5fd
