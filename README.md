# peregrine

![peregrine](docs/logo/peregrine-large-wordmark-color.png)

**peregrine** (`pere`, or `p` for short) is a fast, read-only terminal viewer
for Org, Markdown, and source files, built around Emacs-style navigation.

It gives you folding, an outline tree, incremental and Orderless search,
clickable links, split windows, and `M-.` jump-to-definition without waiting
for an editor to boot — and it feels just as responsive on a 54-column phone
over SSH as on a wide desktop terminal. Viewing never edits your files (only
explicit survey mode and `pere fix-org-links` write to disk).

![peregrine viewing an Org document with its side-by-side outline tree](docs/screenshots/desktop-org-tree.png)

## Try it in 60 seconds

```sh
# Open live file & content search at the project root (or a directory)
pere
pere ~/notes/

# View an Org, Markdown, or source file
pere notes.org
pere README.md
pere src/lib.rs

# Walk through the guided hands-on examples in this repository
pere examples/readme.org

# Extract a single heading, anchor, line, or Org ID to stdout
pere peek 'heading: ** Review' notes.org
pere peek id:org:example
pere peek line:42 src/lib.rs
```

Inside the viewer, press **`?`** at any time for a live, searchable `*help*`
buffer generated from the active keymap, **`M-x`** to search and run any
command by name, or pause after any prefix key (`x`, `g`, `f`, `C-x`) to open
its which-key menu.

## Why peregrine?

### Structured reading for Org, Markdown, and source

Pagers like `less` treat every file as flat lines; full editors take time to
start and make it too easy to bump a buffer while reading. `pere` understands
the structure of what you are reading:

- **Org and Markdown**: heading and list folding (`TAB`, `S-TAB`), subtree
  narrowing (`z` / `w`), an outline tree (`t`), heading search (`M-t`),
  reflowed tables and code blocks, Unicode LaTeX math, and working links
  (including `id:`, `file-rev:`, and commit hashes).
- **Source files**: tree-sitter or bat syntax colours, a tree-sitter symbol
  outline (`t` and `M-t`), clickable URLs and links inside comments, and `M-.`
  jump-to-definition across local scope, an existing `ra-multiplex`
  rust-analyzer, project-wide `rg` + tree-sitter declarations, or `tags`.

### Emacs mental model without Emacs startup

If you know Emacs, your fingers already know `pere` — and if you don't, every
command is discoverable in place:

- **Named commands and keymaps**: every key, click, and wheel action binds to
  a documented command listed in `M-x` and `*help*`.
- **Live which-key prefix menus**: press `x`, `g`, `f`, or `C-x` and pause to
  see every valid next key without leaving your place.
- **Windows, buffers, and marks**: split side by side (`C-x 3`) or top and
  bottom (`C-x 2`) with shared buffer folds, jump back through your history
  with `b`, or browse the mark ring with `r`.
- **One key to edit**: when you actually want to make a change, `M-RET` hands
  the current file and line off to `emacsclient` or `PERE_EDITOR`.

### Instant on a phone over SSH and on a wide desktop

`pere` is designed around a hard responsiveness rule: **never show a loading
state**. There are no "Loading…" placeholders, spinners, or blank flashes — a
pane keeps its previous complete frame until the replacement is ready.

The outline tree stays hidden until you press `t`, then opens beside the
document on wide terminals and takes the full screen on narrow phones. Bare
`pere` (or `x f` inside the viewer) opens live Orderless directory and content
search with instant previews — add `#` or `;` to filter file contents inline
(`src rs # WorkerPermit !cancelled`):

![peregrine live directory search with syntax-highlighted Rust preview](docs/screenshots/directory-search.png)

### First-class in pipes, scripts, and AI agent workflows

Running `pere FILE` on a terminal opens the interactive viewer. Piping `pere`
automatically switches to clean, uncoloured, token-lean `--plain` output with
raw Org stars, unwrapped lines, and no box-drawing noise:

```sh
pere notes.org | head -n 40              # plain, token-lean stdout
pere --pretty notes.org | less -R        # coloured stdout through a pipe
pere --tree src/lib.rs                   # print the symbol outline and exit
choice=$(pere pick --single)             # pick a file interactively in a script
cd "$(pere zoxide peregrine)"            # jump to a directory via zoxide
```

## Install

With Nix:

```sh
nix profile install .
```

The Nix package installs `pere`, its short alias `p`, and the tmux popup
wrapper `pere-tmux-pick`, with `rg`, `git`, `delta`, and (on Linux) `xdg-open`
on its runtime path.

Without Nix (requires Rust 1.100 or newer):

```sh
cargo build --release
# Binary is written to target/release/pere
```

For maintainer deployment (`make deploy`, Nix crane caching, and temporary
preview installs), see [docs/guide/deploy.md](docs/guide/deploy.md).

### Optional runtime tools

Core viewing requires no external tools. Installing these unlocks additional
features (when one is missing, only that feature reports an error):

| Program                     | Used for                                                                      |
| --------------------------- | ----------------------------------------------------------------------------- |
| `rg`                        | Project & content search, Org ID lookup, `M-.` definition search              |
| `git`                       | `file-rev:` history fallback and repair, commit views, file-info history      |
| `delta`                     | Syntax-coloured commit views (falls back to plain `git show`)                 |
| `xdg-open` (`open` macOS)   | Opening `http`/`https` links after confirmation                               |
| `emacsclient`               | `M-RET` editor handoff (or set `PERE_EDITOR`) and Alt-click links             |
| `zoxide`                    | `M-z` directory menu fallback when `pere` cannot read the database directly   |
| `tmux`                      | Refreshing tmux clients on focus and `C-l` inside tmux                        |

## Essential keys

Press **`?`** in any buffer for the complete keymap of the current mode, or
**`M-x`** to search all commands. Pause after `x`, `g`, `f`, or `C-x` for the
which-key menu.

### Moving and reading

| Key                         | Action                                                     |
| --------------------------- | ---------------------------------------------------------- |
| `Down`/`Up`, `Left`/`Right` | Move by displayed row and viewport cell                    |
| `C-<right>`, `C-<left>`     | Move forward or backward one displayed word                |
| `C-a`, `C-e`                | Beginning or end of displayed row                          |
| `j`, `k`                    | Next / previous list item (Org and Markdown)               |
| `n`/`l`, `p`/`h`, `u`       | Next, previous, and parent heading or symbol               |
| `Space`, `PageUp`/`Down`    | Scroll a page; move half a page up or down                 |
| `g s`, `g e`                | Start / end of buffer (leaves a mark)                      |
| `C-l`                       | Recenter (or reload if the file changed on disk)           |

### Outline, folds, and search

| Key                         | Action                                                     |
| --------------------------- | ---------------------------------------------------------- |
| `t` / `T`                   | Summon or focus the outline tree / hide the tree           |
| `TAB`, `S-TAB`              | Cycle heading, list item, block, drawer, or whole buffer   |
| `f 1`–`f 5`, `f 0`          | Show headline levels 1–5, or show everything               |
| `z` / `w`                   | Narrow to subtree / widen to whole buffer                  |
| `/`                         | Incremental search (`C-s` / `C-r` to step matches)         |
| `M-t`                       | Jump to any heading or source symbol                       |

### Files, links, and windows

| Key                         | Action                                                     |
| --------------------------- | ---------------------------------------------------------- |
| `x f`, `C-x C-f`, `x d`     | Live directory & content search (`#` or `;` for content)   |
| `RET` / `b`                 | Follow link at point / jump back                           |
| `M-.`                       | Jump to symbol definition (tree-sitter, LSP, `rg`, ctags)  |
| `M-z`                       | Jump to a directory via zoxide                             |
| `r` / `g m`                 | Global mark ring / current buffer's marks                  |
| `C-x 2`, `C-x 3`, `C-x o`   | Split top/bottom, split side by side, or switch window     |
| `C-x 0`, `C-x 1`, `C-x +`   | Close window, close other windows, or balance sizes        |
| `M-RET`                     | Open current file and position in your editor              |
| `q`                         | Go back or quit                                            |

See [docs/guide/navigation.md](docs/guide/navigation.md) for search syntax,
directory search, mouse actions, survey mode, and buffer management.

## Subcommands

Run `pere -h` or `pere <command> --help` for every flag and option.

| Command                   | Purpose                                                          |
| ------------------------- | ---------------------------------------------------------------- |
| `pere [FILE...]`          | Open files in the viewer, or search a directory / project        |
| `pere peek TARGET [FILE]` | Narrow to a line, heading, `<<anchor>>`, or Org ID               |
| `pere pick [DIR]`         | Interactive file, directory, or location picker for scripts      |
| `pere zoxide [QUERY...]`  | Choose and print a directory via zoxide and directory search     |
| `pere tmux-pick`          | Pick paths in a tmux popup and insert them into the active pane  |
| `pere fix-org-links`      | Repair revision-pinned `file-rev:` Org links across a Git repo   |

## Configuration and themes

Every colour in `pere` is a named face, configured in
`~/.config/peregrine/faces.toml` (or `$PERE_FACES` to test a file without
touching your own):

```toml
active = ["cool-headings"]

[faces]
link = { fg = "#7aa2f7" }

[themes.cool-headings]
syntax-theme = "Nord"
org-level-1 = { fg = "#5fd7ff", bold = true }
org-level-2 = { fg = "#5fafff", bold = true }
```

Use `M-x load-theme`, `M-x enable-theme`, and `M-x disable-theme` inside the
viewer to preview and stack themes live across every split window. Display
frame-rate pacing (`[display] frame-rate`) and Escape timeout
(`[input] escape-time`) live in `config.toml`. See
[docs/guide/configuration.md](docs/guide/configuration.md) for the full face
table and configuration reference.

## Browser demo

The [browser demo](browser-demo/README.md) compiles `peregrine` and `ripgrep`
directly to WASIX Wasm modules and runs them in `xterm.js` with a private
in-browser filesystem — no CPU emulation or server backend required.

## Documentation

- **[Hands-on examples](examples/readme.org)** — small files to try folding,
  themes, Org/Markdown rendering, source outlines, and search by hand
- **[Navigation and interactive modes](docs/guide/navigation.md)** — movement,
  Orderless search, directory search, outline trees, folds, windows, buffers,
  marks, links and `M-.` xref, source views, mouse, and survey mode
- **[CLI, picking, and shell integration](docs/guide/cli.md)** — flags,
  `peek`, `pick`, `zoxide`, `fix-org-links`, stdin, bash completions, tmux
  integration, jump targets, controller resources, and `pere-query` blocks
- **[Configuration, themes, and faces](docs/guide/configuration.md)** —
  `config.toml`, `faces.toml`, theme stacks, extension configuration, and the
  complete table of built-in faces
- **[Diagnostics and performance internals](docs/guide/diagnostics.md)** —
  `*interaction-stats*`, repaint damage overlay, background threads, hardware
  wait hints, subprocess capture budgets, and on-disk logs
- **[Building, deploying, and benchmarking](docs/guide/deploy.md)** — Nix
  crane deploys, preview installs, test checks, and benchmark scripts

## Develop

```sh
cargo fmt --check
scripts/guarded-cargo test                       # workspace tests under build lock
scripts/guarded-cargo clippy --all-targets -- -D warnings
nix flake check --no-build --all-systems
```

See [docs/guide/deploy.md](docs/guide/deploy.md) for deployment and benchmark
workflows, and [performance.org](performance.org) for the standing frame
budget and measurement rules.
