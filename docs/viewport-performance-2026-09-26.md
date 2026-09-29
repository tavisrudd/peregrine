# Viewport rendering review (2026-09-26)

Frame detection in the pseudo-terminal scripts is superseded by `performance.org` under "Measurement and acceptance".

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

## Interactive scrolling profile

`bench_scroll.py` drives the real 120×44 TUI through a pseudo terminal. It
waits for the full background view, then measures each key or SGR wheel event
through the completed footer frame. Fold setup is excluded. The folded case
folds all 80 headings, checks that the first screen is a compact outline, and
cycles page and wheel movements so each event scrolls. The fixture has 4,841
source lines, 80 Rust source blocks (ten with 200 lines), and 80 wrapping
tables. No personal Org files were accessed.

The viewer now builds a complete frame in a reused byte buffer. It brackets
terminal output with synchronized-update escapes, which prevent intermediate
clear/repaint presentation in supporting terminals. While input is idle, it
highlights at most one offscreen row per event-loop iteration, preferring two
viewports in the last scroll direction and one quarter viewport behind. A
viewport move replaces the remaining prefetch plan. Input is polled before
every prefetch row, so no stale queued work runs ahead of a key or wheel event.
The current source-line highlighter still completes one line synchronously;
there is no mid-line cancellation.

Three sequential rounds of 70 events down and 70 up per method on the final
release binary gave these median-of-round statistics. Each p95 is computed
within a round and then medianed across rounds. Timings include terminal
output through the synchronized-update release. The script sends the next
event immediately after the prior frame, stressing the no-idle path.

| View | Input | Median frame | p95 frame | Max frame |
| --- | --- | ---: | ---: | ---: |
| Unfolded | arrows | 0.096 ms | 0.316 ms | 0.376 ms |
| Unfolded | page keys | 0.407 ms | 3.874 ms | 8.618 ms |
| Unfolded | wheel | 0.191 ms | 0.847 ms | 1.111 ms |
| Folded | arrows | 0.056 ms | 0.116 ms | 0.415 ms |
| Folded | page keys | 0.054 ms | 0.087 ms | 0.175 ms |
| Folded | wheel | 0.053 ms | 0.083 ms | 0.257 ms |

With 12 ms idle time between unfolded page events, the earlier 16-row
lookahead measured 3.987 ms p95; the final two-viewport lookahead measured
0.783 ms p95, with a 2.172 ms worst frame in three rounds. These two runs
used the same fixture and event sequence but were not interleaved, so CPU
state may contribute to the difference. Bursts still highlight newly exposed
lines on demand and do not wait for prefetch.

`perf stat` attached after setup and counted 140 scroll events per case. The
unfolded page run used 4.49 billion instructions and 1.03 billion cycles;
unfolded arrows used 154.5 million instructions and 37.5 million cycles;
unfolded wheel used 373.8 million instructions and 90.0 million cycles.
Folded runs used 46.8–50.0 million instructions and 10.3–11.4 million cycles.
The page run's `perf record` had 298 samples and no lost samples: 49.23% of
sampled cycles were in `fancy_regex::vm::run`, 14.33% in regex-automata
search, and 10.53% in Unicode word-character classification. Syntax
highlighting remains the dominant cost when a burst reveals fresh source
lines. Terminal emulator presentation was not measured by the pseudo terminal;
the synchronized-update benefit requires terminal support.

Reproduce with:

```sh
python3 bench_scroll.py --events 70 --rounds 3
python3 bench_scroll.py --state unfolded --method page \
  --events 70 --rounds 3 --interval-ms 12
python3 bench_scroll.py --events 70 --rounds 1 --perf stat
python3 bench_scroll.py --state unfolded --method page \
  --events 70 --rounds 1 --perf record
```

## Retained rows, scroll bursts, and SIGWINCH

The TUI now retains the previous screen rows. Each frame rewrites the header
and modeline without clearing them, and rewrites only body rows whose content
changed. It clears the unused remainder of a changed body row after painting
its new content. A whole-screen clear occurs only on the initial frame; resize
also repaints rows without a whole-screen clear. Rapid scroll input is grouped
to a roughly 60 fps presentation cadence after the first event. The first
event after 45 ms of quiet paints immediately. Resize events receive the same
immediate first response, then a 25 ms quiet-window debounce capped at 80 ms.

A resize first renders the current viewport and builds the complete resized
view in the background. Wheel scrolling keeps point inside the viewport. Fold
then immediate unfold restores point at the same screen offset; intervening
movement cancels this separate, one-step return point. Neither scrolling nor
this return point writes to a future mark ring.

`bench_bursts.py` uses the 4,841-line source-heavy fixture in a 120×44 pseudo
terminal. It sends 20 SIGWINCH-producing size changes at 2 ms intervals per
burst, a single immediate wheel event, 50 queued wheel events, and 100 wheel
events at 2 ms intervals. On the final build, two resize bursts produced two
and three complete frames with zero whole-screen clears. The first resize
frame arrived in 5.021 ms; another after cooldown arrived in 7.890 ms. The
50-event wheel burst produced one frame and zero clears. The 100-event paced
wheel sequence produced 12 frames over 218.101 ms (about 55 fps), also with
zero clears. First and post-cooldown wheel events took 0.699 and 0.621 ms.
The prior installed binary cleared the whole screen on each of 50 queued wheel
events, emitting 672,740 bytes; the retained-row build emitted 12,832 bytes
for that burst. These PTY measurements do not measure a terminal emulator's
actual presentation timing.

During ten sampled resize bursts, `perf record` collected about 1,000 samples
with no lost samples. The largest named cycle consumers were
`fancy_regex::vm::run` (15.16%), `realloc` (10.98%), libc `memcmp` (9.28%),
`CodeBlock::content` (7.78%), and `App::reflow` (4.38%). These costs mostly
remain in the background full-document resize; the viewport frame is bounded.

Reproduce with:

```sh
python3 bench_bursts.py --cycles 5
python3 bench_bursts.py --cycles 10 --perf record \
  --artifact target/bench/resize-record.data
```
