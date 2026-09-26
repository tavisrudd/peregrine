# Viewport rendering review (2026-09-26)

## Design

The first interactive frame parses a bounded source prefix (8 KiB, ending at a
complete line). An initial deep ID or heading jump parses and renders only the
target subtree. A background stage prepares the rest of the document while
keyboard input takes priority over stage adoption. During a fold or drawer
toggle in a large document, a local viewport preview renders around the current
source line first. Recenter only changes the viewport origin. Source line offsets
are built once per stage and reused for those previews. The total line count is
unknown until the background stage finishes.

The render path now uses append-only, contiguous heading and table arenas.
Heading records hold offsets into one title string. Table groups hold ranges
into flat row-offset and width arrays. Table cell scanning is allocation-free;
one width scratch buffer is reused across groups. A source-line cursor and a
table-row cursor replace balanced-tree lookups in the per-line render loop.
The hot heading record has an asserted 48-byte size on this 64-bit target; table
groups have an asserted 24-byte size. These records contain no per-row pointers.

The Org parser still builds a full Rowan syntax tree for each source slice.
The background stage still parses and renders the entire document, including
offscreen tables, to support unrestricted navigation and search. Thus visible
work is bounded for first frame and fold preview, while total background work
is still proportional to the document. A future viewport-only model would need
a source/block index and lazy render cache to remove that remaining full pass.

## Measurement

`bench.py --mixed` generates a 1,000-heading document with a table and a Rust
source block under every heading. `bench_tui.py` measures the first complete
terminal frame at the start and for an ID at 90% depth, using a 120×44 pseudo
terminal. Both scripts alternate candidate/control order. The control is the
retained `86ffdd8` binary from the previous review. The seven-round CLI run
asserted identical SHA-256 output for each case; the nine-round TUI run checked
that the first frame contained the expected heading. Runs were sequential.

| Case | Candidate median | Control median | Ratio |
| --- | ---: | ---: | ---: |
| TUI first frame, start | 35.974 ms | 56.885 ms | 1.58× |
| TUI first frame, deep ID | 26.301 ms | 430.204 ms | 16.36× |
| Full plain render | 56.567 ms | 134.547 ms | 2.38× |
| ID zoom + print | 2.120 ms | 2.383 ms | 1.12× |
| Heading zoom + print | 2.498 ms | 2.998 ms | 1.20× |
| Tree outline | 18.781 ms | 444.233 ms | 23.65× |

For the full plain render, `perf stat` measured 347,289,784 instructions and
171,798,539 cycles for the candidate versus 2,061,792,439 instructions and
464,998,121 cycles for the control. Cache references were 5,249,534 versus
64,111,582; cache misses were 355,129 versus 413,934. A separate `perf record`
sampled 837 cycles events over 20 full renders, with no lost samples. Its
largest symbols were libc `memcmp` (43.38%), `render_view` (7.76%), libc
`memmove` (4.97%), and libc allocation (4.01%). The unwind data did not
reliably attribute libc `memcmp` to a caller, so this is a target for deeper
profiling rather than proof of a specific parser call site. Rowan traversal and
allocation also appeared in sampled stacks.

After the main benchmark, a pseudo terminal smoke check at the 90% heading
measured fold, unfold, and refold frames at 5.892, 5.018, and 4.643 ms in one
run. This check caught a dropped unfold key while a background stage was active;
preview mode now handles repeated fold and drawer toggles locally and starts a
new background stage for the latest state. The values are single-run checks,
not medians.

Reproduce with:

```sh
python3 bench.py --candidate target/release/org-view \
  --control /path/to/control-86ffdd8 --headings 1000 --mixed \
  --rounds 7 --perf --cache
python3 bench_tui.py --candidate target/release/org-view \
  --control /path/to/control-86ffdd8 --headings 1000 --rounds 9
perf record --call-graph dwarf -F 997 -o target/bench/profile.data -- \
  target/release/org-view --width 120 --bench 20 target/bench/generated-mixed.org
```

These synthetic results measure the changed paths, not every real document or
terminal. No personal Org files were read.

## Lazy source syntax highlighting

The background TUI render now records source-block row and byte ranges while
laying out their plain text. It does not create a syntax highlighter for those
blocks. When a block enters the viewport, a per-block cache advances its
highlighter only through the source lines needed for the displayed rows. Fold
previews use the same cache. A compact source-block range index lets a preview
that starts deep inside a long block include its opening marker and syntax
context. CLI printing still highlights every rendered source block, preserving
its output.

`source_heavy_fixture()` generates 80 Rust source blocks, ten with 200 body
lines, and a wrapping table under every heading. The generated test document
is `target/bench/source-heavy.org` (4,841 lines, 470,626 bytes). Against the
pre-change `a563040` release binary, nine alternating pseudo-terminal rounds
at 120×44 gave these medians:

| Case | Lazy candidate | Previous binary |
| --- | ---: | ---: |
| First frame, start | 44.198 ms | 50.863 ms |
| First frame, 90%-depth ID | 44.722 ms | 68.414 ms |
| Background ready, start | 96.140 ms | 1,016.652 ms |
| Background ready, 90%-depth ID | 76.318 ms | 907.938 ms |

`perf stat` over ten background-ready TUI runs, including Python harness
overhead, counted 7.24 billion instructions and 2.23 billion cycles for the
candidate versus 170.18 billion instructions and 44.52 billion cycles for the
previous binary. A sampled `perf record` run of the candidate had no lost
samples; its largest named users of cycles included allocation, regex matching
and compilation in visible syntax highlighting, `CodeBlock::content`, and
`App::reflow`. A single pseudo-terminal check near a 200-line block measured
fold and unfold frames at 2.316 and 3.874 ms. These are single-run interaction
checks, not medians. A three-round CLI comparison asserted identical output
hashes for full plain rendering, ID zoom, heading zoom, and tree outline.
The full colored `--print` output also matched byte for byte.

Reproduce with:

```sh
python3 bench_tui.py --source-heavy --ready \
  --candidate target/release/org-view --control /path/to/pre-lazy-src --rounds 9
python3 bench_tui.py --source-heavy \
  --candidate target/release/org-view --control /path/to/pre-lazy-src --rounds 9
python3 bench.py --source-heavy \
  --candidate target/release/org-view --control /path/to/pre-lazy-src --rounds 3
```

A jump into the middle of one very large source block still advances the
highlighter through earlier lines of that block to recover syntax state.
Checkpoints within blocks would make such jumps independent of block length.
