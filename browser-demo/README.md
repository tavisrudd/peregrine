# Browser demo

The browser demo compiles `peregrine` and `ripgrep` directly to WASIX Wasm
modules and runs them in `xterm.js` via the Wasmer SDK — with real threads,
files, and subprocesses, and no CPU emulation or Linux kernel.

## Run the demo

Build on `x86_64` Linux with the repository's native Rust toolchain, Python
3.12+ (or 3.11 with tarfile extraction filters), Node.js/npm, `patch`, and
`choom`:

```sh
python3 browser-demo/build.py
python3 browser-demo/prepare.py --viewer ~/.cache/peregrine/browser-demo/dist/peregrine.wasm
python3 browser-demo/serve.py
```

Open `http://127.0.0.1:8080` and select **Start peregrine**. The first run
downloads the pinned browser runtime and ripgrep package. The server supplies
the COOP and COEP headers required by shared Wasm memory (a hosted copy needs
HTTPS and the same headers). Guest networking is disabled after package
acquisition.

Builds and generated web assets stay under `~/.cache/peregrine/browser-demo`
(`--cache` and `--output` select other directories outside the checkout) and
never modify the native Rust toolchain or Cargo overrides. Run `prepare.py`
again to refresh the seeded repository snapshot; reloading the tab resets the
in-browser filesystem.

## What to try

- Press `TAB` to fold headings, `/` to search, `x f` to browse files, and `?`
  for live `*help*`.
- Follow the Org, Markdown, and source links in the welcome document (Control-click
  opens a link in another peregrine window).
- Switch **Dark** / **Light** terminal palettes in the header, or run
  `M-x load-theme` to preview the bundled face themes from `browser-demo/config/`.
- Press `Alt-z` to try the seeded directory menu. On macOS, Option acts as Meta
  (`Option-t`, `Option-r`, `Option-x`, etc.).
- Resize the browser window to see desktop and narrow phone layouts side by
  side.

## What works in the browser

| Area | Status in browser demo |
| --- | --- |
| Org, Markdown, source viewing, outlines, folds, themes | Full viewer code and commands, identical to native |
| File browsing and content search (`x f`) | Supported via packaged Wasm `ripgrep` |
| Directory menu (`M-z`) | Seeded synthetic directory index (no native zoxide DB) |
| External editors (`M-RET`), Git, desktop URL opener, controller sockets | Unavailable; report errors cleanly through the command UI |
| Persistent subprocesses, archive helpers, process groups | Unsupported in the WASIX sandbox |

### Known limitations

- Broad content searches over the full seeded repository corpus can
  intermittently report nonexistent nested paths (direct file links and narrow
  queries such as `src/lib.rs # mod cli` work).
- Rust panics terminate the Wasm guest rather than recovering inside a worker;
  **Reset** reloads the tab and starts a fresh guest.
- The build targets WASIX extensions, not portable WASI preview 1 alone.

## Development and probes

To type-check the WASIX build against the committed lockfile without linking:

```sh
make browser-check   # python3 browser-demo/build.py --mode check
```

Pass `--refresh-lock` when `main` adds a dependency to update
`browser-demo/viewer.lock`.

For the primitive probe, Playwright acceptance checks, monotonic-clock tests,
and WASIX memory/allocator probes, see
[docs/context/browser-demo.org](../docs/context/browser-demo.org).
