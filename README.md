# org-view

`org-view` (`ov`) is a read-only terminal viewer for Org, Markdown, and source
files. Org and Markdown share folding, an outline tree, incremental text search,
and heading search. Source files use bat colors and a tree-sitter imenu outline.

## Install

```sh
nix profile install .
# or build the CLI without Nix
cargo build --release
```

The Nix package installs `org-view`, `ov`, and a `c-org-preview` compatibility
alias. Directory ID lookup uses `rg`; the Nix package includes it on the
viewer's runtime path.

## Use

```sh
ov document.org
ov document.org --tree
ov document.org --jump 'heading: ** Review' --zoom
ov document.org --jump '<<anchor>>' --zoom --print
ov document.org --jump 'id:org:example' --zoom --print
ov ./notes/ --jump 'id:org:example'
ov README.md
ov src/main.rs --tree
```

An Org file opens interactively. `--print` writes a colored preview when stdout
is a terminal; `--plain` forces uncolored output. `--tree` prints the outline
with IDs and exits. `--jump` accepts a raw source line, `line:`, `id:`, an
`org:...` ID, `heading:`, or a `<<named target>>`. Heading matching uses
Orderless terms, with `*`, `**`, `>**`, or `<***` after `heading:` to constrain
depth. `--zoom --print` renders only the matching subtree. When given a
directory and an ID target, the CLI uses `rg` to find the owning `.org` file
and verifies the ID; duplicate IDs are reported as errors.

In the interactive outline view, `?` lists all keys. Common keys are `j`/`k` and
Space for movement, `t` for the full heading tree, `z` to narrow the contents
to a subtree, `w` to widen, `M-t` for heading search, and `/`, `C-s`, or `C-r`
for text search. From the tree, `z` opens the selected subtree in contents.
Clicking a source file link opens a syntax-highlighted source view inside `ov`;
arrows, PageUp/PageDown, and the mouse wheel scroll it. `r` searches marked
source lines, `b` returns to the last mark, and Esc or `q` returns to the Org
file. Source marks remain available when the same file is reopened. `t` shows
the full symbol tree; arrows or `j`/`k` select a symbol, and Enter opens it in
the source view. Alt-click or Alt-Enter still opens a link externally.
Markdown headings and fenced blocks retain their raw source line numbers;
Markdown links to local headings, other files, and source files use the same
in-app navigation. In source files, `M-t` opens a hierarchical, searchable imenu
picker. Rust, Python, JavaScript, TypeScript/TSX, and Go have tree-sitter
outlines; other source files still open with bat highlighting. Source links can
target declarations by hierarchy, for example
`[[file:source.rs::symbol:graph/algorithms/shortest_route][route]]`. A unique
name also works as `::*shortest_route`; ambiguous names require their parent
path. The source view hides line numbers and highlights the selected line.

## Develop

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
nix build .#org-view --no-link
```

`python3 bench.py --control PATH/TO/RETAINED/BINARY --perf --cache` generates
an Org fixture under `target/bench`, checks output parity, and alternates
control and candidate measurements. CPU and cache counters require a working
Linux `perf`; omit those flags elsewhere. The benchmark reads no personal Org
files.

The [performance review](docs/performance-review-2026-09-26.md) records the
retained-control comparison and the remaining memory tradeoff.
