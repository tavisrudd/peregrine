# Browser demo

The demo compiles the existing peregrine executable to WASIX and runs that Wasm
module directly in the browser engine. xterm.js provides the terminal. The
Wasmer SDK supplies threads, files, and subprocesses; ripgrep is another Wasm
executable in the same sandbox. There is no emulated CPU or Linux kernel.

Build on x86_64 Linux with the repository's native Rust toolchain, Python 3.12+
(or 3.11 with tarfile extraction filters), Node.js/npm, patch, and choom:

```sh
python3 browser-demo/build.py
python3 browser-demo/prepare.py --viewer ~/.cache/peregrine/browser-demo/dist/peregrine.wasm
python3 browser-demo/serve.py
```

Open http://127.0.0.1:8080 and select **Start peregrine**. The first run downloads
the pinned browser runtime and ripgrep package. The server supplies COOP and COEP
headers required by shared Wasm memory. A hosted version needs HTTPS and the same
headers. The sandbox disables guest networking after package acquisition.

The cross compiler, C toolchain, runtime, terminal libraries, and dependency
patches are pinned. Builds and generated web assets stay under
`~/.cache/peregrine/browser-demo`; `--cache` and `--output` select other directories
outside the checkout. The build does not change the native Rust toolchain,
Cargo dependency cache, or native dependency overrides. The browser has a private
filesystem seeded with the welcome examples and the checkout’s tracked regular
UTF-8 files under `src/`, `notes/`, and `docs/`, plus `AGENTS.md`, `README.md`
and `performance.org`, preserving their directory structure. The root marker and
reference docs let repository-relative `file-rev:` links use their current files;
Git history is needed only when the current target is missing.
Symlink aliases are omitted. Run `prepare.py` again to refresh this snapshot;
reloading discards changes made inside the sandbox. The demo also installs
`config.toml`, `faces.toml` and `faces.state.toml` from `browser-demo/config/`
into `/workspace/home/.config/peregrine/`. These are a snapshot of the user's
configuration, including the custom face themes; `M-x load-theme` selects them.

Try folds with Tab, text search with `/`, file browsing with `x f`, and the
Org/Markdown/source links in the welcome document. `?` opens the ordinary help.
Desktop and narrow layouts use the same viewer code and commands as native.

The terminal bundles checksum-pinned FiraCode Nerd Font Retina and SemiBold faces
from Nerd Fonts v3.4.0, with their license. It waits for both before sizing.
Programming ligatures, OpenType variants, ANSI colors, selection background and
the steady red block cursor match the user’s Kitty configuration in **Dark** mode.
The header's **Terminal** selector switches the terminal palette and page between
**Dark** and **Light**, retaining the choice across reloads. It preserves the
running viewer and its contents. Viewer face themes are selected separately with
`M-x load-theme`. Control-click
opens a link in another peregrine window. On macOS, Option is Meta: Option-t,
Option-r, Option-x and other Option-letter combinations reach peregrine using
the physical letter rather than the macOS composed character. Alt-z opens the shared directory menu
with seeded sample directories. This demo uses a synthetic text index read by
packaged ripgrep, not a native zoxide database; updates and native frecency ranking
are unavailable.

This is a browsing and search environment. External editors, terminal handoff,
controller sockets, Git, and desktop URL openers are unavailable and
report errors through the ordinary command UI. Subprocess execution uses packaged ripgrep, including the synthetic directory
index query; preprocessing, archive helper execution, persistent services, and
process groups are unsupported. Broad searches of the repository sample corpus
can currently report nonexistent nested paths; this browser filesystem/search
issue is tracked on [C731](../notes/C731/index.org). Direct file links work. Narrow
queries such as `src/main.rs # mod cli` usually work, but can also hit the same
intermittent missing-path error. Rust panics terminate the Wasm process rather
than recovering inside a worker. Reset reloads the tab, terminates its runtime
workers, and starts fresh.
The build targets WASIX extensions, not portable WASI preview 1 alone.

To type-check the browser build against the committed lockfile without linking:

```sh
make browser-check   # python3 browser-demo/build.py --mode check
```

The native gate does not compile the WASIX build, so run this after changing
code behind the browser `cfg` or the dependencies. When main adds a dependency,
`--refresh-lock` (with the check or viewer mode) resolves without `--locked`,
keeps existing pins, and writes `browser-demo/viewer.lock`.

To exercise the terminal and process primitives before the viewer:

```sh
python3 browser-demo/build.py --mode probe
python3 browser-demo/prepare.py --probe ~/.cache/peregrine/browser-demo/dist/probe.wasm
python3 browser-demo/serve.py
```

The interactive probe checks threads, filesystem access, captured ripgrep output,
child cancellation, submillisecond monotonic clock reads, direct worker wakeup,
allocation-free warm wake round trips,
and the shared terminal input backend.
Press keys, resize the tab, and press q to finish.

Browser acceptance uses an external `playwright-core` installation and Chromium:

```sh
# Keep automation dependencies outside the checkout.
npm install --prefix ~/.cache/peregrine/browser-automation playwright-core@1.64.1
NODE_PATH=~/.cache/peregrine/browser-automation/node_modules \
  choom -n 1000 -- node browser-demo/check.cjs http://127.0.0.1:8080
# Use --repository-only for the current corpus subset (C731 blocks the full check).
# Use --zoxide-only to test selecting a seeded directory.
# Use --stats-only to verify submillisecond values in interaction statistics.
# Add --probe when serving the primitive probe instead of the viewer.
```

Set `CHROMIUM` to the browser executable when it is not installed at
`/run/current-system/sw/bin/chromium`. Screenshots go to the scratch cache;
`PERE_BROWSER_SCREENSHOTS` selects another output directory. The observer uses
xterm's public buffer and waits for decoded output rather than treating a queued
terminal write as a completed frame.

Interaction statistics use a browser monotonic-clock adapter because the pinned
runtime’s default guest clock has millisecond resolution. The adapter preserves
wall-clock reads and syscall errors, and uses `performance.timeOrigin` plus
`performance.now()` for successful monotonic reads. Browser precision policies
still apply. Its regression checks run with:

```sh
node --test browser-demo/clock.test.cjs
```

The pinned SDK cannot finish client shutdown while the viewer's persistent
worker threads are parked. Reset uses the browser document lifetime to release
them; the acceptance check verifies that no runtime workers survive the reload.

The WASIX viewer uses its runtime system allocator so repeated directory-preview
replacement reuses linear-heap capacity. Native builds continue to use mimalloc.
The memory observer cycles through the same directory entries and reports guest
capacity and interaction timings. Use `--scroll` to test wheel scrolling inside
one source preview instead, or `--phone` for the narrow layout:

```sh
NODE_PATH=~/.cache/peregrine/browser-automation/node_modules \
  choom -n 1000 -- node browser-demo/memory-check.cjs http://127.0.0.1:8080 --rounds=10 --require-reuse
```

Capacity is neither live allocation nor browser RSS. `PERE_MEMORY_REPORT` retains
the diagnostic JSON outside the checkout. The reuse assertion allows bounded
warming of the viewer and diagnostic rings; it detects recurring arena growth
across identical cycles. It requires at least three rounds and a finite memory
peak in every round, comparing the last peak with the second round. Its
predicate and argument checks run with `node --test browser-demo/memory-check.cjs`.

The separate allocator probe compares same-thread frees, thread exit,
cross-thread ownership transfer, and bulk allocations with known block lifetimes:

```sh
python3 browser-demo/build.py --mode memory-probe
python3 browser-demo/prepare.py --probe ~/.cache/peregrine/browser-demo/dist/memory-probe.wasm
python3 browser-demo/serve.py
```

This probe finishes automatically and does not replace the full viewer workload.
Its default case transfers small allocations from short-lived mimalloc threads.
To compare system allocation, mimalloc and explicit thread cleanup in fresh
guests, serve these browser assets and run:

```sh
NODE_PATH=~/.cache/peregrine/browser-automation/node_modules \
  choom -n 1000 -- node browser-demo/memory-probe-check.cjs http://127.0.0.1:8080 \
  ~/.cache/peregrine/browser-demo/dist/memory-probe.wasm
```

The probe keeps Rust runtime metadata on mimalloc and varies the payload
allocator. These cases do not reproduce the full viewer's growth; the observer reports
that result without treating a warmed heap as a fresh comparison.
`--allocator-stats` asks a retained mimalloc viewer build for its exit statistics;
it does not change the normal demo environment.
