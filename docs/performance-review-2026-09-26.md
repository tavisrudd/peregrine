# Standalone review and performance record (2026-09-26)

## Scope and fixes

The standalone history begins at the `spikes/org-preview` subtree split
`86ffdd8`. Revision `211b161` contains the reviewed rendering changes, and
`77aa1c4` adds the CLI version flag. The
review used the exactness, retained-control, and measured-comparison practices
from the requested private contributor guidance; that document is not included
in this repository.

- Removed repeated scans of exclusion ranges during full rendering and link
  discovery. Sorted ranges now advance with the source position, and exclusion
  ranges merge in place.
- Reused parsed drawer IDs in the outline. `--tree` now builds the outline
  directly, without first rendering all body text and parsing it again.
- Made ID and heading zoom select the source subtree before Org rendering.
  Heading selection stops at the selected subtree's end. Directory ID lookup
  uses `rg` for candidates and verifies exact property values, including
  duplicate detection.
- Kept the previous tree-print behavior for `--search`; expanded tests for
  depth-qualified/orderless heading selection, source-block text, and duplicate
  IDs. All 65 Rust tests and strict Clippy pass.

## Retained-control comparison

Control: release binary compiled from `86ffdd8`, SHA-256
`eb2b78a442d37bb11395027c7df38cc9966b819137fc827e143902195f15d778`.
Candidate: release binary from `77aa1c4`, SHA-256
`27e5b8bacf192904c19b43043dc64288082a84ed6641d354111c7e0f422d3b9d`.
Compiler: `rustc 1.93.1 (01f6ddf75 2026-02-11)`.

`bench.py` generated a 5,000-heading Org document under ignored
`target/bench/`. It alternated control/candidate order for seven rounds per
case, asserted identical output SHA-256, and measured instruction, cycle,
branch, and cache counters with `perf stat`. Values below are medians. Reproduce
with:

```sh
python3 bench.py --candidate target/release/org-view \
  --control /path/to/retained/control-86ffdd8 \
  --headings 5000 --rounds 7 --perf --cache
```

| Case | Candidate ms | Control ms | Speedup | Candidate instructions | Control instructions |
|---|---:|---:|---:|---:|---:|
| Full plain render | 30.316 | 196.142 | 6.47× | 331,158,695 | 4,934,942,733 |
| ID zoom + print | 2.422 | 3.528 | 1.46× | 11,774,622 | 19,127,868 |
| Heading zoom + print | 3.518 | 5.608 | 1.59× | 19,951,281 | 38,173,314 |
| Tree outline | 40.219 | 463.704 | 11.53× | 409,281,846 | 11,128,322,558 |

| Case | Candidate cycles | Control cycles | Candidate branch misses | Control branch misses | Candidate cache misses | Control cache misses |
|---|---:|---:|---:|---:|---:|---:|
| Full plain render | 98,812,458 | 895,737,984 | 168,708 | 451,058 | 271,992 | 269,983 |
| ID zoom + print | 2,684,612 | 4,330,056 | 10,394 | 14,600 | 14,215 | 18,069 |
| Heading zoom + print | 4,800,111 | 9,085,640 | 19,356 | 22,170 | 19,012 | 21,397 |
| Tree outline | 112,552,482 | 2,220,419,057 | 151,922 | 1,189,686 | 362,953 | 1,447,927 |

Five full-render peak RSS samples via `/usr/bin/time -f %M` were 18,104,
18,480, 18,140, 18,380, and 18,552 KiB for the candidate, versus 17,912,
17,828, 17,944, 17,660, and 17,836 KiB for the control. Median candidate RSS
was 544 KiB (3.1%) higher; reducing it remains worthwhile. Full-render cache
misses were effectively flat despite the much lower instruction count.

The fixture is synthetic, so these figures establish a reproducible comparison
for the changed paths rather than a prediction for every real document or
terminal. Input/output parity was checked for each measured case. No personal
Org files were read for this review.
