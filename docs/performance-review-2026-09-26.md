# Standalone review and performance record (2026-09-26)

## Scope and fixes

The standalone history begins at the `spikes/org-preview` subtree split
`86ffdd8`. Revision `211b161` contains the reviewed rendering changes. The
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
Candidate: release binary from `211b161`, SHA-256
`973e0847e431dae295149b817239c89922c999c4fba7464c8b9de58fea0986a5`.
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
| Full plain render | 36.721 | 280.469 | 7.64× | 331,111,907 | 4,934,942,580 |
| ID zoom + print | 2.139 | 2.647 | 1.24× | 11,772,877 | 19,127,542 |
| Heading zoom + print | 2.776 | 4.520 | 1.63× | 19,951,185 | 38,173,516 |
| Tree outline | 34.912 | 478.978 | 13.72× | 409,149,968 | 11,128,322,475 |

| Case | Candidate cycles | Control cycles | Candidate branch misses | Control branch misses | Candidate cache misses | Control cache misses |
|---|---:|---:|---:|---:|---:|---:|
| Full plain render | 101,532,336 | 896,861,303 | 158,229 | 452,354 | 271,807 | 270,657 |
| ID zoom + print | 2,786,653 | 4,350,909 | 10,512 | 14,558 | 14,363 | 17,908 |
| Heading zoom + print | 5,220,138 | 9,122,760 | 19,493 | 21,991 | 19,332 | 21,260 |
| Tree outline | 110,590,849 | 2,177,163,919 | 137,440 | 1,210,457 | 357,536 | 1,447,815 |

Five full-render peak RSS samples via `/usr/bin/time -f %M` were 18,316,
18,344, 18,132, 18,728, and 18,860 KiB for the candidate, versus 18,132,
17,960, 18,028, 17,968, and 18,068 KiB for the control. Median candidate RSS
was 316 KiB (1.8%) higher; reducing it remains worthwhile. Full-render cache
misses were effectively flat despite the much lower instruction count.

The fixture is synthetic, so these figures establish a reproducible comparison
for the changed paths rather than a prediction for every real document or
terminal. Input/output parity was checked for each measured case. No personal
Org files were read for this review.
