# Diagnostics, runtime limits, and performance internals

Reference for runtime subprocess capture limits, the repaint damage overlay,
background threads and hardware wait hints, `*interaction-stats*`, and on-disk
diagnostic logs.

## Subprocess capture limits

Captured stdout is limited to 256 MiB for Git file/commit reads and delta,
64 MiB for project/ID path lists and link repair, and 1 MiB for file-info Git
summaries and LSP status. Exceeding a capture limit fails the operation with
the stream name and byte budget. Streaming searches retain their existing
consumer limits. Diagnostic stderr keeps its first 16 KiB by default, followed
by `[stderr truncated after 16384 bytes]` when necessary; callers with their own
budgets keep those limits. Truncated stderr does not change the command's exit
status.

## Repaint damage

`M-x toggle-damage-overlay` cycles **off**, **differ** and **compositor**.
Differ marks cells actually written to the terminal; compositor marks cells
staged for comparison, including paints whose contents did not change.
Damaged cells receive a faint red tint once, then restore once after about
300 ms. There are no intermediate fade updates. Full repaints (including
resize and palette changes), or damage larger than a quarter of the screen,
briefly tint only the bottom modeline as the full-repaint indicator.
Adjacent cells share cursor and style output. Diagnostic writes are bounded
and skipped under terminal backpressure or after a flush slower than 8 ms.
Later damage to a cell restarts its restore deadline. Turning the overlay off restores
all tinted cells immediately. Its own tint and fade writes never enter the
frame's damage or retained image.

The overlay is off by default and schedules no idle work while disabled.
Once the last tint fades, its timer stops. The `damage-repaint` and
`damage-rest` faces customize the tint and the underlay used when the terminal's
default background is unknown; light themes should set `damage-rest` to their
background. Explicit cell backgrounds are blended in place. Indexed colors
use the conventional xterm palette. A `damage-shift` face is reserved for
terminal scroll reuse; shifted-region reporting will arrive with that feature.

## Background threads

Native sessions use a dedicated terminal input listener with a fixed byte ring.
Raw reads pass once from that listener to the UI, which decodes keys, mouse, paste
and cursor replies and runs commands and presentation. `PERE_UI_ACTIVE_WAIT=off` disables the whole
path at launch: no input listener starts, and the UI reads the terminal directly.
Interaction timing in both modes starts at the physical read that first receives
the event's bytes. An event split across reads keeps its first read time; Alt
lookahead uses the completing read time and the ten-millisecond raw-clock window.
Paste payloads may allocate; ordinary decoding uses fixed workspace.

The default is `on`. On supported AMD x86-64 hardware, the UI uses unpinned
MONITORX and MWAITX for three seconds after
keyboard, mouse or paste activity, then blocks in the kernel. Each hardware
slice is at most 250 microseconds. The listener adds no CPU placement or core
reservation. Unsupported hardware uses the kernel wait.

On Apple Silicon macOS the hardware wait is `WFE` (or `WFET` on cores that
have it) after keyboard, mouse or paste activity, outside Low Power Mode: for
one second on mains power and 500 milliseconds on battery, because it keeps the
performance cores at their top clock while it waits. `pmset` reads the power
source and Low Power Mode once, in the background, at startup; until it
answers, and in Low Power Mode, the kernel wait is used. A later change of
power source or Low Power Mode takes effect at the next launch. `PERE_UI_WAIT_HINT` has no meaning there beyond an invalid
value disabling the hardware wait. Startup records the
selected input wait in `*log*`; each interaction records the actual wait path.
Opening more buffers, statistics or split windows preserves hardware waiting.
Every UI result publication notifies the same doorbell; idle waits do not scan
buffer owners.
Browser sessions keep their direct terminal reader. Non-interactive print, peek
and query output start no listener, detect no hardware wait and apply no UI
placement.

`PERE_UI_WAIT_HINT` selects the requested MWAITX EAX encoding separately from
the whole-feature switch: `0x00` (default) requests C1, and `0xf0` requests C0.
Other unsigned 32-bit values are experimental and have no verified power-state
mapping here. Hexadecimal values use the `0x` prefix; decimal values also work.
An invalid value disables hardware waiting while retaining the listener and
kernel wait. Both settings are captured once at startup and cannot change
during a session.

On Linux hosts with at least four usable physical cores and a known split,
the UI runs on the fast class and the interaction collector on the slower
class, within the inherited CPU mask. Complete CPU capacity facts take
precedence; otherwise a unique largest gap in maximum frequencies chooses
the split. This heuristic does not prove hardware core type. Missing facts,
tied gaps or inconsistent sibling classes leave placement unchanged. The
listener inherits its allowed mask; hardware waiting
adds no affinity change. `PERE_UI_AFFINITY=off` disables the existing automatic UI
and collector masks independently of active waiting. Unknown or uniform
topologies leave those masks unchanged and can still use supported MWAITX.
Placement is planned and applied on a background thread just after start-up,
so the first frame never waits for it. Applied UI and collector masks appear
in `*log*`; placement failures log a warning.

Background work runs on a few reused threads, which take the name of the job
they run (`pere-…`) in `top -H` and in panic reports. These pool threads retain
their original CPU placement independently of the UI mask.
`PERE_WORKER_AFFINITY=pool` confines them to the slower class (on a uniform
host, to every usable core but the first), within inherited and current masks. It is a measurement switch: on the hosts
measured so far it made frames slower.

## Interaction statistics

`g i` or `M-x interaction-stats` captures the current process's statistics in
`*interaction-stats*`. If a window in the current frame already shows it,
`g i` selects that window and refreshes its snapshot instead of opening another
copy. Otherwise it opens in the current window. Charts use the selected window's
width. The snapshot stays frozen while you inspect its compact summary, latency
distributions and event-colored timeline.
The aggregate table and distribution appear first, followed by the timeline.
**Latency breakdowns** holds event-type and command distributions below them.
Distribution axes are log-scaled from 10 µs; faster results are counted in the
first column.
Use `g i` to capture again or rebuild the chart for a changed window width.
`C-l` uses the global recenter command: center the current line, then place it
at the top and bottom on consecutive presses.
Autonomous animation ticks and fades, and commands named `core/interaction-stats`
or `core/interaction-stats-*`, are excluded from all interaction statistics. The interaction that triggers
an animation keeps its normal response latency; functional timer events remain
included. Cancelled, coalesced, unchanged and dropped events
remain separate from presented results; telemetry loss is separate from dropped
input.

Changed preview requests have an **Asynchronous previews** category. Timing
runs from the accepted target request to the successful flush showing that
exact target, including cached revisits. Repeating the selected target adds
no sample. Host rows can become usable while their preview is still loading.
Their initiating command and host frame/window appear in details and dumps;
unavailable cause stays explicit. Preview samples are excluded from All
interactions, command distributions and rolling percentiles. Cancelled and
failed previews remain outside the successful-preview distribution.

Timeline colors identify event types: startup, keys, mouse, wheel, resize,
focus, paste, timers, file changes, socket activity and asynchronous previews. The legend shows
observed types. A Braille cell uses its most frequent type; tied leaders use
Mixed. Height indicates latency on a logarithmic scale from 10 µs to 50 ms;
values outside that range stay on the nearest edge. Exact timings remain in
the statistics and exports. The horizontal axis is the sequence of presented
results, oldest first: coalesced, cancelled, unchanged and failed records take
no position, so every column holds at least one plotted event. Fewer results
than columns get one column each and a narrower plot. The label below the axis
counts the plotted results and names the record ordinals of the first and last. Green background shades show rolling p50, p75
and p95 bands. The cyan `120fps` reference marks 8.333 ms; the teal `60fps`
reference marks 16.67 ms. Each colors its label, y-axis segment and dotted
line, with matching entries in the legend.

Distributions show aggregate, event-type and named-command results, with
logarithmic latency and count axes, percentile markers, and the same `120fps`
and `60fps` references. A pink `30fps` guide appears when that interval falls
within the plotted range.

Summary rows and charts use the same retained presented results. The table separates event origins from
UI commands; both are partitions of the same event records. Worker publications
use their proven initiating UI command when available, while retaining Worker as
the technical origin. Counts are event records, including associated asynchronous
publications, rather than counts of command invocations. Missing attribution is
explicit; generic correlation links do not establish command ownership.
All command groups appear in the summary;
charts show the twelve slowest by p99, with remaining commands combined as Other.
The compact table uses bright labels and counts, grey unit suffixes, and
indentation with greyscale shades for aggregate, event-type and command rows.
Microsecond units use a lighter grey than millisecond units throughout the
charts, prose and detail tables. Duration numbers
use a green gradient below 8 ms, bright for fast microsecond
results and progressively darker toward 8 ms. From 8 to 33 ms, they shift from
orange toward dark red; 33 ms and above stay dark red. The 32-step palette uses
exact recorded timings before display rounding.
Distribution bars are consistently grey; event-type colors appear only in the
timeline. Command identity stays with each retained sample even after detailed spans expire.
Printable typing in overlay pickers, directory search and native searches is
recorded as `core/minibuffer-self-insert`, with the active input owner retained.
Legacy inputs without a named command identify their actual handler when that
evidence is available; inputs without a retained command or handler remain Unknown.
Independent File, Timer, Focus and Resize events use `No UI command` categories;
worker publications without a proven initiating command use `Unattributed worker`. Narrow summaries use command IDs whose
full names are listed under Details. The timeline reports how many retained
presented results exceed its 50 ms ceiling. Customize the `stats-*` faces to change the palette.

The summary names the viewer's process ID, for looking the process up with
`ps`, `top -H -p` or Activity Monitor; the dump carries it as `process_id`.

Resident memory appears beside latency. The summary gives the latest sample
with its age when the snapshot was built, and the minimum and maximum of
retained samples. A magenta resident-memory plot sits directly below the
latency timeline, on the same columns. Presented events that first receive a
distinct sample get one dot below their latency dot; cached copies on later
events add no dots. The plot's left gutter labels its lowest and highest
sample. Clicking a memory dot, or resting point on it, inspects every event
in that timeline column. Event details give the cached sample and its age
for that record; the dump gives `memory_kib`, `memory_age_ms` and
`memory_sample_fresh`.
The detail rows “Terminal rows written” and
“Kept body rows” describe the last successful frame, exported as `rows_written`
and `kept_body_rows`. By default, the collector samples process resident size
(`/proc/self/statm` on Linux, `proc_pidinfo` on macOS) at most every 500 ms
while busy. Records reuse the latest sample, and details label its age when
the collector processed the record. Failed refreshes keep the older sample
with its increasing age. `PERE_INTERACTION_USAGE=full` restores
per-interaction reads. Collection can trail the frame, so the plot shows a
trend rather than one event's cost. Resident memory also counts
freed heap the allocator keeps, so it is not live allocation.

In the browser demo the same collector samples **Wasm linear memory** using the
guest’s WebAssembly page count. This is the capacity of that guest and its
threads, rather than process RSS or live heap allocation. It excludes Wasmer’s
runtime, browser DOM, and other guest processes. Linear memory grows in 64 KiB
pages and does not shrink when the guest frees allocations. The summary, plot,
record details and idle strip name this metric explicitly. Diagnostic JSON uses
schema version 2: `memory.metric` identifies `resident_set` or
`wasm_linear_memory`, and `memory.source` and `memory.source_scope` describe it.

Idle memory sampling catches growth between interactions, such as background
parsing. It is off by default. The **[Start memory sampling]** button under
Recent events, `m` in the statistics buffer or
`M-x interaction-stats-memory-sampling-start` turns it on; the
**[Stop memory sampling]** button, `M` or
`M-x interaction-stats-memory-sampling-stop` turns it off. Only the button that
applies is shown, and clicking it or pressing `RET` on it refreshes the
statistics. While it is on, the collector samples about every 500 ms when it
has no records to process; it already wakes at that rate to check for
cancellation, so sampling adds no wakeups, and with it off nothing changes.
Idle samples are never interaction records: they take no record number and do
not change latency statistics, percentiles or timeline columns. The last 30
minutes of them appear in an **Idle resident memory** strip (or **Idle Wasm linear
memory** in the browser) below the memory plot,
on a wall-time axis with its own scale, and in the dump under
`memory.idle_samples`.

Command aggregates identify the command actually executed after menu acceptance.
Details retain the triggering menu command separately. Shared menu handlers that
execute directly are distinguished by their implementation mode.

On desktop frames (more than 60 columns), moving point onto a timeline glyph or
histogram bar automatically shows its frozen contributors in the lower preview
and updates it as point moves between chart targets. Click activation and `RET`
(`M-x inspect-action`) work at every width.
A single contributor opens its event details directly, without a redundant back
link. Aggregates list exact retained events slowest first; click an event to
inspect it and the back row to return. Selection highlights every timeline cell
and histogram bin containing any of those exact events. Choosing an individual
event narrows the highlights; closing the details or refreshing clears them.
Selected histogram bars use a yellow foreground; other bars remain grey.
Timeline selections retain their event colors with a background highlight.
Selectable detail rows use the link face and shared hover highlight; chart
glyphs retain their event colors.
The pane uses the shared preview controls and wheel scrolling at desktop and
phone widths, with no internal modeline or blank gap below its border. Its height
is four rows less than half the contents area, with a four-row minimum. Click
elsewhere in the main body, press `C-g`, or run
`M-x close-preview` to close it. Another chart action replaces its contents;
clicks inside the lower pane use its ordinary controls. Moving across blank gaps
keeps the last details visible. Closing the pane leaves it closed until point
moves to another chart target or you explicitly activate one. Refreshing the statistics
replaces its frozen facts and closes the old inspection. Empty chart cells,
axes and padding do not select a neighboring event. Expired trace records leave
the retained event identity visible while unavailable evidence is marked missing.

At the bottom, **Slowest interaction spans** shows the longest retained phase
and worker spans, followed by details for slow recent interactions. It includes
command or task names, timer reasons, event IDs, phase timing and milestones.
Resource evidence shows the latest retained owner path at dispatch, requested buffer destination,
and validated adopted destination
when their initiating context is available. These are separate event snapshots,
not an atomic part of the command name. A buffer whose mode names it, such as
`*interaction-stats*` or `*log*`, shows that name instead of its path. Long paths retain a marked 64-byte
suffix and their original length; absent evidence stays unavailable.
Requested destinations describe intent even when loading fails or is cancelled;
they do not imply that the buffer was displayed.
Coalesced burst followers can retain a command name without a resource snapshot.
Resource evidence has no timestamp and does not imply a timed phase.
Detailed ranking uses events with retained bounds and phase evidence; a summary
counts older results whose traces have expired and shows their slowest latency.
Durations are elapsed wall time; shared frame phases and worker spans can overlap.
Worker admission waits and incomplete retained coverage are shown explicitly.
When the phase spans cover the whole event, a phase it never entered, such as
Frame pacing without a pacing wait, reads `not entered` rather than unknown.
`UI thread usage` distinguishes `Not captured (default)`, `Full` and
`Unavailable`. Default interactions keep wall time and core observations
without CPU-clock or switch-count system calls. Set `PERE_INTERACTION_USAGE=full`
before startup for full capture, including per-interaction resident memory.
The setting is read once at startup, never while handling events.

On Linux, full capture gives `UI thread on CPU` from admission to completion
and `UI thread off CPU` for the remaining wall time, with involuntary
(preempted) and voluntary (blocked) context switches. A slow phase with little
CPU time was waiting rather than working. Uncaptured CPU and switch deltas
are null in the dump. `UI thread core` retains the observed end CPU and the
admission CPU when it moved, including maximum frequency where known. The dump carries the same fields and typed capture status in
`ui_thread_usage` records.
Key contributor rows start with the interaction ordinal, Emacs-style key
sequence and owning major mode, for example `#309 · C-x C-f · core/rust-mode`.
Event details begin with a compact input and dispatch summary, resource location
and phase timings. Trace identifiers, presentation counters and raw decoder fields
follow under **Trace details**. Key events show the full binding sequence, owning
major mode and winning keymap. Binding sequences retain up to eight chords;
missing or truncated evidence is marked explicitly. Prefixes, undefined sequences,
unbound keys and legacy handlers are identified when their disposition was retained.
Non-key events omit key-specific fields.

Mouse events show the gesture, modifiers and terminal position separately from the
accepted target: window, region and producer-proved source byte or action when
available. Validated link and directory targets retain their own resource snapshot.
A preview without source correspondence identifies only its region. Keys and mouse
evidence are retained in memory and included in an explicit dump; paste contents
are excluded.

Directory result publications distinguish initial content, later updated content
and the selected preview. Details show the cause, elapsed time from the retained
event start, and successful frame/transaction identity. An async result may be
published after its initiating command completes; it does not extend that
command's measured latency or count as an additional input.

Presentation evidence includes changed versus unchanged attempts, written rows
and damage/cursor payload bytes, with frame and transaction IDs for correlation.
The byte count excludes synchronized-update and other envelope controls.

Startup is one interaction from the beginning of `main` until the requested
file and jump point are usable, styled and flushed. Its details retain the
requested target, destination and mode. Placeholder feedback does not finish it;
detached full parsing and any corrective repaint do not extend it or add another
interaction. This in-process clock excludes process creation and loader time;
external launch measurements include those separately. Startup appears in grey in
the table and timeline. It has its own timing distribution and is excluded from
All interactions percentiles, the aggregate histogram and rolling timeline
percentile bands.

Terminal-event timing starts at the physical read that first receives the event's
bytes in both launch modes. Other events start when the application observes them.
Completed-result latency ends at the successful frame flush
after foreground task and render preparation are ready. It does not measure a
hardware keypress, physical screen paint or when an SSH client displays the
bytes. First visible response is also captured, including provisional feedback,
but its latency series is not displayed by default. Capture covers terminal
input, focus, timers, file changes and socket activity, with correlated worker
phase spans and milestones. Worker result delivery is a notification for its
initiating event, rather than a new interaction.

Event details and slow-performance records in `*log*` show the wait before
admission, its observed end, UI core and placement, and named work masks:
pending at admission, armed by the event, and collected in its pass. Listener
mode also splits Queue across terminal read, ring publication, the shared
doorbell, UI wake and admission. Missing or unmatched boundaries are marked
unavailable. These diagnostics do not claim a hardware MWAITX exit reason.

Statistics stay in memory until you explicitly run `M-x interaction-stats-dump`;
the statistics buffer binds no key to it (`d` there toggles drawers, as in Org mode). The dump contains current process data,
including retained correlated spans, sample-owned event context and both latency
observations. Event context shares the recent-sample lifetime; raw detailed spans
have a separate ring. Context slots and lookup storage are preallocated and
reused when the ring wraps. A worker
writes a new `interaction-stats-PID-SERIAL.json` in `$XDG_STATE_HOME/peregrine`
or `~/.local/state/peregrine`; existing files are never replaced. Export uses
OpenTelemetry-style trace, span, event, link and status semantics inside a
custom JSON report, rather than an OTLP wire payload or an OpenTelemetry SDK.

Set memory bounds at startup in `config.toml`:

```toml
[telemetry]
capture-capacity = 256
queued-batches = 64
span-capacity = 8192
recent-capacity = 4096
```

`capture-capacity` accepts 32–256 records per thread-local batch;
`queued-batches` accepts 1–1024 batches; `span-capacity` accepts 256–262144
retained trace records; `recent-capacity` accepts 64–65536 recent outcome
samples. Invalid values report a warning and retain that setting's default.
Old trace records and recent samples are evicted at their bounds; lifetime
histogram counts remain. Each recent sample keeps its own UI phase spans (Queue
through Write), so its phase table outlives the trace ring; worker tasks,
milestones and presentation counters expire with the ring, and event details
say so. Full capture or transport buffers count lost records
instead of waiting for the collector. Snapshot preparation includes a bounded
accepted batch prefix; concurrent publications can fall on either side.
Reducing `capture-capacity` does not shrink the fixed per-thread batch storage.


## The log on disk

`*log*` is gone when the viewer quits. To keep its errors and performance
reports, create `config.toml` in the configuration directory (beside
`faces.toml`: `$XDG_CONFIG_HOME/peregrine` or `~/.config/peregrine`) with

```toml
[log]
enabled = true
```

The setting is off by default and nothing is written while it is off. When on,
each `ERROR` and `PERF` entry (a frame or start over budget, a file drawn by the
reference renderer, a failed link opener, any error message) is appended as one
JSON record per line to `peregrine.jsonl` in `$XDG_STATE_HOME/peregrine` or
`~/.local/state/peregrine`, created on the first record. The file is moved to
`peregrine.jsonl.1`, replacing the older one, when it would pass 4 MiB. Viewers
share these files and coordinate appends and rotations using the sidecars
`peregrine.jsonl.lock` and `peregrine.jsonl.append.lock`. A busy peer can delay
rotation, letting either file reach at most 8 MiB; a later write retries rotation
and replaces the older file whole. At that hard bound records wait in the bounded
queue. A background thread writes, so no frame waits on the disk; a full queue
drops records and the next record written says how many. Non-regular log
files and records larger than 8 MiB are rejected. A write failure is reported once in `*log*` and the log
then stays off for the session. At quit, the writer has 250 ms to drain; if it
does not finish, stderr reports the count of records with unknown outcome. An
unreported write failure is also reported there after terminal restoration.

Rejected cursor movement and link-copy commands record an `ERROR` with the
qualified command, rejection reason, resource and mode, window/buffer identity,
point and viewport, accepted/current projection comparison and pending replay
state. The same details appear in `*log*`. Repeated rejected commands retain
separate records even when their short echo message is identical.

A record has these fields:

| Field      | Content                                                                    |
|------------|----------------------------------------------------------------------------|
| `time`     | RFC 3339 with milliseconds and the UTC offset                              |
| `pid`      | the viewer's process ID                                                    |
| `kind`     | `frame_over_budget`, `startup_over_budget`, `render_fallback`, `link_failed`, `interaction_rejected`, `error` or `dropped` |
| `level`    | `PERF` or `ERROR`                                                          |
| `build`    | `rev` (short git hash), `dirty`, `profile` and `version` of the executable |
| `file`     | the file on screen, or the file the record is about                        |
| `mode`     | the major mode of the buffer on screen                                     |
| `terminal` | `width` and `height`                                                       |
| `figures`  | the measurements: a frame's `total_us`, `budget_us`, `phases_us`, `rows_written`, `bytes_written`; a fallback's `construct` and `line` |
| `message`  | the entry's one-line summary, as `*log*` shows it                          |

```json
{"time":"2026-09-30T13:01:02.123+10:00","pid":4242,"kind":"frame_over_budget","level":"PERF","build":{"rev":"97cf687a1b2c","dirty":false,"profile":"release","version":"0.1.0"},"file":"/n/a.org","mode":"core/org-mode","terminal":{"width":100,"height":30},"figures":{"trigger":"key j","budget_us":8000,"total_us":21000,"phases_us":{"input":0,"update":0,"code_hold":0,"canvas":15000,"present":6000,"paced":0},"view":"core/org-mode","rows_written":30,"bytes_written":4096,"held":null},"message":"21.0 ms over 8.0 ms: key j in core/org-mode a.org"}
```

`pere --version` shows the same identity after the package version, for
example `pere 0.1.0 (97cf687a1b2c)`, with `, dirty` when the tree had
uncommitted changes. Release builds (and the other release-based profiles)
take the revision from git when built in a checkout, or from the `PERE_BUILD_REV`
and `PERE_BUILD_DIRTY` (`1` or `0`) environment variables when set. A release
build with neither (the Nix package's binary) reads the revision at startup from
`share/peregrine/build-identity` beside its `bin/` directory (`REV` or `REV
dirty`), which the Nix package installs, and reports `unknown` without it. Dev and test builds report the revision `dev` with
profile `debug`, whatever those variables hold, so a commit does not rebuild
them.

