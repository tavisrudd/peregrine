# Browser demo

The demo compiles the existing org-view executable to WASIX and runs that Wasm
module directly in the browser engine. xterm.js provides the terminal. The
Wasmer SDK supplies threads, files, and subprocesses; ripgrep is another Wasm
executable in the same sandbox. There is no emulated CPU or Linux kernel.

Build on x86_64 Linux with the repository's native Rust toolchain, Python 3.12+
(or 3.11 with tarfile extraction filters), Node.js/npm, patch, and choom:

```sh
python3 browser-demo/build.py
python3 browser-demo/prepare.py --viewer ~/.cache/org-view/browser-demo/dist/org-view.wasm
python3 browser-demo/serve.py
```

Open http://127.0.0.1:8080 and select **Start org-view**. The first run downloads
the pinned browser runtime and ripgrep package. The server supplies COOP and COEP
headers required by shared Wasm memory. A hosted version needs HTTPS and the same
headers. The sandbox disables guest networking after package acquisition.

The cross compiler, C toolchain, runtime, terminal libraries, and dependency
patches are pinned. Builds and generated web assets stay under
`~/.cache/org-view/browser-demo`; `--cache` and `--output` select other directories
outside the checkout. The build does not change the native Rust toolchain,
Cargo dependency cache, or native dependency overrides. The browser has a private
filesystem seeded with the welcome examples and the checkout’s tracked regular
UTF-8 files under `src/` and `notes/`, preserving their directory structure.
Symlink aliases are omitted. Run `prepare.py` again to refresh this snapshot;
reloading discards changes made inside the sandbox.

Try folds with Tab, text search with `/`, file browsing with `x f`, and the
Org/Markdown/source links in the welcome document. `?` opens the ordinary help.
Desktop and narrow layouts use the same viewer code and commands as native.

This is a browsing and search environment. External editors, terminal handoff,
controller sockets, Git, zoxide, and desktop URL openers are unavailable and
report errors through the ordinary command UI. Only ripgrep subprocesses are
admitted; preprocessing, archive helper execution, persistent services, and
process groups are unsupported. Broad searches of the repository sample corpus
can currently report nonexistent nested paths; this browser filesystem/search
issue is tracked on [C731](../notes/C731/index.org). Direct file links and narrow
queries such as `src/main.rs # mod cli` work. Rust panics terminate the Wasm process rather
than recovering inside a worker. Reset reloads the tab, terminates its runtime
workers, and starts fresh.
The build targets WASIX extensions, not portable WASI preview 1 alone.

To exercise the terminal and process primitives before the viewer:

```sh
python3 browser-demo/build.py --mode probe
python3 browser-demo/prepare.py --probe ~/.cache/org-view/browser-demo/dist/probe.wasm
python3 browser-demo/serve.py
```

The interactive probe checks threads, filesystem access, captured ripgrep output,
child cancellation, direct worker wakeup, allocation-free warm wake round trips,
and the shared terminal input backend.
Press keys, resize the tab, and press q to finish.

Browser acceptance uses an external `playwright-core` installation and Chromium:

```sh
# Keep automation dependencies outside the checkout.
npm install --prefix ~/.cache/org-view/browser-automation playwright-core@1.64.1
NODE_PATH=~/.cache/org-view/browser-automation/node_modules \
  choom -n 1000 -- node browser-demo/check.cjs http://127.0.0.1:8080
# Add --probe when serving the primitive probe instead of the viewer.
```

Set `CHROMIUM` to the browser executable when it is not installed at
`/run/current-system/sw/bin/chromium`. Screenshots go to the scratch cache;
`OV_BROWSER_SCREENSHOTS` selects another output directory. The observer uses
xterm's public buffer and waits for decoded output rather than treating a queued
terminal write as a completed frame.

The pinned SDK cannot finish client shutdown while the viewer's persistent
worker threads are parked. Reset uses the browser document lifetime to release
them; the acceptance check verifies that no runtime workers survive the reload.
