# pere-render

This crate is the first implementation slice of [ADR 0001](../../docs/adr-0001-render-system.org). It is pure Rust: no parsing, terminal I/O, global state, or callbacks during cell painting.

Implemented now:

- `PaintPlan` validates a bounded, prepared window segment, its face IDs, and its overlay streams. Layers apply in slice order, so a later layer wins a channel it shares with an earlier one.
- `Face` defines the attribute bits (`BOLD`, `DIM`, `ITALIC`, `UNDERLINE`, `REVERSE`, `STRIKE`, `OVERLINE`) that every terminal writer maps the same way, and `Face::DEFAULT_COLOR`, the terminal's own default colour, which `ThemePalette` accepts in any face.
- `PaintScratch` owns reusable output cells and layer cursors. `paint` never grows them.
- Painting seeks to the requested range, combines overlays at span boundaries, and writes cells sequentially. A search background preserves a syntax foreground.
- `NameCatalog` assigns stable IDs for named faces and color roles; a `ThemePalette` resolves them for one theme generation. Painting reads compact face/color IDs and never looks up names.
- `WindowSurface` and `FrameComposer` model retained cells, bounded dirty rectangles, changed-cell runs in row-major order, and a front image that advances only after a successful write. Blits and fills clip to the frame. `stage_rows` stages only the painted rows of a persistent surface; diff and commit visit those row spans. Full frames stage and diff every row. The buffer-swapping `stage_frame` API currently has only composer-test callers. A whole-frame commit swaps front and back; ordinary blits and fills restore the staged image before a later partial write. When the dirty set is full, a new rectangle merges with the one whose union grows least instead of failing.
- Wide glyphs are a `StyledCell::WIDE_LEAD` cell followed by a `StyledCell::WIDE_CONTINUATION` cell. When a blit or fill cuts one half of a wide glyph, the composer marks the other half `StyledCell::ERASED` (a space in that cell's style), as a terminal blanks it. Diff runs always hold whole glyphs; writers print each lead and skip its continuation. The crate reserves the flag bits in `StyledCell::RESERVED_FLAGS`; callers may use the others.

The TUI draws Org, Markdown and source text, header, modeline, echo area, pickers, help and panels into one persistent frame canvas (`src/tui/canvas.rs`), a `WindowSurface` of `StyledCell` records whose `glyph` holds a character, or an offset into the canvas cluster arena for a base character with zero-width followers. The canvas decodes styled text into cells as it is written and applies row effects as in-place patches. Frames that retain their body repaint only the rows selected by the existing body paint record. `ScreenPresenter` uses `FrameComposer::stage_rows` to copy only painted rows into the staged image, diff those spans, encode changed runs and commit those rows only after a successful write. `PaintPlan` and `ThemePalette` have no live caller yet: the canvas resolves arbitrary truecolour from styled text into its own compact colour IDs.

| Existing path | Migration state |
|---|---|
| `ScreenPresenter` terminal writes | Cell diff through `FrameComposer` for painted rows (`src/tui/presenter.rs`). |
| `SourceView` rows | Canvas cells: typed syntax runs for printable ASCII rows, bat's styled rows decoded for the rest. |
| `App` rows and UI labels | Canvas cells decoded from the renderer's styled rows and from labels built with `crates/pere-core/src/faces.rs`. Typed runs from the renderer are future work. |
| Search, selection, link hover, and target pulse | Canvas patches for every row, one path for both views. |
| Window splits, named faces and theme switch | Modeled by core types; not connected to the live TUI. Frame composition is live for the one window. |

Follow-on slices should move one shared presentation feature at a time, with output parity and the performance gates in the ADR. In particular, add source/display hit maps and a single search/pulse style path before removing either viewer's existing renderer.

Overlay spans here use display-cell offsets relative to one prepared segment. Each layer is non-overlapping internally; layers may overlap each other. The caller clips/searches large document-wide match sets before constructing a plan. The current paint function owns only the final cell style merge; projection, layout, and terminal diff belong to later slices.

Each cell's `arena` is a generational handle and `glyph` is an offset into that arena. A future terminal adapter will resolve it through a stable arena registry, caching the current arena while writing runs. Source hit spans remain in the window's separate source/display map rather than adding another pointer or field to every final cell.

The synthetic hot-paint harness is `cargo bench -p pere-render --bench paint`. It discards one warm-up sample, then reports the median, minimum and maximum of `PERE_PAINT_SAMPLES` (default 7) samples of `PERE_PAINT_ITERS` paints each. It paints a 120×40 dirty region near the end of a 100,000-cell segment with 5,000 search spans and three overlay layers. It excludes parsing, layout, terminal encoding, writes, and input latency, so it is a component cost measurement only.

On 2026-09-28, the release bench on this host measured 9.430 µs/paint for 2,000 iterations. A `perf record -g` run with 100,000 iterations measured 6.417 µs/paint and placed 99.98% of its 135 samples in `PaintPlan::paint`, as expected for a paint-only harness. A separate `perf stat` run counted 58.7M cycles, 404.0M instructions, and 4.44M L1 data-load misses for 9.6M painted cells; its hardware counters were multiplexed at roughly 83%, so treat ratios as diagnostic, not a performance gate. The 12-byte base cell plus 16-byte output cell stream about 28 bytes per cell. These numbers do not include the terminal or demonstrate the 8 ms input-to-frame target.
