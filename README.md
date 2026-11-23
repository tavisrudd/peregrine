# peregrine

![peregrine](docs/logo/peregrine-large-wordmark-color.png)

peregrine (`pere`, or `p` for short) is a read-only terminal viewer for Org, Markdown, and source
files. Survey mode writes answers back to its file; `fix-org-links` repairs Org links.
Org and Markdown share folding, an outline tree, incremental text search, and
heading search. Source files use tree-sitter or bat colors and a tree-sitter imenu outline.

## Install

```sh
nix profile install .
# or build the CLI without Nix
cargo build --release
```

From a checkout, `make build` (debug), `make release`, `make test` (format
check, workspace tests and clippy with warnings denied) and `make deploy` run
the same steps under the host build lock. `make deploy` runs
`nix profile upgrade --cores 6 --max-jobs 1 peregrine` under that lock (override
with `DEPLOY_CORES` and `DEPLOY_MAX_JOBS`); it builds the committed `main`
branch of the flake, so uncommitted work is not deployed. It refuses unless the
installed `peregrine` entry's original URL is this repository with `ref=main`.
Third-party crates build in a separate `peregrine-deps` derivation and the binary
in `peregrine-bin`, which carries no commit ID; later deploys reuse each until its
inputs change, so a commit that touches only the shell files, the README or notes
installs without compiling. `make deploy` keeps GC roots on them at
`~/.cache/peregrine/deploy-deps` and `~/.cache/peregrine/deploy-bin`. The Nix package builds for the host's CPU (`-C target-cpu=native`), so a
deployed binary may not run on an older machine.

For a temporary preview, `make fast-deploy REV=<commit-or-branch>` reuses a
clean native release from `scripts/retain-bin.sh`, building it when absent.
The default revision is `main`. It refuses a dirty checkout or invalid revision
and installs only `peregrine-preview` at priority 3; `pere --version` identifies
the preview revision. This shadows `pere` and `p` without upgrading the
`peregrine` flake entry. `make undeploy-preview` removes the preview and restores
the main entry's commands. The preview uses runtime tools from your `PATH`.
The preview helper targets Nix/Linux and requires Python 3.11+, `readelf`, and `ldd`.

The Nix package installs `pere`, its short link `p`, and the tmux picker
wrapper `pere-tmux-pick`. `pere` opens the viewer on a terminal by default,
while piped output prints. Use `--print`
to print on a terminal.

### Browser demo

The [browser demo](browser-demo/README.md) builds peregrine and ripgrep as direct
Wasm executables with a browser terminal and private filesystem. It supports
browsing and search; native editor, desktop, Git, and controller integrations
report unavailable. No CPU emulation is involved.

### Runtime tools

`pere` runs these programs from `PATH`. The Nix package puts `rg`, `git`,
`delta` and, on Linux, `xdg-open` on the viewer's runtime path; the others
come from the user's environment. `pere` enforces the deadlines on `rg`, `git`
and `delta` runs itself, and stops a run whose result is no longer wanted,
such as a directory content search cancelled by a new query or `ESC`.

Captured stdout is limited to 256 MiB for Git file/commit reads and delta,
64 MiB for project/ID path lists and link repair, and 1 MiB for file-info Git
summaries and LSP status. Exceeding a capture limit fails the operation with
the stream name and byte budget. Streaming searches retain their existing
consumer limits. Diagnostic stderr keeps its first 16 KiB by default, followed
by `[stderr truncated after 16384 bytes]` when necessary; callers with their own
budgets keep those limits. Truncated stderr does not change the command's exit
status.

| Program                   | Used for                                                                                      | When it is missing                        |
| ------------------------- | --------------------------------------------------------------------------------------------- | ----------------------------------------- |
| `rg`                      | Directory ID lookup, the named project file picker and directory content search, `M-.`, `M-k` | Those features report an error            |
| `git`                     | `file-rev:` fallback and repair, commit views, file info history                              | Those features report an error            |
| `delta`                   | Coloring commit views                                                                         | Commit views show plain `git show` output |
| `xdg-open` (`open` macOS) | Opening `http` and `https` links after the confirmation window                                | The echo area reports the error           |
| `emacsclient`             | Alt-click links, and the default `M-RET` editor                                               | The echo area reports the error           |
| `PERE_EDITOR` and fallbacks | `M-RET`                                                                                       | The echo area reports the error           |
| `zoxide`                  | `M-z` choices when pere cannot read the zoxide database itself                                  | The menu reports the error                |
| `tmux`                    | Refreshing tmux clients on focus and `C-l` inside tmux                                        | Nothing; the refresh is skipped           |

## Use

Small files to try each feature by hand, with the keys to try, are listed in
[examples/readme.org](examples/readme.org).

### Command line

```sh
pere                         # search the project, or the current directory
pere ~/notes/                # search a directory
pere document.org
pere first.org second.md code.rs
pere document.org --tree
pere document.org --jump 'heading: ** Review' --zoom
pere document.org --jump '<<anchor>>' --zoom --print
pere document.org --jump 'id:org:example' --zoom --print
pere ./notes/ --jump 'id:org:example'
pere peek 'heading: ** Review' document.org
pere peek id:org:example
pere peek 'line:42' crates/pere-bin/src/main.rs --plain
pere README.md
pere crates/pere-bin/src/main.rs --tree
```

`pere fix-org-links [--dry-run] [PATH...]` maintains revision-pinned `file-rev:`
links. With no paths it inspects every tracked Org file (`.org` and
`.org_archive`) in the current Git repository, including when invoked from a
subdirectory. A directory selects
tracked Org files beneath it; an explicit file must be tracked. Use
`./fix-org-links` or `-- fix-org-links` to view a literal file with that name.

It repairs only an unreachable commit with exactly one reachable stable patch-ID
successor, a missing pinned path with exactly one target connected by Git rename
history, or a hash longer than eight characters that can use a shorter unique
abbreviation of at least eight. Valid historical pins stay at their original
commits. Missing anchors, unavailable commits and ambiguous replacements are
reported and left unchanged. There is no fallback to HEAD. Adjacent repositories
may supply targets, but only selected files in the current repository are edited.

Relative pinned filenames honor file-level and inherited node `BASE-DIRECTORY`
properties, including nested relative overrides, as navigation does. An authored
base is authoritative; without one, maintenance keeps its file-parent and
repository-root candidates. Renamed paths stay relative to the effective base
when possible. Declarations inside literal blocks do not supply a base.

Each link prints `FILE:LINE: old -> new` (with identical targets for unchanged
links), or `FILE:LINE: unresolved: reason`, followed by a summary. `--dry-run`
prints the same plan and writes nothing. Exit status is 0 with no unresolved
links, 1 with unresolved links, and 2 on usage, Git or file errors. Safe repairs
are applied even when other links remain unresolved; Git history is unchanged.

Files under `tests/`, directories named `fixtures` or `corpus`, and
`examples/link-test/` are reported once per file as skipped. Template revisions
such as `SHA` and `REV` are reported as skipped placeholders. Files must be
regular UTF-8 Org files of at most 16 MiB. Git operations have a 20-second deadline
and a 64 MiB stdout limit; the complete inspection has a five-minute deadline.
Inspection errors prevent writes. Application stages and syncs every replacement
in a temporary file beside its destination, preserving file permissions. It
rechecks every original before publishing anything, then rechecks each file just
before replacing it by rename. Symlink destinations are refused. These checks
catch edits made before the final check; they do not lock out concurrent writers.

A staging failure or conflict detected before publication leaves all originals
intact. Each rename publishes one complete file atomically. If publication fails,
the command stops: earlier replacements remain, later files are left untouched,
and pending temporary files are removed. The error lists the paths already
replaced and those left untouched by the command. Publication across multiple
files is not a single transaction. Ownership, timestamps and extended attributes
are not preserved.

An Org file opens interactively. These flags change what `pere` does:

| Flag                                                | Effect                                                          |
| --------------------------------------------------- | --------------------------------------------------------------- |
| `--print`                                           | Writes to standard output instead of opening the viewer         |
| `--plain`, `--no-pretty`                            | Token-lean style with no color, for agents (see below)          |
| `--pretty`                                          | Decorated, colored stdout, including through pipes                |
| `--tree`                                            | Prints the outline and exits (Org IDs or source line numbers)   |
| `--tree --pretty`                                   | Prints the decorated outline (bullets, colored like `--pretty`) |
| `--jump`                                            | Opens at a target (see Jump targets)                            |
| `--search QUERY`                                    | Opens the viewer with incremental search active                 |
| `--tui`                                             | Opens the viewer even when stdout is not a terminal            |
| `--width N`                                         | Sets the static preview width in terminal columns               |
| `--bench [N]`                                       | Times N plain renders (default: 1000); prints timing to stderr  |
| `--zoom --print`                                    | Renders only the matching subtree                               |
| `--tree --zoom --jump TARGET`                       | Prints only the target's subtree                                |
| `--stdin`, `--cwd`, `--mime`, `--name`, `--as`      | Read standard input as a buffer (see Standard input)            |
| `--result-file PATH`                                | Writes the session's result to PATH at exit (Session results)   |
| `--result-format nul\|jsonl`                        | Encoding of the result file (default: `nul`)                    |

For printed output, `--width N` selects the available columns. Without it,
`FZF_PREVIEW_COLUMNS` supplies that width minus four columns; otherwise the
default is 76. The resulting width has a minimum of 12 columns.

`pere -h` groups options by output, navigation, layout and standard input.
Internal options such as `--frontend-fd`, `--source-context` and `--bench` appear
in a separate final section. The command overview gives examples and directs
you to `pere peek --help`, `pere pick --help`, `pere zoxide --help` and `pere fix-org-links --help` for each
command's options. Peek's target supplies `--jump`, and peek always enables
`--zoom`.

`--help` and usage errors are colored like cargo's on a terminal, and plain when
the output is piped or `NO_COLOR` is set.

`--print` chooses the destination (standard output) and `--plain` or `--pretty`
chooses the style; they are independent, and `--plain` and `--pretty` conflict.

| Situation                         | Destination | Style    |
|-----------------------------------|-------------|----------|
| Standard output is not a terminal | stdout      | plain    |
| `--print` on a terminal           | stdout      | pretty   |
| `--plain` or `--pretty` alone     | stdout      | as named |
| A terminal, no flag               | the viewer  | pretty   |

So `pere FILE | cat` prints the plain render, `pere --pretty FILE | cat` the
decorated one, and any executable name with `FILE` in a terminal opens the
viewer by default. `pere -` (standard input) follows the same rules. Explicit
`--pretty` forces color, including through pipes, as if `CLICOLOR_FORCE=1`
were set. Source `peek` and `--zoom` color the selected source section. Omit
`--pretty` for interactive viewing.

`--plain` is uncolored and also drops the terminal decorations, so the text
costs fewer bytes to read: headings show Org stars (`*`, `**`, `***`), wrapped
table rows carry no `↪` sigil, source, example, quote and other blocks keep their
`#+begin_` and `#+end_` lines around their own unwrapped lines with no frame, and
tables use `|`, `-` and `+` as Org does, with no box-drawing characters.

`--plain` keeps list bullets as typed (`-`, `+`, `*`, `1.`, `1)`) where the
terminal view draws `–`, `➤` and `•`. It also keeps emphasis, code and verbatim
markers as typed (`*bold*`, `/it/`, `_u_`, `+s+`, `=code=`, `~cmd~`, and Markdown
backticks), whatever the theme's `hide-emphasis-markers` says, so code reads as code.
A Markdown backslash escape (`\*lit\*`) keeps its backslash as typed, and still has no Org meaning.

`--tree` is always plain: one line per heading with Org stars for its depth
(`*`, `**`, `***`) and no bullet glyphs, then the heading's ID in brackets; for a
source file, each symbol's line number, stars for its depth and its label.

`--plain` never wraps or re-flows: each source line is one output line, however
long, so the fill columns do not change it. Text is not indented to
its heading's depth (a list keeps the indent it has in the source, which Org needs
to nest items), table rows are one line each with their columns padded to the
widest cell, the text of `#+begin_center` is not centred, and LaTeX math still
shows as Unicode. Links keep their targets as Org writes them, `[[target][label]]`
or `[[target]]`, and targets show as typed, `<<name>>` and `<<<name>>>`, with no
anchor glyph; a bare URL stays as typed. `--plain` also applies to
`--zoom --print`.

#### Directory

`pere` opens directory search at the project root, or at the current directory when no
project is found. `pere DIR` starts at that explicit directory. Both use the directory
mode search and preview; the prompt is ready while the full directory listing loads.
Pasted text enters the query with control characters omitted.
The first directory row shows the full current path, abbreviating the home directory as
`~/`. Below a project root, its directory component uses the `directory-project-root`
face; the project root itself keeps normal styling. Long paths clip to the available width.

`M-.` toggles between the project root and invocation directory when available.
After Enter zooms into a directory, it returns to the project root, restores root
focus and keeps the current query and editing cursor. Choosing
a file opens it as the window's first buffer, as if `pere FILE` had been run, so `q` from
it quits. `Esc` or `C-g` in the launcher quits the viewer, as a cancel (see
[Session results](#session-results)); `M-q` (`session-exit-cd`) exits asking the
caller to change to the listing's root. A directory needs a
terminal and cannot be combined with `--print`, `--plain`, `--pretty`, `--tree`,
`--zoom`, `--bench` or a `--jump` that is not an Org ID: each is an error.
`pere DIR --search QUERY` opens the listing with QUERY already typed.
With `--jump id:ORG-ID` a directory is searched for the file holding that ID instead
(see [Org ID lookup](#org-id-lookup)).

`Tab` (`selection-dwim`) selects or unselects the focused row's own target and moves
to the next match: a file row selects that file, a directory row that directory, and a
content-search hit that position. `M-RET` collects the containing file of a file or
location. Omission rows cannot be selected. The listing adds to the session's
selections (see [Selections](#selections)), which survive query changes, rerooting
and leaving the listing. `M-x picker-mode` switches the listing's `Tab` and `M-RET`
keys off and on in that window; they are on by default.

| Command (`M-x`)           | Action                                                 |
|---------------------------|--------------------------------------------------------|
| `picker-clear-selection`  | Remove every selection                                 |
| `picker-review-selection` | Toggle a searchable view of the selections             |

Selected rows show a green background in the existing first tree column beneath
the focused `›` marker; labels stay aligned with ordinary directory rows.
Targets requiring validation show `!` in that column when they are not focused.
While selections exist, the modeline shows the total selected and how many are
absent from the current listing, in place of file metadata. Review lets
you remove hidden or stale targets with `Tab`. Each addition respects collection
limits of 4,096 targets and 8 MiB of retained data, counting the facts kept with each
selection, and leaves the selections unchanged when a limit is reached. Refresh keeps
selected targets and marks them for validation. Enter continues to open the focused
entry; standalone picking is below.

#### Picker results

`pere pick [DIR]` opens the same search and preview with collection enabled. Press
`Tab` to collect an allowed file, directory or matching location, and `M-RET` to
collect a containing file. `RET` descends a focused child directory, even with
collected targets. On the focused root row, `RET` accepts that directory alongside any collected targets.
This also works at startup and after choosing a root through `M-z`.
On a file or location, `RET` returns the collection in toggle order, or the
focused result when empty. `M-x picker-accept` explicitly accepts the collection
from any row, or the focused allowed target when empty. `Esc`, `C-g` and
`M-x picker-cancel` cancel.

`M-z` or `M-x zoxide-jump` opens the zoxide directory menu. Choosing a directory
changes the picker root and clears its search while keeping collected targets
in order and preserving `--types` and the output format. The chosen directory
is navigation; it is not added to the collection. Cancelling this menu restores
the picker query, cursor and selection. Results are emitted only when picking finishes.

`pere pick --zoxide` starts directly in the zoxide directory menu without scanning
an initial project. `--query` seeds that menu's filter. Enter on a leaf opens its
listing immediately. On a shared stem, Enter narrows first; a second consecutive
Enter chooses the stem and opens its listing. Enter on the listing's focused root
accepts that exact directory. (`pere zoxide` differs: Enter accepts at once.)
`Esc` or `C-g` in the initial menu cancels picking. `--zoxide` cannot combine with
`--resume`.

`pere zoxide [QUERY ...]` chooses one directory and prints it: it is
`pere pick --zoxide --single --types directory` with the query words joined by
spaces, rooted at the current directory, so a `./` query lists the shell's
directory. It accepts `--format`, `--height`, `--fps` and `--escape-time`. The
menu prints the focused directory on `RET`, whether a leaf, a shared stem or a
path-query row. `M-RET` instead opens that directory's listing, which reaches
directories zoxide has not indexed (see
[Zoxide directories](#zoxide-directories)): `C-l` or a root path segment click,
or `RET` on one of its children. `RET` on the listing's focused root prints that
directory; `Esc` exits with status 1. Use `./zoxide` or `-- zoxide` to view a literal file named
`zoxide`.

```sh
cd "$(pere zoxide peregrine)"
pere zoxide ~/src/
```

Click a result row to focus it. Click a proved position in the preview to add
that exact line and column to the collection and keep picking; repeated clicks
at the same position keep one pick. Preview collection needs multi-select and
a format that supports locations (`text` or `jsonl`).

```sh
pere pick . --query 'src # WorkerPermit' --format jsonl --types file,directory,location
choice=$(pere pick --single)
pere pick --format paths0 --types file,directory > selected-paths.bin
```

`--height N`, `--height P%` or `--height auto` displays the picker below the shell
cursor in the normal terminal screen. Rows and percentages fit between two rows
and the terminal height minus one. Auto uses the space below the cursor, with a
minimum of half the terminal or ten rows when that fits. The terminal scrolls
only to make room; acceptance and cancellation clear the picker region and
restore the shell cursor. A cursor-report timeout of 100 ms, or a terminal below
three rows, falls back to full-screen picking. Without `--height`, picking uses
the alternate screen.

Without `DIR`, search starts at the project root or current directory. `--query`
sets the initial search, which appears in the launcher's first frame; matching
rows use the same reserved preview layout from that frame onward. Content results
start as individual matching lines, and their preview content still loads asynchronously.
An invalid initial query keeps the loaded listing and editable query; correcting
the query resumes filtering.
`--resume FILE:LINE[:COLUMN]` starts with that file selected and its preview at
one-based physical coordinates; columns count Unicode characters, and positions
past the end of a line or file clamp to the end. Query edits or selection movement
return to ordinary file picking. An existing complete filename wins over suffix
syntax. An unreadable or oversized location reports an error instead of returning
its containing file.
`--single` accepts only the focused target and disables collection commands.
`--types` takes a comma-separated list of `file`, `directory` and `location`.
The default is `file,location,directory` for text and JSONL, and `file,directory` for paths0.
The listing's modeline shows `(Pick)`, or `(Pick: TYPES)` when `--types` is not
the format's default.
`--types directory` alone starts the listing with directories only, `file` or
`location` without `directory` starts with files (their parent directories stay
as context rows), and any other policy starts with both. `C-t`
(`M-x directory-search-cycle-entry-kinds`) cycles files, directories and both
without losing the query or selection; the prompt reads `Files:`, `Directories:`
or `Search:`. `--types` still limits what can be returned: when it allows
directories but not files, picking or collecting a file or a content match
returns its directory instead, once per directory. `paths0`
rejects a policy containing `location` before opening the UI.
There is no select-all. This invocation keeps directory navigation, previews,
query editing, review and theme controls; file/buffer switching is unavailable.

`M-p` (`picker-browse`, not with `--single`) leaves the picker for an ordinary
session: open files, follow links, and select files, directories and positions
from any buffer with `S` and `TAB` (see [Session results](#session-results)).
Exiting with `x q` or `M--` (`exit`) then returns the selections, or the row or
file at point when nothing is selected, as this pick's results, validated with
its `--types` and `--format`; an error keeps the session open. `C-M-g`
(`exit-quietly`), or `Esc` and `C-g` in the listing, cancel. The listing shows
this as a hint where the match count goes. `M-p` again in a listing returns to
the pick, keeping the selections.

The UI and keys use the controlling terminal even when stdin, stdout and stderr
are redirected. Stdin is left unread. Results reach stdout only after validation
and terminal cleanup; diagnostics use stderr. Exit status is 0 for accepted
results, 1 for cancellation or no result, and 2 for an error. A missing or changed
selected file leaves the UI open so you can remove it or clear the collection.
Refresh preserves old location proofs; remove and select the fresh result to
replace a stale location.

| `--format` | Result records                                                                              |
|------------|---------------------------------------------------------------------------------------------|
| `text`     | Default: path or `path:line:column`, one per line, relative to invocation cwd when possible. |
| `jsonl`    | Typed version-1 JSON records with absolute, lossless `path_bytes_base64`.                    |
| `paths0`   | Raw absolute file or directory paths separated by NUL; locations require `M-RET` conversion. |

Text output rejects non-UTF-8 paths and path control characters before emitting
any record. Colons are allowed, so text is for convenience, not machine parsing.
JSON records have `version`, `kind` (`file`, `directory` or `location`), `path_bytes_base64`,
and an optional exact UTF-8 `path`. Locations also have `byte` (zero-based),
`line` and `column` (one-based), and `column_unit: "unicode-scalar"`. Columns
count Unicode scalar values, including a tab as one character. Coordinates refer
to the validated snapshot; another process can observe a later file version.
Acceptance reads at most 4 MiB per location file and 64 MiB across the batch.

Viewer output flags, document stdin, frontend sockets and multiple directory
operands are rejected. Use `./pick` or `-- pick` to view a file named `pick`.
#### Bash completion

Source the Bash wrapper after any existing fzfx/fzf completion setup. It binds
Alt-/ in Emacs editing mode and runs the picker directly in the terminal:

```sh
# Test the checkout's binary and wrapper in this shell.
export PERE_PICK_COMMAND="$HOME/src/peregrine/target/debug/pere"
source "$HOME/src/peregrine/shell/bash-completion.bash"
```

Type a command and partial argument, such as `emacs src/cli`, then press Alt-/.
The picker starts from the shell's current directory with that partial word as
its query. `Tab` collects targets; `Enter` inserts Bash-quoted arguments and
returns to the prompt without running the command. Cancellation or errors leave
the command line unchanged. Text after the cursor survives; when the cursor is
inside a word, a separator keeps its remaining text from becoming part of a
selected filename.

Bare words search the shell’s current directory. For a `~/`, absolute or
relative path seed, the picker starts in the longest existing directory prefix
and keeps the full remaining text as its query, including any slashes or a
trailing slash. If no typed directory component exists, a relative seed starts
from the shell’s current directory and remains whole as the query. For example,
`sr/tu/bu/` remains the query from the current directory when `sr/` does not
exist; if `src/` exists for `src/tu/bu/`, the picker starts there with `tu/bu/`.
Inside a brace list such as `src/directory/{summary.rs,q}`, completion uses
`src/directory` and the active item text before the cursor (`q`, or empty after
the comma). It preserves earlier items and inserts multiple picks as comma-separated
items within the same braces.

The wrapper requests all three result types explicitly. File, directory and
location paths under the shell's current directory are inserted relative to
that directory, including when it is under HOME. The exact current directory is
inserted as `.` and leading-dash names begin with `./`. Other paths under HOME
are inserted as `~/…`, with a shell-quoted suffix and an expandable tilde; the
home directory itself is inserted as `~/`. It passes directories as directory
arguments and retains each typed location as `file:line:column`.
Order and duplicates survive, and a filename ending in `:3:7` remains a filename.
On a simple `file:line` or `file:line:column` seed, Alt-/ resumes the file
preview at that position; Enter retains it until you edit the query or move
the selection. An existing complete filename takes precedence over a numeric
suffix, followed by the longest existing file prefix.
For paths outside both the shell's current directory and HOME, supported `$VAR/`
and `${VAR}/` prefixes remain variable expressions, with quoted expansion.
Arguments of directory commands (`cd`, `pushd`, `rmdir`, `mkdir`, `z`) use the
same picker with only directories collectable (`--types directory`).
Command names, flags, variable completion and quoted or complex shell contexts
delegate to `fzf_bash_completion` when it is available; otherwise they leave the
line alone.

For an independent path array, use:

```sh
if pere_pick_files . --query '#WorkerPermit'; then
    printf '%s\n' "${PERE_PICK_FILES[@]}"
fi
```

`PERE_PICK_FILES` contains raw absolute paths as separate Bash array elements;
this explicit array action converts locations to their containing files.
Direct Alt-/ completion requests `--height auto`. Bash erases the editing row
before it runs the binding, so the wrapper redraws the pending command as
`> COMMAND` on that row and the list opens below it, as fzfx does; after
picking, Readline redraws its prompt and editable line once. The explicit array action keeps full-screen presentation unless you pass `--height`.
The array action uses the regular `pere pick` project-root default when no directory
is supplied. The wrapper needs Bash 4.4 or newer and Python 3; `PERE_PICK_COMMAND`
selects the executable (default `pere`), and `PERE_PICK_PYTHON` selects Python.
The Nix package installs the sourced wrapper under
`share/peregrine/shell/bash-completion.bash` and supplies its Python default.
Normal outcomes remove private temporary result files; forcibly terminating the
shell can leave its private temporary directory.

#### Bash directory jumps

Source the directory-jump integration after `zoxide init` to replace `zi` and
bind `M-z` in Bash's Emacs Readline map:

```sh
source "$HOME/src/peregrine/shell/bash-zoxide.bash"
```

`zi [QUERY ...]` starts `pere zoxide`; query words filter the zoxide choices,
and a query starting `/`, `~/`, `./` or `../` lists that directory instead.
Enter on a focused entry accepts it and changes the calling shell's directory;
`M-RET` opens its listing first, to reach a directory zoxide has not indexed.
`M-z` opens the same picker. Bash cannot redraw its prompt from a `bind -x`
function, so the key is a Readline macro: after an accepted jump Bash runs a
generated ` _pere_cd` line (shown once, removed from history with
`history -d` whatever `HISTCONTROL` is), draws a fresh prompt in the new
directory (`PS1`, `PROMPT_COMMAND` and zoxide's hook run) and restores your
pending command line and cursor. Cancellation runs nothing and leaves the line,
prompt and directory unchanged. To bind another key, call
`_pere_zoxide_bind '\e`'` after sourcing; do not bind a function with `bind -x`.
Missing or unavailable destinations report an error without changing directory.

The wrapper shares the completion integration's typed result decoder and
`PERE_PICK_COMMAND` / `PERE_PICK_PYTHON` settings. It accepts exactly one directory
result, including paths containing spaces or shell metacharacters. Paths are
passed directly to `cd`, without evaluating shell text. The Nix package installs
this wrapper under `share/peregrine/shell/bash-zoxide.bash`; source that installed
path when using the package. Installation does not edit your shell configuration.

#### Tmux file insertion

`pere-tmux-pick` runs a viewer session (`pere --result-file`, see
[Session results](#session-results)) in a tmux popup and inserts its selections into
the captured pane without pressing Enter. Bind it with:

```tmux
bind-key "@" run-shell -b 'pere-tmux-pick --pane "#{pane_id}"'
```

The session starts in the pane directory by default; `--cwd DIR` supplies an
application-aware directory. A simple partial path before the cursor opens the
listing on that word's longest existing directory with the rest of the word as
the listing query, and the insertion replaces that whole word. A `FILE:LINE` or
`FILE:LINE:COLUMN` word naming an existing file opens that file at that position
instead, as `pere FILE:LINE` does (see [Jump targets](#jump-targets)). Browse and read
as in any session; `Tab` in the listing and `S` in a file select files,
directories and positions. Ending the session with `x q` (or `q` on the last
buffer) inserts the selections; `M-q` (or `Q`) does the same: the popup never
inserts the session's directory and never changes the shell's directory. Ending it
with nothing selected inserts the listing's focused row or the file being read
instead (see [Session results](#session-results)). Paths
under the pane directory are inserted relative to it (the directory itself as
`.`), other paths stay absolute, positions keep `:line:column` (a position whose
file changed since it was selected keeps its selected coordinates), and each
word is shell-quoted. It adds `@` for Claude, Codex and Gemini processes on the
pane TTY, or when the original token starts with `@`. Copy-mode exits only
after an insertion. A cancel (`Esc` or `C-g` in the listing, `C-M-g`), a
session that fails or is killed, an invalid result, an exit with nothing to
insert, a missing pane or a changed pane snapshot insert nothing. Control
characters and payloads over 32 KiB are rejected. The popup has a rounded
frame titled "Insert file(s)"; it fills clients below 220 columns and uses 90%
of larger clients.

Use this at a simple word boundary in a shell or AI prompt. Arbitrary quoted
commands and application-specific editing syntax are not parsed. It requires
tmux and the native viewer; the launcher and popup do not start Python. The Nix
package installs `pere-tmux-pick` alongside `pere`. From a checkout, use
`pere tmux-pick` with the same options or put `shell/tmux-pick` on your command path.
The popup runs the same `pere` executable; the result file lives in a private
temporary directory removed when the popup closes. Bash completion and
directory-jump wrappers keep using `pere pick` and their Python decoder.

#### Multiple files

`pere first.org second.md code.rs` displays and focuses the first file before
opening the others as buffers in the background. The initial `x b` list follows
the argument order; duplicate paths, including aliases for the same file, open
once. Explicit files in ignored directories remain in the buffer list.
The window retains up to 100 distinct buffers, including the first file;
extra arguments beyond that limit are skipped and reported in the echo area.
Background loading keeps the first file ready for navigation. Once the
extra files open, the echo area pulses `other files opened in bg`, followed by
filenames when they fit. When arguments exceed the limit, the skipped-file
notice remains in place instead. Failed extra files are reported in the echo
area and `*log*`; the other files continue opening.

Multiple files need the interactive viewer. They cannot be combined with stdin,
`--print`, `--plain`, `--pretty`, `--tree` or `--bench`. A first directory is an
error; directories among the extra arguments are reported as failed file opens.
`--jump`, `--search` and `--zoom` apply to the first file.

#### Standard input

`-` as the file, or `--stdin` alone, reads standard input as a buffer with no file,
named `*stdin*`:

```sh
some-command | pere - --cwd ~/notes --mime text/markdown
some-command | pere --stdin --plain
git show HEAD:notes/a.org | pere --stdin --as notes/a.org
```

| Option                  | Meaning                                                                    |
|-------------------------+----------------------------------------------------------------------------|
| `--stdin`               | The same as `-` as the file; it cannot be combined with another file       |
| `--cwd DIR`             | The directory relative links and the file pickers start from (default: the |
|                         | current directory)                                                         |
| `--mime TYPE`           | The document type (default: `text/x-org`): a MIME type or a short name     |
| `--name NAME`           | The buffer's name, shown wherever `*stdin*` would be: the modeline, `x b`, |
|                         | the marks and the header                                                   |
| `--source-context PATH` | Original-document context for native queries (see Native Org queries)      |
| `--as PATH`             | Treat the text as the file PATH: its name picks the type, its directory is |
|                         | where relative links resolve, its base name is the buffer's name           |

`--cwd`, `--mime` and `--name` win over what `--as` gives. The buffer never takes
PATH itself as its path, so a link to the real PATH still reads the file on disk.
`--name` only renames the buffer: nothing is added to the text or to printed
output, so a document that wants a title carries its own `#+TITLE:`.

The MIME types, each mapped by the mode loader to the major mode a file of that
kind gets: `text/x-org`, `text/org`, `text/markdown`, `text/x-markdown`,
`text/plain`, and the source types `text/x-rust`, `text/x-python`,
`text/javascript`, `text/typescript`, `text/x-go`, `application/json`,
`application/toml`, `application/yaml`, `text/yaml` and `text/x-emacs-lisp`,
with a few aliases; parameters such
as `; charset=utf-8` are ignored. The short names are each mode's name without
`-mode` (`org`, `markdown`, `text`, `rust`, `python`, `emacs-lisp`) and every file
extension the mode loader maps to a mode (`md`, `txt`, `rs`, `py`, `ts`), in any
case. An unknown type is an error that lists both forms. `--cwd`, `--mime`,
`--name`, `--as` and `--source-context` need `-` or `--stdin`. `--print`,
`--plain`, `--pretty`, `--tree` and the viewer all take it; in the viewer keys come from
`/dev/tty`. `q` returns to the stdin buffer like any buffer, but `M-RET` (editor)
and `x i` (file information) say there is no file.

Printed output of stdin text, like that of a file, is exactly the rendered text: no name line.

#### Controller resources

A parent process can supply read-only resources over an inherited Unix socket
using `--frontend-fd FD URI` in the interactive viewer. This entry point takes
one initial URI; the controller opens additional buffers after initialization.
Printed output, jump/zoom/search and width/fill flags are unavailable on this
entry point. The controller registers its URI schemes during the
handshake; pere uses the supplied content and mode metadata through its ordinary
buffer loading path. Its first frame shows the loaded resource; the internal
startup buffer is never displayed. Initialization times out after ten seconds,
and an initial load failure exits with an error after restoring the terminal.
Resource addresses do not require a filesystem mount.

The card CLI provides this launcher:

```sh
c fs view cards:C252 cards:waiting/
```

`cards:C252` opens the same card as `cards:C252/index.org`. There is no lane
prefix. Card reports and directory views use the same backend as `c fs mount`,
which optionally exposes a read-only FUSE filesystem. Changes to cards still go
through `c`.

Provider refreshes use the shared [reload behavior](#reloading-files). Retained
snapshots remain readable after the controller disconnects, but fresh requests
require a live provider.

A controller that exclusively owns and counts the terminal input stream can
declare `owns_pty_input` during initialization and use `ui.frame_barrier` to
observe completion of an exact byte prefix. The request names the session,
connection, frame, input epoch and byte position, with a timeout and optional
terminal dimensions. It succeeds only after foreground work and an accepted
terminal image are ready. The reply identifies that image and its output byte
position. Later input supersedes the request; cancellation, loss of terminal
ownership, output failure and timeouts do not produce a completion result.
Controllers must count every terminal input byte and wait for the reply before
writing more. Sessions without the ordered listener do not offer this capability.

#### Jump targets

Open a physical source location with `pere FILE:LINE` or `pere FILE:LINE:COLUMN`,
for example `pere docs/context/background-work.org:396:19`. Lines and columns are
one-based; columns count Unicode characters rather than screen cells. A missing
column means column 1, and positions beyond the source clamp to its end.
An existing complete filename takes precedence over numeric suffixes; otherwise
the longest existing file prefix is used. Only the first file supplies a startup
location. Explicit `--jump` or `--search` takes precedence. Printed and tree
output use the file path and ignore the implicit location. A location without
prepared source correspondence reports an error; empty Org and Markdown files
currently have no such boundary and can be opened without the suffix.

`--jump` accepts a raw source line, `line:`, `id:`, an `org:...` ID, `heading:`,
or a `<<named target>>`.

An ID in the file's own property drawer, before the first heading (an org-roam
file node), names the whole file. Heading matching uses [search terms](#searching) against
the title the outline shows (without tags or priority) and its TODO keyword,
including keywords the file declares on `#+TODO:` lines, with `*`, `**`, `>**`,
or `<***` after `heading:` to constrain depth. A named target inside a source or
example block, or a `<<<radio>>>` target, does not match.

`pere peek TARGET [FILE] [OPTIONS]` is shorthand for `pere FILE --zoom --jump TARGET`.
The target comes first and uses the same forms as `--jump`; one file, directory,
or explicit stdin input (`-` or `--stdin`) may follow. With terminal stdout it
opens the viewer; when piped or redirected it prints plain output. `--print`,
`--plain` and `--pretty` keep their usual meanings. Use `pere ./peek` or
`pere -- peek` to open a file literally named `peek`.

Peek and `--zoom` narrow a source file to one outline symbol, in the viewer and
in printed output alike. A name selects a symbol as the outline names it
(`outer/inner` for a nested one); a line selects the innermost symbol containing
it. Either prints exactly that symbol's lines, and `--tree` with `--zoom` prints
only its subtree:

```sh
pere peek outer/inner src/lib.rs --plain   # the nested function inner
pere src/lib.rs --zoom --jump 42           # the innermost symbol around line 42
pere peek 42 src/lib.rs --tree             # that symbol's subtree of the outline
```

A line inside no symbol (a blank line or comment between declarations, or the
text before the first one) is an error that names the line, as a line before
the first heading is in a document; the file does not open or print whole. A
file whose type has no outline reports that source narrowing is unavailable.

Only an Org ID target may omit the input: `pere peek id:org:example` searches from
the nearest Git root above the current directory, including the current directory
itself. Outside Git it searches below the current directory. An explicit directory
limits the search to that directory, including when called from a repository
subdirectory. Duplicate IDs use the preference and warning rules below.

#### Org ID lookup

When given a directory and an ID target, the CLI uses `rg` to find the owning
`.org` file, including hidden and ignored files and any case of the extension,
and verifies the ID. `id:` links to another file use the same lookup below the
linking file's repository root.

When several files hold the ID, a file tracked by Git in the repository holding
the search directory is canonical: if exactly one copy is tracked, it opens with
no warning, so ignored and untracked copies and copies in other worktrees never
get in the way. Otherwise the preferred copy among the tracked ones (or among
all, when none is tracked) opens: first a path with no hidden directory below
the search directory, then the one with the fewest directories, then path order.

A warning naming the opened file and the number of files holding the ID goes to
stderr for `--print` (the exit status stays 0), and to the echo area on the
first frame for `--jump` in the viewer and for a followed link, with the full
list in `*log*`. An ID that no file holds is an error.

### C-card work packets

The `c` tool loads cards as org work packets. On a TTY it sends them
to `pere -`; `--plain`/`--print`, default without TTY, writes leaner org
text, and `--pretty` explicitly selects rich viewing. Packets include
scope, the current task, notes and bounded linked context, with
bookkeeping drawers hidden. Additional files have foldable linked
headings, and section line labels link to the source Org IDs. Bare `c`
runs `c list`; `c 230`/show-brief loads a bounded packet, while `c show-full 230`
opens the complete card.  When `index.org` has fewer than
50 lines, `show-brief` shows all its content, including completed
tasks, without expanding linked context. Bookkeeping stays hidden.
Generated stdin views pass `--name`, so the buffer is named for the
command, such as `*c list*` or `*c peek*`. Full card views retain
their filenames.  `c list` and `c next` include the ranked list from
`sequence.org`, preserving its titles and dependency notes. This
section sits outside card limits and state filters, with a link to the
sequence document in rich views.

`c stamp FILE...` adds missing `ID` and `ADDED` properties with IDs from
`uuidgen --time-v7`. `c todo FILE ID STATE` changes a content heading and logs
the observed caller provenance, without requiring Emacs.

`c peek` accepts raw UUIDs, `org:UUID`, and `id:org:UUID`, plus `CUSTOM_ID`
names (bare, `#name`, or `custom-id:name`). Peek shows the file at level 1,
then the target's parent headings and body at their source levels plus one.

```sh
c show-brief 230 231
c show-full 230
c peek id:... # or custom-id:example
c next # minimal for less tokens
c list # more details and done also
```

`c status` shows lane counts and five next cards; `c check` validates the lane.
Listing limits default to 200 in the rich view and 20 in plain output. The
[card workflow](../agentic-workflow/ORG-CARDS.org) documents provenance, clocks
and the other commands.

### Native Org queries

An `pere-query` dynamic block displays matching local Org entries as a table,
list or bounded include. File loading, previews and print output use the same
prepared result. Stored block output is replaced in memory; source files remain
unchanged. Other dynamic-block names keep their stored output.

```org
#+BEGIN: pere-query :scope project :entries files :query "(contains GROUPS $CARD_ID)" :format table :columns "@title,CARD_ID,TODO_STATE" :sort "CARD_PRIORITY,@title" :limit 50
#+END:
```

| Option      | Values and default                                          |
|-------------|-------------------------------------------------------------|
| `:scope`    | `file` (default), `project`, or a quoted relative directory |
| `:entries`  | `headings` (default) or `files`                             |
| `:metadata` | `meta` (default) or `none` for file properties alone        |
| `:query`    | Required data expression                                    |
| `:format`   | `table` (default), `list` or `include`                      |
| `:columns`  | Comma-separated fields; default `@title`                    |
| `:sort`     | Comma-separated fields; default `@path,@line:number`        |
| `:group`    | Optional field whose values label groups                    |
| `:limit`    | Result limit from 1 to 1,000; default 100                   |

Expressions are `(= FIELD "value")`, `(!= FIELD "value")`,
`(contains FIELD "token")`, `(exists FIELD)`, `(not EXPR)`,
`(and EXPR EXPR...)` or `(or EXPR EXPR...)`. Values may be `$PROPERTY`,
read from the loaded containing document. Property names ignore ASCII case;
values compare exactly. `contains` compares complete whitespace-separated tokens:
`C14` matches `C9 C14`, but never `C140` or `C14,C9`. Missing properties make
comparisons false; `exists` also recognizes an empty property. Expressions
execute no Lisp, shell commands or custom functions.

Fields include properties and `@title`, `@path`, `@line`, `@todo` and `@tags`.
Heading properties come from that heading's own drawer. File records merge file
properties with one top-level `meta` or `COMMENT meta` drawer, unless
`:metadata none` is given. Duplicate properties and multiple metadata headings
are errors. Headings titled exactly `COMMENT` or beginning with `COMMENT `
and all their descendants supply no heading records. Hidden metadata can be
queried; file result titles link to the first visible heading, or the start of
the file when none exists. Literal examples and stored dynamic-block output
supply no records.

Prefix a sort field with `-` for descending order and append `:number` for signed
integer ordering; `:text` is the default and preserves A/B/C priorities. Missing
values sort last. A present non-number in a numeric sort is an error. Groups sort
by text before the requested sort, and limits apply after sorting. Limited results
show a truncation notice. Empty results show `No matches`; block errors display a
`Query error` diagnostic in the result, rather than masquerading as an empty set.
For printed and tree output, initial block diagnostics also go to stderr and cause a nonzero exit.

Directory scopes require `rg` and use the file picker's ignore rules. Evaluation
is bounded by 10,000 files, 64 MiB of input, 4 MiB per queried file, 100,000
records, 64 blocks per host, 16 KiB per header, 32 columns and 1 MiB of generated
output. Includes additionally limit each block to 20 entries, 2,000 source lines
and 256 KiB. They retain original relative-link bases and immutable source
snapshots. Reindented heading prefixes point to their original heading; unchanged
text maps to exact source bytes. Host cycles are errors and nested included
queries display a suppression diagnostic.

Resizing, folding and scrolling reuse prepared content. An active query buffer
checks member stamps and directory membership every two seconds on a worker.
Changed dependencies reevaluate against the retained host snapshot; they never
replace the loaded host text from disk. Errors keep the last usable results.

`M-x update-mode-content` (`core/update-mode-content`) forces the current mode's
derived-content update, including queries whose dependency stamps are unchanged.
It reports when the mode does not support updates or has no active derived content.
A reload (`C-l` on the `(stale)` notice, or `M-x reload-buffer`) rereads the host
file and reevaluates its queries. Both paths preserve usable
window state; a ready dependency update waits while publication is temporarily
ineligible, such as during another buffer's preview.

Native queries in stdin require `--source-context PATH`, naming a JSON sidecar:

```json
{"version":1,"document":"/absolute/path/to/original.org"}
```

The sidecar identifies one original containing document for every native query
block in the packet. Its metadata supplies variables such as `$CARD_ID`, and its
directory supplies query scopes. The sidecar is limited to 16 KiB and the original
document to 4 MiB; malformed, relative, missing or ambiguous context is rejected.
Packets combining blocks from different original documents need a future context
format and are outside version 1.

The viewer retains separate immutable packet and original snapshots. Automatic
and forced updates retain both, even if the original changes or disappears on
disk. Packet links still use `--cwd` or `--as`; packet positions do not become
original-file coordinates. Included rows retain their member-file origins.
`C-l` recenters stdin without rereading either input. Ordinary stdin, including
literal query examples, needs no context.

Initial preparation errors remain visible in the output. Printed and tree output
also writes these errors to stderr and exits nonzero; an empty result succeeds.
The viewer reports each canonical preparation's messages once in the echo area
and message log, including when attached windows share that preparation.

### Displaying file contents

Terminal control characters and invalid UTF-8 bytes in file contents, file
names, outline labels and tool messages are shown as `?` and never reach the
terminal as escape sequences. That includes a carriage return that does not end
a line, so later text cannot overwrite earlier text. Bidi override and isolate
characters show as `�` in file contents and as `?` in labels.

A file is refused as binary only when its first 8 KiB holds a NUL byte or a
UTF-16 byte order mark, is more than a tenth invalid UTF-8, or is more than half
control characters; any other file opens with its stray bytes shown as `?`. A
tab in a file name or label shows as a space; tabs in file contents expand to
the next 4-column stop.

#### Reflow

Org and Markdown paragraphs and list items reflow to 80 columns by default,
capped at the available screen width. A list item's lines join into one
paragraph that wraps under the item's text. In Org, text indented past the
bullet remains in the item, including paragraphs after a blank line or nested
element. Tabs in indentation advance to four-column stops. A `\\` line break
starts a new row.
Set another default in `config.toml` (the file described under Source wrapping
settings), from 20 to 500:

```toml
[fill]
column = 100
```

Source blocks and tables keep
their own viewport-based layout. When a table cannot fit even its borders and
one cell per column, its rows are clipped at the right edge instead of wrapping
into invisible columns. This also applies to printed tables at `--width`.

An Org table under `#+attr_pere: :key-column t` lists keys in its first column,
as the tables of `*help*` do. On a narrow frame that column yields to the last
one: the last column keeps a readable width, and the first column narrows to a
minimum within which its long entries wrap. On a wide frame the table lays out
as any other. Other properties may share the line, and `:key-column nil` turns
it off.

Framed Org block content wraps inside its frame. The `↪` continuation sigil
has one separating space; if a source space falls at the wrap boundary, that
space supplies the gap instead of adding a second one.

Calendar timestamps such as `[2026-09-29 Tue 13:00]` stay together when they
fit a row, including active dates, repeaters and ranges. A timestamp wider
than the available row breaks at the edge so all of its text remains visible.

A buffer can have a fill column of its own, as an Emacs buffer-local
`fill-column`. The commands change only the buffer on screen, in every window
that shows it; other buffers keep theirs, and the buffer keeps its value while
you switch away and back, and across a reload. The window reflows at once and
point stays on its text. Rows still never wrap wider than the window, so a
column past the window width only changes the echo.

A file can set its own fill column as Emacs reads it, in a first-line
`-*- fill-column: 72 -*-` cookie (second line after a shebang) or a trailing
`Local Variables:` block's `fill-column:` entry; the block wins when both set
it. It must be a whole number from 20 to 500; any other value is ignored with
a note in `*log*`. The file's value replaces the default for that buffer and
is read again on reload; `core/set-fill-column` still overrides it, and
`core/fill-column-reset` returns to it. Link previews of the file use it too.

The commands have no key; run them with `M-x`:

| Command                  | Effect                                                                                               |
|--------------------------|------------------------------------------------------------------------------------------------------|
| `core/set-fill-column`   | Ask for the column in the minibuffer, starting from the current one (20 to 500, clamped with a note) |
| `core/fill-column-reset` | Back to the file's own column, else the default (80 or `fill.column`)                               |

Org paragraph reflow keeps an incidental numbered marker such as `1.` with its
preceding word when they fit, so a continuation does not look like a new list
item. Actual list markers and indentation keep their usual behavior.

As in Org, a headline line always starts a heading, even inside a `#+begin_`
block, and a block with no `#+end_` line before the next heading shows as plain
text. Inside a block, the comma Org uses to quote a `*` or `#+` line is not
shown.

#### Source wrapping settings

Source buffers inherit the global wrapping style until a command sets a
buffer-local override, as in Emacs. Run these commands with `M-x`; they have no
default key binding:

| Command                 | Effect                                                       |
|-------------------------|--------------------------------------------------------------|
| `core/toggle-line-wrap`  | Toggle wrapping for this buffer, remembering its active style |
| `core/line-wrap-reset`   | Clear the buffer override and inherit the global style        |

Each command affects every window showing the buffer. Set the global default
in `config.toml` beside `faces.toml`, in `$XDG_CONFIG_HOME/peregrine` or
`~/.config/peregrine`:

```toml
[source]
line-wrap-style = "indented"
```

`line-wrap-style` selects the wrapping implementation. `"indented"` is the
default: word wrapping with indentation-aware continuation rows. `"character"`
wraps at the last whole displayed character that fits, without continuation
indentation. `"off"` uses truncation and horizontal scrolling. These choices also
apply to source previews. An invalid value keeps the default and reports a
warning in `*log*`. Org and Markdown paragraph filling uses the separate
fill-column settings above.

### Org and Markdown rendering

#### Org inline markup

Org inline markup follows these Emacs settings (`org-hide-emphasis-markers
t`, `/` removed from `org-emphasis-alist`, backtick fontification,
`org-use-sub-superscripts '{}` and `org-pretty-entities t`):

- Emphasis markers (`*bold*`, `=verbatim=`, `~code~`, `_underline_`,
  `+strike+`) are hidden: `*bold*` shows as a bold `bold`, in headings,
  tables and link labels too, and wrapping, table columns, search and links
  follow the shown text. A theme that sets `hide-emphasis-markers = false`
  (see [Faces and colours](#faces-and-colours)) shows them, in a very dark
  grey, with the text between them in its face.
- `/text/` is plain text with its slashes, never italic; markup that overlaps
  such a span, as `/a *b/ c*`, keeps its emphasis. Text inside code and
  verbatim, such as `~a *b* c~`, keeps every character.
- `` `code` `` in a paragraph or list item shows in the code face, its
  backticks markers like the ones above. Backticks in headings, table cells,
  fixed-width lines and blocks, and spans that hold a link, stay plain.
- `x_1` stays literal. `x_{12}` and `y^{2}` show as subscript and
  superscript characters (`x₁₂`, `y²`) when every character has one;
  otherwise the braced content shows without its braces in a subscript or
  superscript colour.
- Entities such as `\alpha`, `\to` or `\alpha{}` show as their glyphs (`α`,
  `→`).

#### Markdown

Markdown keeps its own rendering: none of the rules above, except that its
emphasis markers and code span backticks follow `hide-emphasis-markers` too.
Markdown is shown through an Org projection. Code fences, indented code and
YAML or TOML front matter are shown as boxes, and their contents stay literal
even when they look like Org.

GitHub tables are shown as tables; a table in a block quote stays quote text; a
table needs its delimiter row. A wrapped line of a block quote repeats its `>`
markers on every row, with a list item's text hanging after them. Prose lines
that Org would read as a keyword, drawer, fixed-width line or table row (`#+...`, `:NAME:`, `: text`, a lone
`| x |` line) stay literal.

HTML comments (`<!-- ... -->`) show as typed in the dim comment face, as Org shows
its `#` comment lines. A comment block keeps one row per source line, whatever it
holds; a comment inside a paragraph stays in the paragraph's flow.

Inline code shows as typed in the code face, with no targets, math or emphasis
inside it; file paths and commit hashes can link. Its backticks (and the space that pads the code when
both ends have one) are markers, hidden unless the theme shows markers. A backslash escape (`\*`, `\$`, `\[`) shows the character without the
backslash (`--plain` keeps the backslash) and without any Org meaning.
Code and escapes stay literal in heading titles, the tree, heading search,
and breadcrumbs, and inside Markdown link labels. Link labels and heading
titles show normalized code text without backtick fences. An escaped pipe
inside a link label stays within its table cell.

Emphasis follows Markdown: `*italic*` and `_italic_` are italic, `**bold**` and `__bold__` bold,
`***both***` bold italic and `~~strike~~` struck. The Org markup characters `/`, `+`, `=`, `~`,
`_` and `*` elsewhere in prose are plain text (`/usr/local/`, `+plus+` and `=eq=` stay as typed).
With the theme's markers shown, emphasis shows Org's markers (`/it/`, `*bold*`, `+s+`). Emphasis that
Org's rules cannot style (a marker touching a letter or a quote, or text broken across source lines)
stays as typed, delimiters included; `--plain` keeps every Markdown marker as typed. Other Org
markup in prose is still interpreted: `[[...]]` links and `$...$` math.
Markdown heading links use GitHub's anchors, including `-1`, `-2` for repeated
headings. When heading IDs collide, links land on the first matching heading.
A multiline heading's anchor joins its lines without a separator, as GitHub
does. A bracket link inside a heading keeps its label and behaves like a body
link, including its styling, hover and activation.

Markdown headings and fenced blocks retain their raw source line numbers;
Markdown links to local headings, other files, and source files use the same
in-app navigation. A Markdown link or backticked path made only of dots (`.`,
`..`, `...`, with or without a trailing `/`) is plain text, not a link.
Destinations with a CommonMark absolute URI scheme keep their URL and fragment:
2–32 ASCII characters before `:`, starting with a letter and then using letters,
digits, `+`, `.` or `-`. Other colon paths are relative files.
Paths link through explicit Markdown links or backticks around existing files;
bare relative paths in prose, such as ./x.md, stay plain text.

#### Headings

Headings show their TODO keyword, `[#A]` priority and `:tags:`. Each level has
a bullet that loses weight with depth (`● ● ○ ◦ ·`, level 1 bold), whatever the heading's
keyword. A heading wider
than the window wraps with a hanging indent under its title (at most a third of
the width), the tags stay after the title text, and a word wider than a row,
such as a long file path, breaks at the row edge (in a paragraph or a list
item too), so all of it can be read.
Nesting indents a heading and its body one column per level, up to a third of
the width; deeper levels keep their bullet but no more indent. The header
breadcrumb drops middle ancestors before it shortens the first or the current
heading's name. Embedded links in an Org breadcrumb keep their own clickable
targets; clicking the surrounding heading label visits that heading. Hidden
link text and an elision marker do not follow a link. Document body, header and
tree links use `core/mouse-follow-link`; Alt-click opens the target in the editor.
Resolution and editor waits run in cancellable background work; new input can
cancel a pending wait.

The outline tree's synthetic `Front Matter` entry never appears in the header
breadcrumb. An actual heading named `Front Matter` keeps its ordinary breadcrumb.
There is no header row until you scroll past the opening line of the first
heading or symbol that is not Front Matter, including all its wrapped rows;
until then its space belongs to contents, even when the file starts with that heading or symbol, and a file
without any never shows one. Once you scroll past it, the header covers the top
contents row; the rows below keep their screen positions. Scrolling back up to
that line reveals the covered row. Further down, empty headers keep their row.
A narrowed window follows the same rule from its own heading or symbol.

Keywords declared on a `#+TODO:`, `#+SEQ_TODO:` or `#+TYP_TODO:` line are
recognized alongside the built-in TODO, STARTED, WAITING, DONE and CANCELLED,
throughout the file: a `--zoom` section or a jump into a large file shows them
even when the declaring line lies outside it. A
level-1 heading titled `meta`, `COMMENT` subtrees and `#+` keyword lines are
hidden until drawers are shown (`d` in Org mode).

Three `M-x` commands change how every buffer of the session shows its headings;
all start off, and `--print` always shows the headings that way. `--tree`
always prints the IDs:

- `M-x org-toggle-level-numbers` shows the level in faint subscript digits
  after the bullet (`●₁`, `●₂`), or hides it again.
- `M-x org-cycle-keyword-markers` cycles the TODO keyword's marker: off, beside
  the keyword (`☐ TODO`), then instead of it (`☐`, in the keyword's colour).
  The tree companion and its search labels use the same marker setting as contents.
  The markers are `☐` TODO, `◧` STARTED, `⧗` WAITING, `☑` DONE and `☒`
  CANCELLED; a `#+TODO:` word takes `☐` or `☑` by its side of the `|`. A
  keyword a buffer colours itself, such as a `*log*` level, has no marker.
- `M-x outline-toggle-ids` shows each heading's Org ID after its title in the
  heading tree (`t`), in the `outline-id` face, or hides it again. The tree
  starts without IDs; `--tree` always prints them. The tree search (`C-s`
  in the tree) matches the rows as drawn, so it finds an ID only while IDs
  are shown.

#### Title row

An Org view shows the document's `#+TITLE` line as a `Title:` row above the
contents: the keyword relabelled, and the title's links and inline markup
rendered as the same text renders in the body. A title wider than the window
wraps under its text. The row is left out when the first heading already
contains the title, ignoring case, and when the view starts partway into the
file. The cursor, search and clicks reach every letter of the row, a link in
the title is followed like any other, and a newly opened view puts the cursor on
the first row.

Plain and `--pretty` output are the rendered buffer and nothing else: they start
with the same row and print no path line, title line or leading blank line.

Org buffers with a top-level `meta` or `COMMENT meta` heading whose property drawer
contains `CARD_ID` automatically enable the buffer-local `core/card-mode`.
If that same drawer supplies `TODO_STATE`, the title row shows the state before
its text, as the drawer has it, in the standard TODO keyword color. Unknown
states remain uncolored. Reloads update the state and remove card mode when
`CARD_ID` disappears. Filenames do not activate card mode, and ordinary Org
titles remain unchanged.

When that drawer also sets `GROUPS` or `DEPENDS_ON` (card IDs separated by
commas or spaces), `Groups:` and `Depends on:` rows follow the `Title:` row.
They show a copy of the drawer's text: the key relabelled, and the value as typed,
except that spaces between two card IDs read as `, `. Each card ID is a link
to the sibling card file `../C<ID>/index.org`, followed with Enter or a click
like any other link; other words show without a link. The cursor, search and
clicks reach every letter and ID on these rows, so Enter follows the ID at
point, and a row too wide for the window wraps. The rows also lead plain and
`--pretty` output, `--plain` included.

The `Title:`, `Groups:` and `Depends on:` rows are the buffer's own copy of the
`#+TITLE` line and drawer values. With `d` on, the raw line and drawer show
below them as separate text: motion, search, clicks and marks treat the two
as unrelated, and search counts both. Turning `d` off with point on raw text
that a row repeats moves point to the same place on that row, and turning `d`
straight back on returns it. A link or jump to the `#+TITLE` line lands on the
raw line with `d` on and on the `Title:` row with `d` off. A reload keeps a
point on one of these rows on its row, or on the nearest remaining one when
its row is gone, and never turns `d` on.

### Help

`?` opens `*help*` from any buffer (Org, Markdown, source, a commit view or
`*log*`): every key binding with its command and what it does, generated from
the key bindings as Emacs's `describe-bindings` lists them. The keys of the
buffer it was opened from (its major mode and the modes that mode derives
from) come first, then a heading per area (movement, search, outline and
folds, links, buffers and files, marks, pickers and the minibuffer) with a key
table under each, and the mouse and the few keys the views read directly.

`*help*` is an Org buffer: it scrolls, searches, folds and shows its tree and
header like any other, and `q`, `ESC` or `C-g` goes back to the buffer it was
opened from; `?` on `*help*` stays there. `M-x describe-bindings` opens
`*help*` as `?` does.

Registered commands can supply a help group. They use the same binding tables
and section links as built-in commands; commands without a key show their `M-x`
invocation.

On a narrow frame, such as a phone, the key column of each table yields to the
descriptions as the key column of `M-x` does: the descriptions keep a readable
width, and long keys such as mouse bindings wrap within a narrower key column.

Its section links navigate within the same help buffer with Enter or a click.
Find-file from help starts in the directory where the viewer was launched,
even when the invoking file is elsewhere.

### Keys and modifiers

Keys match their modifiers exactly, as in Emacs: Shift, Ctrl or Alt with an
arrow, PageUp/PageDown, Home/End or Enter is a different key from the plain
one and does nothing in the document view unless it is bound, and `C-d` or
`C-q` is not `d` or `q`. Key releases and bare modifier presses from terminals
with the kitty keyboard protocol are ignored.

Terminals that send Alt as an ESC before the key work as Alt: an `ESC`
followed by a key within 10 ms is that key with Alt, and `ESC ESC [ C` is
`M-<right>` (Emacs's ESC prefix). A lone `ESC` stays `ESC` and acts 10 ms late;
its interaction statistics show that wait as its own `Esc wait` phase.

When the terminal closes (`SIGHUP`) or the viewer gets `SIGTERM`, it restores
the terminal, kills the child processes it started, and exits by that signal.

### Prefix keys

Pause after a prefix key to show which-key's next-key menu. Its aligned columns
show accepted keys and qualified command names; `+prefix` marks another prefix.
The menu covers lower screen rows without moving point or reflowing the file.
Its footer shows the active prefix and current page.

| Key      | Action while the prefix menu is visible |
|----------|-----------------------------------------|
| PageUp   | Previous page                           |
| PageDown | Next page                               |
| `C-h`    | Toggle command help in the menu         |
| `C-g`    | Cancel the pending prefix               |

A bound next key or an override binding takes priority over menu controls.
Completing a command, changing focus or entering a minibuffer closes the menu.

### Movement

| Key                       | Action                                                                |
|---------------------------|-----------------------------------------------------------------------|
| `j`, `k`                  | Move; in Org and Markdown `k` and `j` move by list item                 |
| `Down`, `Up`              | Move to the next or previous displayed row at the preferred column     |
| `Right`, `C-f`            | Move point forward one viewport cell                                  |
| `Left`, `C-b`             | Move point backward one viewport cell                                 |
| `C-<right>`, `C-<left>`    | Move forward or backward one displayed word                           |
| `C-a`, `C-e`              | Move to the beginning or end of the displayed row                      |
| `C-<down>`, `C-<up>`      | Move to the paragraph's end or start line (`M-}`, `M-{` too)          |
| Space                     | Scroll a page; point keeps its row on screen                           |
| `PageDown`                | Move point down half a page                                           |
| `PageUp`                  | Move point up half a page                                              |
| `l` or `n`, `h` or `p`     | Next and previous sibling heading (Org and Markdown)                   |
| `u`                       | The current heading, then its parent (Org and Markdown)                |
| `g s`, `g e`              | Jump to the start and end, leaving a mark                               |
| `M-x recenter-top-bottom` | Cycle the current line through the center, top and bottom, and repaint |

Paragraph motion follows Emacs: blank lines separate paragraphs, and in Org and
Markdown a heading line does too, so moving backward from the first line under a
heading lands on the separator before the heading's own line. From generated
metadata at the top, forward motion goes to the first body row when it has a
position, or uses the nearest visible body position otherwise; backward motion
stays put.
Holding the key repeats the motion; there are no numeric prefix arguments.

`M-x beginning-of-buffer` and `M-x end-of-buffer` run the same boundary commands
as `g s` and `g e`. In entry windows they select the first or last entry.

Point and marks retain their source content anchor through wrapping and resizing.
The focused contents cursor moves and targets the displayed cells. Concealed Org
syntax, including link targets and brackets, consumes no movement steps. Wide
characters and expanded tabs retain their individual cells; combining marks stay
with their painted cell. Borders and inserted decoration supply no point.

`C-a` and `C-e` address the row after wrapping and layout. In source buffers
with wrapping off, they reach the actual beginning or end of the source line
and scroll horizontally to reveal it. Wrapped source, Org and Markdown retain
displayed-row boundaries. Up and Down keep a preferred column relative to the
contents body, retaining it across shorter rows; horizontal movement starts a
new preference. Word movement uses displayed Unicode
letters, digits and underscore. In minibuffers, these keys keep their query editing
behavior. `C-f` and `C-b` are also available as `M-x forward-char` and
`M-x backward-char`. Plain Left and Right no longer fold entries.

Held Up and Down keys retain each row step while scrolling at the viewport edge.
Consecutive repeats can share a frame; changing direction or issuing another
command keeps its place in the input order. A held run that starts during a
document layout change resumes as the same run when the layout is ready.

When a visibility change hides point, the window temporarily uses a nearby visible
point. Revealing the content restores the original point if you have not moved in
between. Moving to another cell of the same wide character or tab also cancels that
restoration. Hiding and restoring point do not add marks.

A jump to a heading or symbol (a followed link, `M-t`, a mark from `r` or
`g m`, a match of the tree's search) places it the same way in every view:
in the middle of the window when the heading and everything under it fit,
raised only as far as the end of that subtree needs to show; otherwise one
fifth of the way down, so its start fills the window. Wrapped lines count as
the rows they take. `l`, `n`, `h`, `p` and `u` (sibling and parent headings or
symbols) place the window the same way, in documents, source views and trees.

`C-l` (`core/recenter-or-reload`) reloads a buffer that shows the `(stale)` notice, as
described under [Reloading files](#reloading-files), and otherwise recenters like
`recenter-top-bottom`: the current line goes to the middle, then the top, then the
bottom on repeated presses. Either way it repaints the whole screen, which also refreshes every tmux client showing
the pane; in a minibuffer or picker it keeps that menu's meaning. `C-l`, focus
returning to the terminal and any input after a size-change signal also ask the
terminal for its size, and redraw at that size when it changed (a tmux window
taken over by a client of another size).

### Search

| Key                       | Action                                                   |
|---------------------------|----------------------------------------------------------|
| `/`, `C-s`, `C-r`         | Text search                                              |
| `M-t`                     | Heading search (symbol search in source files)           |
| `TAB` in a text search    | Complete the word at the selected match                  |
| `TAB` in a heading search | Select the next result                                   |
| `M-x` in a search         | Run a named command while keeping the search's own state |

Text-search completion is also available as `M-x isearch-complete-word`.
Query editing and result selection follow the resolved command, including when
its binding changes.

In a narrowed subtree both searches cover only that subtree.

#### Searching

Every search and picker uses one shared query parser and matcher. Whitespace
separates conditions that must all match, in any order. `foo bar | baz` means
`foo AND (bar OR baz)`; adjacent alternatives join with `|`, with or without
spaces. A leading or trailing `|` is ignored while typing. There is no grouping
operator; parentheses in bare terms are literal text.

Bare terms match as literal substrings **or simple regex**. Simple regex supports
`.` (one non-newline character), `.*` (zero or more), `.?` (zero or one), and character
classes such as `[abc]`, `[a-z]` and `[^abc]`. Other regex punctuation stays
literal. For example, `foo.*bar` can match `foo bar` or the actual text
`foo.*bar`. An incomplete or invalid bare regex keeps its literal alternative.

Case is decided independently for each non-regex term: lowercase terms ignore
case; a term containing uppercase requires that case. `Foo bar` requires `Foo`
and allows `bar`, `Bar` or `BAR`. Explicit `/regex/` terms are case-sensitive
unless their flags request otherwise.

| Form             | Meaning                                    | Example                         |
|------------------|--------------------------------------------|---------------------------------|
| `term`           | Literal substring or simple regex          | `foo.?bar`                      |
| `'term`, `=term` | Forced literal substring                   | `=foo.*bar` matches punctuation |
| `'term'`         | Literal with nonword exterior neighbors    | `'word'` excludes `wording`     |
| `~term`          | Characters in order, allowing gaps         | `~ffl` matches `find-file`      |
| `!term`          | Exclude a literal substring                | `!tree`                         |
| `!~term`         | Exclude a fuzzy match                      | `!~ffl`                         |
| `^term`          | Literal prefix at the start of the text    | `^src`                          |
| `term$`          | Literal suffix at the end of the text      | `rs$`                           |
| `^term$`         | Whole text equals the literal              | `^README.md$`                   |
| `/pattern/`      | Explicit full regex in Rust/ripgrep syntax | `/foo(bar)+/`                   |
| `,term`          | Alphanumeric initials in order             | `,ff` matches `find-file`       |
| `&term`          | Match the candidate's annotation           | `&project` in `M-x`             |

Negation and annotation prefixes can wrap explicit styles: `!/error|panic/`
excludes either regex alternative, and `&~proj` matches annotation text fuzzily.
Explicit styles keep their meaning in every context. Find-file and directory
path searches additionally try word prefixes for bare terms: `fo-ba` matches
`foo-bar`. Other searches use the standard literal-or-simple-regex default.
The compiler takes these options explicitly; forced literals bypass them.

Escape spaces and query operators with a backslash: `two\ words` is one term,
`foo\|bar` searches for a literal pipe, and `\!important` includes the bang.
Forced literals still need token-separator escaping. `=term` aliases the
leading-apostrophe literal form; a trailing apostrophe after `=` stays literal.
Style prefixes alone are ignored while typing. At most 64 negation or annotation
prefixes may wrap one term. Suffix style markers and `%
character folding are not operators.

Bare character classes occupy one lexical term: escape whitespace and `|`
inside them, or use a raw regex such as `/[a|b]/` or `/[ ]/`.

Full regexes can contain spaces. Flags follow the closing slash: `i` ignores
case, `m` enables line anchors, `s` lets dot match newlines, and `x` ignores
unescaped regex whitespace. Escape a slash inside the body as `\/`.
`//` searches for two literal slashes; an unterminated regex is literal while
being edited. A closed invalid regex or unknown flag matches nothing; contents
search also reports the compilation error. Use a forced literal for slash-led
paths that could be read as regex, such as `=/src/main.rs`. Lookaround and
backreferences require PCRE2 and are not supported by this syntax.

Only `&` conditions inspect annotations; other conditions inspect text:

| Search                     | Text                                    | Annotation (`&`)                  |
| -------------------------- | --------------------------------------- | --------------------------------- |
| `M-x`                      | the command name (and `core/name`)      | its doc string                    |
| directory search           | the root-relative path                  | none                              |
| `find-project-file`, `x b` | the path                                | none                              |
| `r`, `g m`                 | the marked line                         | the file location and the heading |
| `M-t`, tree search         | the heading or symbol path (main parts) | none                              |
| `M-x load-theme`           | the theme name                          | its description                   |
| `M-x set-frame-rate`       | the policy (`none`, `auto`, `30`)       | what it does                      |
| `/`, `C-s`, `C-r`          | each line                               | none                              |

A term with no annotation to match (a search that has none) is ignored. A `/`
search finds displayed text in lines matching every term. `C-s` and `C-r` step
through individual matches, including several on one line. The selected match
uses the `isearch` face; other matches use `lazy-highlight`. The prompt counts
matches (`2/7`), and tree search counts rows. A query with no positive matches,
such as `!tree`, has one stop at the start of each matching line.

Text-search matching and folded-content preparation run in the background.
Typing and cancellation remain available while results are pending. The match
count clears until results for the current query are ready; result-dependent
commands wait for that query, and a newer edit cancels their stale intent.

Result line-number colors stay relative to the point where the search began.
In forward search, earlier source lines use `search-wrapped-line-number`; in
reverse search, later lines use it. Other lines use `search-line-number`.
Every occurrence on the starting line keeps the ordinary number color, even
when the match falls before or after the starting column. Repeating or wrapping
keeps these colors fixed; changing direction reverses the comparison against
the same starting point.

Point follows the selected match: forward search leaves it at the match's end,
and backward search at its start. `RET` keeps that point and only the selected
match’s context unfolded; other search reveals are undone, preserving unrelated
fold edits. `Esc` or `C-g` restores the original point and viewport. Search in Org and Markdown follows
the displayed text and its source correspondence, including formatted text
and link labels.

### Directory search prototype

`x f`, `C-x C-f`, or `x d` opens directory mode at the project root, or at
the invocation directory when there is no project. Clicking a modeline directory
segment opens that directory; clicking the filename opens its directory. From a directory
below a project root, `M-.` returns to that root.
`M-x directory-mode` invokes the same command. Inside directory mode,
`C-x C-f` and `M-.` perform the same action: switch
between those remembered roots. After `RET` enters a directory, either key returns
to the project root and selects it at the top with a blank preview, preserving
the query and its editing cursor. Parent movement retains this zoom state until
it reaches the project root. Ordinary endpoint toggles start a fresh empty query.
Search starts immediately: type an Orderless query, select
with Up/Down or `C-p`/`C-n`, then press `RET` to open a file or enter a directory.
A single click selects a tree row; a double click accepts it like `RET`
(`core/directory-search-select-or-accept-row`).
Terms match root-relative paths, so `src mode` and `mode src` find the same files.
When multiple positive terms match, selection prefers entries whose terms match
without overlapping (breaking ties by leaf match, then tree order) while keeping
all matching entries listed.
Directory paths include their final `/`: `src/` matches the directory itself
as well as paths below it, including in `pere pick`. Nested paths such as
`pkg/src/` work the same way. Anchors and exclusions use that spelling, so
`src/$` matches the directory and `!src/` excludes it and its descendants.
`C-s` and `C-r` move through matching files and directories without wrapping.
Up/Down, `C-p`/`C-n` and mouse clicks also reach nonmatching ancestor rows.
The starting directory is selected initially, with a blank preview and the tree
using the full window body. Moving to a child enables the normal preview pane.
Hover a root path segment to highlight it; click an ancestor segment to browse
that directory. Clicking the current root segment leaves the view unchanged.
A root path wider than the tree ends with `…`, which is not a segment.
The selected path in the directory modeline has the same segment hover; clicking
a directory segment browses it in the current picker. Its basename does nothing.

For an opt-in startup experiment, launch with `PERE_DIRECTORY_PREFETCH=1 pere FILE`.
After the first painted frame, it prepares one directory listing in the background.
Opening directory mode still rescans under the current ignore rules before reusing
unchanged preparation. Changed facts, unsupported targets, or an unfinished
preparation use the normal opening path. The experiment defaults to off.
Directory navigation has no header line. Its preview has no header, modeline or
echo area. On wide screens a faint closed border encloses the preview beside
the tree. If that pane has fewer than twelve rows, it instead uses every row
for content and only a vertical divider in the gap beside the tree. When the
preview is above the tree, content starts at the top of the
window, uses the full width, and ends with one horizontal separator. Clicks and
wheel input act throughout the preview content; the border and separator are
passive. Shared entry previews in the native directory-choice menu use the same
allocation.
Keyboard movement skips the root thereafter; mouse clicks can select it again.
Returning to the first child reveals the root above it when both rows fit.
Clearing the query with `C-u`, Backspace or `C-a C-k` restores the initial root
selection, top-of-tree viewport and blank preview.
The wheel moves one row per tick, including connecting directories.
Over an inactive directory pane, it moves that pane without changing focus.
An empty directory keeps its root selected with no contents preview.
A bounded first tree appears while recursive discovery continues in the background.
Match counts use a dim grey face and start ten columns to the right of the cursor
at the end of the query. They stay beyond the query while you edit inside it,
use only spare minibuffer space, and appear only
for a nonempty query after discovery finishes. You can type and
move through available rows meanwhile; completion preserves your query and selection.
Ancestor rows keep matches in context. A directory none of whose children are
shown ends with `…` on its own row, whether its children are known, beyond the
depth limit or not scanned yet; Enter still opens it. Below a partly listed
directory, `N unlisted` counts its known omitted children, and `? unlisted` marks
contents that a scan limit or read error left incomplete. Partial scans are
marked separately.

Global Git excludes discovery skips a scan's global rules if a candidate
configuration file is not regular, exceeds 1 MiB, or has an inspection error
other than absence. The listing remains usable and records incomplete discovery. Ordinary configuration
lookup keeps the `ignore` dependency's behavior. This metadata gate cannot
prevent replacement or growth between inspection and the dependency's read.

When a search's results fit the window, they show as an ordinary tree with
each directory on its own row. When they do not, a directory that does not
match itself and holds a single match (or a single path to matches) shares
that entry's row as a short path, `C10/index.org`, and longer chains compact
the same way (`a/b/c.org`). A directory holding two or three matching files
lists each on a row of its own in the directory's place, `C307/index.org` and
`C307/report.org`, while the rows fit; otherwise, and with four or more
matches, it keeps its own row with `…` or its children. Each such row is the
file: preview, Enter, clicks and match stepping act on it, the leading
directories keep the directory colour, and only the matching parts are
highlighted. A matching directory keeps its own row, and the empty query lists
every directory on its own row. Matches on rows other than the selected one
are shaded grey (`directory-search-match`) and keep the name's colour.
Directory-mode is a window whose persistent search uses the frame minibuffer.
Its modeline shows the selected path, octal permissions and local modification
time when space permits, without a major-mode name caption. Selection metadata
loads separately from the contents preview; symlinks show their target metadata.
Selection changes and refresh keep the displayed metadata until its replacement
is ready.
`M-x` uses the standard minibuffer and hides
the directory query until it closes, then restores its text and cursor position.
Selecting another window hides the prompt until the directory window is selected
again. Echo messages use spare space to the right; the query and cursor take
priority when the row is full.

Opening a file closes the directory view too; `q` from that file returns directly
to the invoking buffer. A new `x d` starts a fresh search. A split window showing
the directory keeps its own view until it leaves.

| Key                     | Action                                                               |
| ----------------------- | -------------------------------------------------------------------- |
| `x f`, `C-x C-f`, `x d` | Open directory mode at the project root or invocation directory      |
| `RET`                   | Open the selected file or reroot at the selected directory           |
| Left click              | Select a tree row and update its preview                             |
| Wheel over the tree     | Previous/next row, like Up/Down; skip the cwd row                    |
| Wheel over preview      | Scroll preview content without changing the result                   |
| Left click in preview   | Select a listing entry or open a file at the clicked position        |
| `ESC`, `C-g`            | Close the directory view and return to the invoking buffer           |
| `C-u`                   | Clear the query                                                      |
| `C-s`, `C-r`            | Next/previous match, skipping connecting directory rows              |
| `C-l`                   | Move to the parent directory                                         |
| `M-.`, `C-x C-f`        | Return from directory zoom; otherwise toggle project/invocation root |
| `M-z`                   | Choose a cwd from zoxide in pere’s directory menu                      |
| `M-h`                   | Toggle hidden entries and refresh                                    |
| `M-i`                   | Toggle ignore rules and refresh                                      |
| `M-s`                   | Toggle content conditions between one line and the whole file        |
| `M-t`                   | Toggle content results between tree and occurrence list              |
| `C-t`                   | Cycle the listing between files, directories and both                |
| `M-x directory-refresh` | Refresh directory discovery                                          |
| `C-h`                   | Show help                                                            |


Add `#` or `;` to search file contents: `src rs # WorkerPermit !cancelled` first
filters paths, then finds lines satisfying the content query. `;` is the
unshifted spelling of `#`: `rs ; impl Path` and `rs # impl Path` are the same
query. `# /Option<Option/` searches content across all eligible files. Both halves use the shared
[search syntax](#searching), including per-term smart case, literal aliases,
AND/OR, negation and explicit `/regex/` forms. Content bare terms use literal
substring or simple regex; path terms also allow word prefixes.

The first unescaped `#` or `;` outside a closed regex or bare character class
separates the halves. Use `\#` or `\;` for a literal separator in a filename
query; a separator inside `/[#]/` or bare `[;]` remains part of that term. A
trailing separator, such as `src #`, keeps path filtering active while waiting
for content text and starts no content scan. Further `#` and `;` characters
belong to the content query.

Content queries place the preview above the results at every width, giving both the file content and
matching lines the full window width. Matching text in the contents preview uses the isearch match
colours, with the selected hit line using the current-match colour. Result excerpts start at an
aligned column with a wider gap from the tree and use bounded syntax colouring when available. Their
locations show line numbers in the isearch line-number face. Removing the content separator restores
the usual responsive placement.

By default, all content conditions must hold on one line. `foo bar !baz` needs
both `foo` and `bar` on that line and rejects the line if it contains `baz`;
other lines do not affect it. `M-s` (`M-x directory-search-content-scope`)
toggles an experimental whole-file policy, where conditions may span lines and
negation excludes the whole file. The choice belongs to each retained window.
Explicit multiline regexes can cross lines only under that whole-file policy.
An empty file has no lines; a blank line is a line candidate.

Tree view shows each matching file once, with its first matching line and a
bounded extract. `M-t` (`M-x directory-search-content-view`) switches to a flat
list grouped by relative path, with one result per matching physical line.
Repeated hits on one line share a row. In whole-file scope, a passing file lists
lines touched by positive matches; exclusion-only queries have one file result.
`C-s`/`C-r` visit matching rows, while arrows and clicks can also select path
labels. Selecting a result previews its location, and `RET` opens it there.
Switching views keeps the query, scope and nearest available location in the
selected file. Filename-only searches retain the tree. Loaded same-file previews
reuse their resource when moving among occurrences. Searches check the loaded file generation
before landing. If it changed, refresh the directory search. Resize reuses the
prepared results. Binary and invalid UTF-8 contents are skipped; unreadable
files and work limits produce a limited-scan notice. The backend uses scoped
ripgrep prefiltering and verifies the complete predicate on coherent snapshots.
Content work is bounded by eligible paths, per-file bytes, total verification
bytes and retained result storage; a limited scan does not promise all matches.
The file list is captured once per search session. Refresh the directory to
pick up new filenames; content is checked again for each query. A key that
only narrows the content query within a few seconds searches just the files
the previous key matched; a file edited to match meanwhile shows up on the next
key after a pause, after a widening edit, or after `M-x directory-refresh`.

The `Search:` prompt is always live and uses the usual minibuffer editing keys.
Its `directory-search-prompt` face has the M-x prompt defaults. Directory-mode
suppresses underlines throughout its window, including the contents preview.
There is no separate document isearch or browsing state; `/` is query text.
Preview uses the same selection, retained-buffer cache, readiness and publication
pipeline as the named project file picker; moving selection keeps the previous preview until its replacement
is ready. Files and directories preview above the tree on phone widths and to its right
on wider screens. Directory previews show a bounded contents tree through three
levels. Hover a preview entry to highlight it; click it to select it in the tree
and update the preview. If the query excludes that entry, the click clears the
query; otherwise it stays in place. Connected branches, mode icons and dimmed omission markers keep the tree
readable as the query narrows it. Very short windows hide preview. Opening uses the file's ordinary
major mode in the current window and closes the departing directory view. Attached
windows share discovery facts and keep their own search and preview until they leave.

This is a bounded prototype. Discovery stops at 50,000 accepted nodes, 8 MiB of
logical facts storage or depth 128 and reports partial results. It includes empty
directories and avoids recursively following symlinks. Hidden and ignored paths,
known generated directories and binary extensions are excluded by default.
File operations are outside this mode's scope. Directory CLI startup uses this
same search window; accepting its first file establishes the viewer's root.

### Outline and folds

| Key             | Action                                                                                           |
|-----------------|--------------------------------------------------------------------------------------------------|
| `t`             | Show the heading tree; focus it if only one pane fits or it is already open; in the tree, accept |
| `T`             | Hide the visible heading or symbol tree, keeping the displayed contents position                 |
| Ctrl-left-click | Visit the clicked heading or symbol, hide the tree and focus contents                            |
| `z`             | `outline-narrow-to-subtree-toggle`: widen when narrowed, else narrow to the subtree at point     |
| `w`             | `widen`: show the whole buffer                                                                   |
| `TAB`           | `org-cycle`: cycle the heading or list item at point, or fold the block or drawer                |
| `S-TAB`         | `org-shifttab`: cycle the whole buffer, overview, contents, show all                             |
| `RET`           | `org-enter`: follow the link at or just before point, otherwise the first on the displayed line  |
| `M-x outline-hide-entry`, `M-x outline-show-entry` | Fold and unfold the heading at point                                      |
| `M-<right>`     | `fold-children` in `M-x`: fold every heading below point                                         |
| `M-<left>`      | `unfold-children`: unfold every heading below point                                              |
| `f 1` to `f 5`  | Show headline levels 1 to the digit, with their text                                             |
| `f 0`           | Show everything: open every heading and body (as does a deeper digit)                            |
| `f <right>`     | `outline-show-more-levels`: one more level (also `f <up>`)                                       |
| `f <left>`      | `outline-show-fewer-levels`: one level less (also `f <down>`)                                    |

The tree is hidden until `t` summons it. From 100 columns and eight contents
rows, it appears beside the contents, separated by the `vertical-border` face.
The tree takes 30 percent of the width, between 28 and 48 columns. At smaller
sizes the focused window fills the screen. There is one shared modeline.
If an outline is still being prepared, `t` requests the tree when it is ready.
Press `t` again to cancel that request. The request is applied when the view is
next polled as the selected window with no overlay or minibuffer prompt open;
otherwise it is discarded.

Opening or focusing the tree preserves the contents cursor, viewport, and breadcrumb header.
Moving the tree selection then previews its heading or symbol in the contents.
`TAB` toggles the selected entry's fold; `C-l` recenters the tree selection.
`RET` or `t` (`core/tree-accept`) keeps that position and focuses contents;
`Esc` or `C-g` (`core/tree-leave`) restores the position from before tree
focus. From contents, the first `t` opens the tree. When the tree and
contents fit side by side, focus stays in contents; another `t` focuses the
open tree. When only one pane fits, the first `t` focuses the tree immediately.
A heading or symbol row wider than the tree ends with `…`, never a silent cut; a
click on the `…` selects the row but never follows a link that the `…` hides.
`q` or `-` (`core/tree-hide`) in the tree hides it and returns to contents,
keeping the previewed position. `T` (`core/tree-hide`) hides a visible tree
from either pane; from contents it keeps the current point and viewport. It
does nothing while the tree is hidden.
Accepting with `t` or Enter keeps the companion open. Without tree movement,
these focus round trips preserve contents point and viewport.
Text before the first outline node has a `Front Matter` entry in the buffer's
outline. Tree isearch and `M-t` both find it and land at the preamble. Its label
uses the same grey italic face in the tree and `M-t` menu. In the companion it
has no bullet; clicking it previews the preamble.

A heading written `main part :: sub-parts` is named by its main part in the
tree, in `--tree` output and in `M-t`. The tree row shows `main part` with the
heading's TODO keyword, priority and tags; tree search and `M-t` show and match
only the main parts along the path, so `sub-parts` finds nothing there. The
body, the header breadcrumb and stored heading links keep the whole heading.
The separator is the first `::` with a space or the title's edge on each side,
outside links and verbatim or code spans, so `std::fs` and `[[file:x::y]]` do
not split. A heading with nothing before its `::` shows whole. Markdown
headings follow the same rule.
Rust declaration keywords and symbol names use distinct faces in both the tree
and `M-t`, including parent paths. Customize `outline-keyword` and
`outline-symbol` in the faces file. Selection and search highlights compose
over these faces.

In source files, a position between symbols selects the following symbol; Org and Markdown retain section containment.

Ctrl-left-click on a tree label selects that heading or symbol, accepts its
contents position and hides the tree. It works from either pane’s focus. A
painted link in an Org or Markdown tree heading follows the usual link mouse
commands instead. Header, blank and stale hits leave selection and focus alone.

When a visible tree is inactive, clicking on or before a row’s text (including
one trailing blank column) jumps the contents to that entry and keeps contents
focus. Clicking farther right focuses the tree like `t`, preserving contents
point and viewport. This also applies to `Front Matter`. A focused tree keeps
its usual row selection and double-click behavior.

The companion has an `Outline` header with a fixed background: its text is bold
while focused and dim otherwise. The focused selected tree row is bold; inactive tree rows are dim.
Its selected line and the contents selected line keep the same backgrounds as focus
moves between them; they share one modeline. Each visible contents window keeps its
outline header. While the tree has focus, `/`,
`C-s` and `C-r` search only the tree rows; text in the contents body does not
match. Accepting a tree search keeps focus in the tree.

A click focuses its window; the wheel scrolls the window under the pointer.
Hovering a painted tree heading link highlights it and shows its target, and
can select the link preview when space permits. The tree's selection, scrolling
and visibility stay with its buffer across file switches and history returns.

`z` (`outline-narrow-to-subtree-toggle`) narrows the window to the subtree at
point: the heading or source symbol and everything under it. From the heading
tree or the symbol tree it narrows to the selected entry. When the window is
already narrowed, `z` widens instead, whatever narrowed it: an earlier `z`, a
`--zoom` section or `u` on the narrowed root. It widens to the whole buffer,
not one level up. `w` (`widen`) always widens, and
`M-x outline-narrow-to-subtree` narrows to the subtree at point even when
already narrowed. Narrowing opens the fold of the entry it narrows to.

`TAB` (`org-cycle`) acts on the element at point as Org's `TAB` does. On a
heading line it rotates the heading through three states: FOLDED (the heading
only), CHILDREN (its text and its child headings, each folded) and SUBTREE
(everything below it). A heading without child headings goes between FOLDED
and open, and one with neither text nor children says EMPTY ENTRY. The next
state follows from what is hidden now, so a heading folded some other way
(by `M-x outline-hide-entry`, `f` or the startup settings) starts again at FOLDED or, when
nothing under it shows, at CHILDREN. On the first line of a plain list item,
in Org and in Markdown, `TAB` cycles the item the same way: FOLDED shows only
that line, with ` ⤷` after it, CHILDREN shows the item's text and its direct
sub-items, each folded, and SUBTREE shows it all; an item of one line says
EMPTY ENTRY. Point stays on the item. A search match inside a folded item
opens it, and SUBTREE on a heading, `S-TAB`'s SHOW ALL and `f 0` open the
items below too, as in Org. In other text `TAB` moves point to the heading above,
as in a read-only Org buffer. The echo area names the state reached.

On a block's `#+begin_` line (source, example, quote and the rest, and a
Markdown fenced code block), or on a drawer's `:NAME:` line while drawers
show, `TAB` folds or opens that element alone, as Org does: folded, only its
first line shows, a block's top border or the drawer's name, with ` ⤷` after
it, and its other lines through its end line are hidden. Point stays on it
(FOLDED or UNFOLDED in the echo area). Cycling a heading or an item leaves
these folds as they are; `S-TAB`'s SHOW ALL opens folded blocks and keeps
folded drawers, as in Org, and `f 0` opens both. A search match inside a
folded block or drawer opens it. In Org mode `d` stays the switch for every drawer (Markdown
and other modes do not bind it): with drawers shown it hides them all, with drawers hidden it shows them all, and
either way no drawer stays folded. The same switch reveals Org keyword
lines, top-level `meta` entries and `COMMENT` subtrees. Heading folds remain
in force: open a folded heading to see its drawers and other metadata.

`S-TAB` (`org-shifttab`) cycles the whole buffer as Org's `org-global-cycle`
does: OVERVIEW (the top-level headings), CONTENTS (every heading, no text or
blank body lines),
SHOW ALL (everything but drawers), then OVERVIEW again. Folds of any other
shape start at OVERVIEW. In a narrowed subtree it cycles the subtree, whose
top heading is the top level, and headings outside it keep their folds. In
the heading tree both keys work on the document behind it, as `f` does.

`M-<right>` folds every heading below the heading at point, so it shows only
its direct children, each collapsed; `M-<left>` unfolds every heading below it,
at every depth. On a top-level heading with no children, or above the first
heading, both apply to every heading in the document (in the
narrowed subtree when narrowed). In source files they do the same with the
nested symbols of the tree-sitter outline. When point is outside every symbol,
including between top-level symbols and after the last symbol, they apply to
the whole outline within the current narrowing. Text and blank lines in an Org
or Markdown heading section still belong to that section.

`f` followed by a digit (0 to 5) sets the buffer's fold depth in Org,
Markdown, source contents, `*log*` and `*help*`. In a document, `f 3` shows
headings of levels 1 to 3 with all their text, and hides deeper headings and
their text. A level 3 heading with children ends in `↴`. The text stays,
unlike `#+STARTUP: shownlevels`, which shows headings only. `f 1` shows the
top level and `f 0` opens everything. A digit at or beyond the deepest level
also opens everything. In source views, symbol nesting supplies the levels;
a symbol at the boundary folds its whole contents.

In documents, `f <right>` and `f <up>` show one more level than now, and
`f <left>` and `f <down>` one less. The current depth is the deepest level
shown, so a heading inside a folded subtree does not count. One more stops at
the deepest level, and one less stops at the top. In a narrowed subtree its
top heading is level 1, and headings outside it keep their folds. Folding
keeps point and displayed contents inside that narrowing. Pausing after `f`
shows the available keys. The tree companion accepts the same Alt-arrow and
`f` commands, keeps keyboard focus, and hides descendants folded in contents.
Its search also skips those hidden rows. The incremental `f` arrow keys work
in the source tree; their named commands also work in source contents.

A resize, a file's first load and, in a file over 64 KiB, each fold or drawer
change render the whole document in the background; a fold change shows the
text around point at once meanwhile. A completed fold or resize update wakes
the viewer to show its result. A fold, drawer or narrowing key given
while that render runs waits for it and then runs, and the keys given after
it wait behind it, so a key pressed right after a resize or another fold key
is never lost and every key runs in the order given.

A folded heading ends in `⤷`: its body and every heading below it are hidden.
A heading ending in `…` has only its body hidden, the text before its first
child heading; its child headings still show. A heading ending in `↴` shows
its body and hides its child headings and everything under them.
`M-x outline-show-entry` opens any of the three; opening a `↴` heading shows
its child headings folded, as `f` left them. `M-x outline-hide-entry` folds
the subtree. `M-x toggle-fold` toggles the entry.
Only the startup settings below hide a body alone, and only `f` hides children
alone. A search match or a mark inside
a hidden body opens that body, and a match below a folded heading opens the
fold, as `M-x outline-show-entry` would.

#### Startup visibility

An Org file opens with folds as Emacs would set them from its `#+STARTUP:`
keyword; the last visibility word on the line wins:

| `#+STARTUP:`                   | Shows                                                          |
|--------------------------------|----------------------------------------------------------------|
| `overview` (or `fold`)         | Top-level headings only; every heading folded                  |
| `content`                      | Every heading, every body hidden                               |
| `show2levels` to `show5levels` | Headings down to that level, bodies hidden, the deepest folded |
| `showall` (or `nofold`)        | Everything but drawers; the default                            |
| `showeverything`               | Everything, drawers open as after `d`                          |

A `:VISIBILITY:` property on a heading then sets that heading, in document
order, so a heading's property applies after its parent's: `folded` folds it,
`children` opens it and folds every heading below it, so its children show
folded, `content` hides the body of it and of every heading below it, and
`all` opens it and everything below it. As in Org, the property drawer must
come directly after the heading line, or after its planning line
(`SCHEDULED:`, `DEADLINE:`, `CLOSED:`). `showeverything` ignores the property.

These apply when a buffer is first shown, so a fold you make stays. Markdown
has no such keywords.

### Buffers and files

| Key                                            | Action                                                        |
|------------------------------------------------|---------------------------------------------------------------|
| `q` (`kill-buffer`)                            | Kill this buffer; show the previous buffer, or quit           |
| `M-/`                                          | Goes back as `q` does (Org and Markdown)                      |
| `x q` (`exit`)                                 | Exit from any file                                            |
| `M--` (`exit`)                                 | Exit from anywhere (Alt and minus)                            |
| `C-M-g` (`exit-quietly`)                       | Exit from anywhere without emitting the session's result      |
| `Q`, `M-q` (`session-exit-cd`)                 | Exit asking the caller to change directory (Session results)  |
| `b`                                            | Return to the last mark                                       |
| `[` (`previous-buffer`)                        | Step back through the buffers the window has shown            |
| `]` (`next-buffer`)                            | Step forward through them                                     |
| `M-r` (`toggle-fundamental-mode`)              | Toggle raw source and the buffer’s standard major mode        |
| `M-RET`                                        | Open the current location in an editor                        |
| `M-x suspend-frame` (unbound)                  | Suspend `pere` to the shell                                   |
| `S` (`selection-dwim`)                         | Select or unselect point's position (see below)               |

`q` (`M-x kill-buffer`) switches to the same buffer as `previous-buffer`,
then releases the killed buffer's retained state in the background after the
replacement frame is presented. The killed buffer immediately leaves navigation
and cannot be restored. Killing the last buffer quits without waiting for pending
cleanup.
Returning to a frozen inspection uses its retained buffer. If that snapshot was
killed or evicted, navigation skips it instead of treating its display name as a
filename.
`M-x bury-buffer` hides the current buffer and retains its state, showing a previous
buffer when one exists; with only one buffer it stays visible.

`M--` quits from anywhere, even inside `M-x`, a picker, a search,
the file info panel or a prompt. `C-M-g` (`exit-quietly`) exits as `exit`
does; it differs only for a caller that reads the session's result, which it
tells to ignore the session. Like `M--`, it works from anywhere, even inside
`M-x`, a picker or the directory listing. `[` (`previous-buffer`) and `]` (`next-buffer`)
step through the buffers the window has shown, most recent first.

`M-r` toggles between `fundamental-mode` and the standard mode chosen for
the accepted resource, such as `org-mode` or `rust-mode`. Restoration reuses
its bytes and provider MIME metadata, including cookies and shebangs, without
rereading the file. Point and companion state are
retained across the round trip. Fundamental mode shows markup literally, including
Org headline markers and the complete `[[target][label]]` link syntax; those
literal links are not clickable. The modeline identifies the active mode.

`suspend-frame` has no key, so `C-z` stays free for a tmux prefix. It
restores the terminal first; `fg` resumes a suspended `pere` with a full
redraw.

#### Selections

The session keeps one list of selections: files, directories and positions inside
files, in the order they were selected. `S` (`selection-dwim`) in a file buffer
selects point's exact position in its file, or unselects it when it is already
selected; in a rendered Org or Markdown view the position is the source text point
shows, and with the tree focused it is the selected heading's or symbol's line. In
the directory listing `Tab` selects rows (see [Directory](#directory)). Selections
survive buffer switches, splits, following links, `q` and leaving the listing. The
selected window's modeline shows `N selected` while any exist. A buffer with no
unchanged file on disk refuses with a message: a pinned revision (`file-rev:`), a
commit view, `*log*`, `*help*` and standard input, even under `--as PATH`. Each
selection keeps what was around it when it was made (its buffer and major mode, the
Org outline path or symbol path, the enclosing Org ID and the line's text). The
selections last for the session; a session started with `--result-file` writes
them at exit (see [Session results](#session-results)).

#### Session results

`pere --result-file PATH [--result-format nul|jsonl] [FILE|DIR...]` hands the session's
outcome back to the program that started it: how it ended, its directory and the
selections. The caller creates PATH (for example with `mktemp`); `pere` truncates it at
startup, so a reused path never returns an older session's result. PATH must be a regular
file or absent; a symbolic link, FIFO, `/dev/fd/N` or directory is a usage error, as is
`--result-file` with `--print`, `--plain`, `--pretty`, `--tree`, `--bench` or
`--frontend-fd`, and `--result-format` without `--result-file`. `--result-file` implies
`--tui`: the viewer opens on the controlling terminal whatever stdout is, so a wrapper
works inside `$(...)`. Everything else about the session is chosen by keys inside it.

| How the session ends                                               | Result file                                   |
|--------------------------------------------------------------------|-----------------------------------------------|
| `x q`, `M--` (`exit`), `q` on the last buffer                      | Header, `intent quit`, `cwd`, every selection |
| `Q` or `M-q` in a buffer, `M-q` in the listing (`session-exit-cd`) | Header, `intent cd`, `cwd`, every selection   |
| `Esc` or `C-g` in the launcher, `C-M-g` (`exit-quietly`)           | Header and `intent cancel` only               |
| A crash, a signal or a closed terminal                             | Untrusted: a non-zero status or no header     |

An accepting exit (every row above but the cancel) with nothing selected returns what it
ends on as the one selection, as `fzf -m` accepts the current item when nothing is
marked: in the `x d` listing (`M-q` or `M--`) the focused row, the file, directory or
content-search position `Tab` would select there; in a buffer showing a file, that file
(a `file` record, never the position of point). A buffer without an unchanged file on
disk (`*log*`, `*help*`, `*selections*`, standard input, a pinned revision) adds nothing.
With any selection made the exit returns only the selections, and a cancel never adds
anything.

The `cwd` is the listing's root in a listing (not its focused row), else the directory of
the current buffer's file, else the directory `pere` started in. The intent is a hint:
the caller decides whether to change directory, print the selections or insert them.
`Q` stays open with an error in the echo area when its directory is gone; an ordinary
exit then leaves `cwd` out. Selections never block an exit: a position whose file changed
since it was selected is written as `location-stale` with its selected coordinates, and a
selection whose file or directory is gone is dropped and counted in a `meta.dropped`
record. The result is written to a sibling temporary file (mode 0600), synced and renamed
over PATH before the terminal is restored; if that fails the session stays open with the
error in the echo area. Trust the file only after exit status 0 and a valid header; a
killed session's selections are lost. Without `--result-file` nothing is written and `Q`
and `M-q` exit as `x q` does.

The default `nul` format ends each record with NUL and separates fields with tab. The
path, when present, is the last field and runs to the end of its record, so it may
itself hold tabs and newlines; paths are absolute raw bytes.

| Record                                                      | Meaning                                         |
|-------------------------------------------------------------|-------------------------------------------------|
| `peregrine-result<TAB>1`                                    | Header, always first                            |
| `intent<TAB>quit`, `cd` or `cancel`                         | How the session ended                           |
| `cwd<TAB>/abs/dir`                                          | The session's directory                         |
| `directory<TAB>/abs/dir`                                    | A selected directory                            |
| `file<TAB>/abs/file`                                        | A selected file                                 |
| `location<TAB>LINE<TAB>COLUMN<TAB>BYTE<TAB>/abs/file`       | A selected position inside a file               |
| `location-stale<TAB>LINE<TAB>COLUMN<TAB>BYTE<TAB>/abs/file` | A position whose file changed since             |
| `meta.dropped<TAB>N`                                        | Selections dropped because their target is gone |

Selections follow in selection order. Lines are one-based, `COLUMN` is one-based in
Unicode scalar values and `BYTE` is the zero-based byte offset, which is authoritative.
A caller ignores any `meta.` kind it does not know and rejects a header version it does
not know. In Bash, read whole records with `IFS= read -r -d '' record` and split them
with parameter expansion (`${record%%$'\t'*}`, `${record#*$'\t'}`), never with
`IFS=$'\t'`, which collapses empty fields and strips a trailing tab from a path.

`jsonl` writes one JSON object per line with the same records: `{"kind":
"peregrine-result", "version": 1}`, `{"kind": "intent", "intent": "cd"}`, then `cwd`,
`file`, `directory` and `location` objects with `path_bytes_base64` and, for UTF-8
paths, `path`; a location adds `line`, `column`, `byte`, `column_unit:
"unicode-scalar"` and `stale`, and `meta.dropped` carries `count`.

`shell/bash-session.bash` is the Bash side; source it from your shell setup:

```sh
source "$HOME/src/peregrine/shell/bash-session.bash"
```

| Function or key           | Action                                                                         |
|---------------------------|--------------------------------------------------------------------------------|
| `pere_session [ARGS...]`  | Run a session and decode its result into the `PERE_SESSION_*` variables        |
| `pere_browse [ARGS...]`   | Change directory on a cd exit; print the selections, quoted, one per line      |
| `pere_session_dir [ARGS]` | Print the directory the session ended in (nothing after a cancel)              |
| `M-o`                     | Run a session from the command line: cd with a fresh prompt, insert selections |

`pere_session` sets `PERE_SESSION_INTENT` (`quit`, `cd` or `cancel`),
`PERE_SESSION_CWD`, `PERE_SESSION_SELECTIONS` (paths, locations as
`path:line:column`), `PERE_SESSION_KINDS` (the record kind of each) and
`PERE_SESSION_DROPPED`. It returns the viewer's status, or 2 when the file is not a
complete version-1 result, and then leaves the variables empty. `M-o` uses the same
Readline macro as `M-z`: after `Q` or `M-q` Bash runs a generated ` _pere_cd` line,
removed from history, and draws a fresh prompt in the new directory; the selections
are inserted at the cursor, shell-quoted, relative to the directory the shell is then
in (or `~/` and absolute paths outside it). `x q` inserts them without changing
directory; a cancel leaves the line and directory alone. When the word at point is a
`FILE:LINE` or `FILE:LINE:COLUMN` location of an existing file (see
[Jump targets](#jump-targets)), the session opens that file at that position; the
insertion is the same, except that the file itself is not inserted again (an exit
with nothing selected leaves the line as it was, with point at the end of the word).
Otherwise a path argument before the cursor seeds the session
as it seeds `M-/`: the listing opens on the word's longest existing directory with
the rest as its query, and the insertion replaces the word. The command word, an
option, or quoting, expansion or an operator on the line starts the plain session.
Set `PERE_SESSION_KEY` before
sourcing to bind another key (an empty value binds none), or call
`_pere_session_bind '\ee'` afterwards. `PERE_SESSION_COMMAND` may name a built `pere`.

`M-x selections` shows them in the `*selections*` buffer, one row each in selection
order: the kind (`file`, `dir` or `pos`), the path relative to the directory `pere`
started in, `:line:column` and the line's text for a position. A row starts with `!`
when its file changed or went away since it was selected; each file is checked when
the buffer is made, which happens whenever the selections change or the buffer is
shown again. Once shown, `x b` lists it like `*log*`. Selecting in `*selections*`
refuses, as it has no file.

The buffer opens with the link preview on: it follows point and shows the row's
file, the directory's listing, or a position's file at its line. `x p` turns it off
and on. The order of the rows is the order written on exit; `-` and `+` change it,
and point stays on the moved row. Copying uses paths relative to the directory
`pere` started in where possible, with `:line:column` for positions. Copy all
separates selections with newlines. Exiting does not copy selections.

| Key in `*selections*`                  | Action                                                |
|----------------------------------------|-------------------------------------------------------|
| `RET` (`selections-visit`)             | Open the row's file, directory listing or line:column |
| `DEL`, `C-k` (`selections-remove`)     | Unselect the row                                      |
| `c` (`selections-copy`)                | Copy the row to the clipboard                         |
| `C` (`selections-copy-all`)            | Copy all selections to the clipboard                  |
| `-` (`selections-move-up`)             | Move the row's selection one place earlier            |
| `+` (`selections-move-down`)           | Move the row's selection one place later              |
| `x p` (`org-link-preview-mode`)        | Turn the preview of the row at point off and on       |
| `ESC`, `C-g` (`kill-buffer`)           | Close `*selections*`                                  |

#### Reloading files

`C-l` (`core/recenter-or-reload`) rereads the current buffer when it shows the
`(stale)` notice; with no notice it recenters instead, and `M-x reload-buffer`
(`core/reload-buffer`) rereads regardless. After the reload, later presses
recenter. The old
content stays visible while the new version loads. Reload keeps the current
major mode, tries to keep the focused line and its screen position, and leaves
an already open tree open. Folds, zoom and narrowed scope survive where possible;
removed positions fall back to surviving content. A read error or cancellation keeps
the old content available and reports the failure. A successful reload reports
“File reloaded” in the echo area.

A key press, mouse button press or wheel event cancels a pending reload or
revisit. Pointer motion, button releases and dragging without a press target
leave it loading.

Cancelling a source revisit preserves its retained view, folds and window state,
even when preparation finished before cancellation was processed. A repeated
visit waits for that provider to return. If recovering providers fill the retained
buffer limit, another file opens fresh at its saved location without a capacity
error; its older retained state is then unavailable.

For controller resources, a reload requests fresh contents from the provider. A
provider can also push a change notification, which prepares a replacement
through the same state transfer and guarded installation. Errors retain the
accepted content; a later change or explicit reload can retry. A pushed refresh
does not switch the selected buffer or steal focus.

Visible file-backed buffers, including file previews and parked split windows,
are checked for disk changes in the background. The monitor watches one
resource for the selected window and one for each other visible window; buried
and hidden buffers are not watched. A change briefly shows a C-l hint in the
echo area and adds `(stale)` after the filename in the affected window's
modeline. The displayed content stays unchanged until you reload it with
`C-l`. The indicator remains after a failed reload or file deletion, and
clears when the current disk version is successfully loaded. Search and picker
prompts keep their input; close the menu before using C-l to reload.

Stdin, local generated buffers and pinned historical versions never show the
notice, so `C-l` always recenters and repaints them. Minibuffer and picker
bindings keep their local meaning.

#### Retained buffers

The files you left most recently stay loaded, as Emacs buffers do. Windows showing
the same source buffer share its syntax service and request their own visible rows.
When its last window leaves, the service retains bounded syntax checkpoints while
its worker waits without parsing; highlighted rows are released and regenerated
when shown again. Dropping the last interpretation releases the service and its
checkpoints. Returning to a retained buffer by `b`, a
link, an `M-.` result, the `r` mark picker or the named project file picker shows it exactly as you left
it, with the same folds, point, scroll position, narrowing, drawer visibility
and search. `b` and the mark picker then move point to the mark, and a link to
its target. A file changed on disk since pere read it, such as one saved from
`M-RET`, is read again, and so is one left longer ago than the last sixteen
files.

Each window's return history, which `q` and `M-x bury-buffer` go back
through, holds one entry per buffer: the place it was last left. Going back
therefore visits each buffer once, newest first, and the oldest entries drop
out after a hundred buffers. A buffer that is no longer loaded, killed or
dropped from memory, keeps its places in the return history, the window's
buffer order and the mark ring as a line and column, so going back or choosing
its mark in `r` reopens the file at that line after its memory was released.

If a file is deleted while its complete buffer is retained, returning restores
that in-memory copy with its saved state. An evicted buffer or incomplete copy
cannot be restored fully from memory; the viewer reports the reopen error and
keeps the current buffer usable. `C-l` still rereads the file and reports an
error if it is gone.

#### Stepping through buffers

`[` and `]` step through Org, Markdown and source files and `*log*` alike,
wrapping at either end, as in Emacs. Stepping does not reorder them, so `[ [ ]`
goes back two buffers and forward one; any other switch (a link, `q`, `b`, a
picker) puts the buffer it shows first. Each buffer comes back as it was left,
with its folds and point; `*log*` also takes in any newer messages.

Stepping and burying retain source syntax checkpoints. They put no new point
on the mark ring, so `b` still returns to the last mark. Killing releases the
buffer and removes its older entries from switching and return history.

#### Editor

`M-RET` (`M-x open-in-editor`) opens the current location in an editor. M-x
lists it wherever the key would open one. Set `PERE_EDITOR` to a command
and optional arguments; it falls back to `FZFX_EDITOR`, then `EDITOR`, then
`emacsclient --no-wait`. A variable that is empty or blank counts as unset. The
command is split into words with shell quoting rules, so
`emacsclient -a '' -c` and quoted paths with spaces work; nothing else of the
shell (variables, globs) applies.

The line and column argument follows fzfx's editor conventions, chosen by the
program name. `FZFX_EDITOR_HANDLE_POS_ARGS_LIKE` sets argument style explicitly,
for example `emacs` for a wrapper script. Editor configuration and environment
settings are captured at startup. File validation, provider negotiation,
process launch and waiting run on owned workers. Slow editor servers and wrappers
leave normal viewer input responsive.

Terminal use and completion are separate provider declarations. Nonterminal
providers may launch a detached application or await completion in the
background. A terminal editor such as `vim` or `nano` receives exclusive input
and output: `pere` releases its screen while the worker runs the editor, then
resumes after the worker confirms foreground ownership was restored. The viewer
does not consume the editor's keys. A session terminal cannot be detached.
Only one editor request runs per viewer session; another request reports that
one is already running. Failures appear in the echo area and `*log*`.

Conventional editor defaults distinguish GUI waiting from terminal ownership:
`emacsclient` without a tty flag, `code --wait` and `gvim -f` wait in the
background. Unknown wrappers conservatively receive the session terminal.
A wrapper can instead describe its actual context:

```toml
[editor]
describe = true
```

This invokes the configured program and arguments with
`--pere-editor-describe` on a worker before launch. Its sole stdout response must
be a version-1 JSON object, for example
`{"version":1,"terminal":"none","completion":"detached"}`.
`terminal` is `none` or `session`; `completion` is `detached` or `await`.
Description output is limited to 4096 bytes per stream and five seconds.
The positional argument style does not imply either declaration.

Providers without that protocol can declare a fixed contract through
`[editor] terminal = "none"` or `"session"`, and
`completion = "detached"` or `"await"`. These fields override provider defaults;
only use a fixed nonterminal contract when every invocation obeys it.
Successful detached launches may leave their application running independently.
Their launcher has a 15-second limit. Awaited providers have no editing-time
limit; cancellation and session shutdown terminate and reap owned processes.
Nonterminal awaited output is bounded to 16 KiB per stream.

### Windows

The frame holds a tree of windows, split side by side or top and bottom. Each
window can split again and shows its own buffer, point, scroll, narrowing, search
and outline tree. Buffers are shared, so two windows on one file show the same folds without parsing it
twice. Keys act on the selected window. Pickers, prompts and the echo area
span the whole frame and act on the window that opened them.

Headers have no background fill by default. The buffer's current-line indicator
colors only the first displayed cell of the line; the real cursor shows point.
Tree, picker and search-result selections retain full-row styling. The
`header-line`, `hl-line` and `hl-line-inactive` faces remain configurable.

The other window keeps its normal background; only its modeline changes, taking
`mode-line-inactive`, and its current-line marker and its outline tree's selected
row take `hl-line-inactive`. Dimming the whole other window, as Emacs's
auto-dim-other-buffers does, is off by default. A theme or `faces.toml` turns it
on by giving the `auto-dim-other-buffers` face a background, for example
`auto-dim-other-buffers = { bg = "#0c0c0c" }`: that colour then replaces the
default background of the other window's body and tree, blank cells included.
A source block's background mixes halfway toward it; the current line, search
matches and link hover keep their own, and text keeps its colours.

| Key              | Action                                                     |
| ---------------- | ---------------------------------------------------------- |
| `C-x 2`, `x 2`   | Split top and bottom; the top stays selected               |
| `C-x 3`, `x 3`   | Split side by side; the left stays selected                |
| `C-x o`, `x o`   | Select the next window                                     |
| `C-x 0`, `x 0`   | Delete the selected window; its buffer stays loaded        |
| `C-x 1`, `x 1`   | Delete every other window                                  |
| `C-x ^`          | Grow the selected window's height by one row               |
| `C-x {`          | Shrink the selected window's width by one column           |
| `C-x }`          | Grow the selected window's width by one column             |
| `C-x -`          | Shrink excess height to fit the displayed buffer           |
| `C-x +`, `x +`   | Balance window sizes and restore default tree widths       |

A click in the other window selects it and lands there; the wheel scrolls the
window under the pointer without selecting it. Hovering a link highlights it and
echoes its target in whichever window it is in, as Emacs's `mouse-face` does;
the hover ends when the pointer leaves the link and whenever another window is
selected. For an Org-file target, the echo appends its `#+title` in the
`link-target-title` face when the background lookup finishes. Missing,
unreadable or untitled files keep the target alone without an error. The
lookup reads only the first 64 KiB or 256 lines, so a title beyond that prefix
is not shown. A held hover keeps its result; hovering again checks the file.
Hover stays live while a picker or prompt is open, and ends while a
confirmation window is. Dragging the divider between side-by-side windows with
the left button
(`core/mouse-drag-vertical-line`, bound to `<vertical-line> <down-mouse-1>`)
resizes them, as in Emacs; the selected window stays selected, each window
keeps its point, and the divider stops at the minimum width (see below).
Vertical window dividers remain visible and draggable through modeline rows;
each modeline stays inside its own window. In a column split above a full-width
lower window, the divider separates the upper modelines and stops at the lower
window.
The divider shows the
`vertical-border-highlight` face while the pointer is on it or drags it. The new
proportion is kept when the terminal is resized, and when the pair returns after
a narrow frame. The divider beside a summoned outline tree drags the same way;
the tree keeps at least 28 columns and the contents at least 40, and each window
keeps its tree's width when the tree is hidden and summoned again. While a
window lays its rows out again for its new width in the background, a drag shows
its old rows clipped into its new place, in their own colours, and the real rows
replace them as soon as they are ready.

The resize keys are bindings in the global keymap (`Scope::Global`), shared by
all major modes, and dispatch named commands: `core/enlarge-window`,
`core/shrink-window-horizontally`, `core/enlarge-window-horizontally` and
`core/shrink-window-if-larger-than-buffer`. `M-x shrink-window` shrinks height
by one row; numeric prefix arguments are not supported. Resizing preserves point
and selection, takes space from a neighboring window and stops at window minima.
Dragging the unused part of the upper modeline between top and bottom windows
resizes their heights with `core/mouse-drag-mode-line`, bound globally to
`<mode-line> <down-mouse-1>`. Modeline path segments retain their directory
navigation bindings.

`C-x +` (`core/balance-windows`) gives the windows equal sizes and every
window's outline tree its default width again, as Emacs's `balance-windows`; each
window keeps its point and the selected window stays selected. With one window it
says so in the echo area.

Top and bottom windows need at least three rows each (header, body and modeline),
plus the frame echo row: seven terminal rows in total. A shorter frame shows only
the selected window, retains the other, and restores both when they fit again.
`C-x 2` refuses a split when there are too few rows or the width is below
`windows.min-width`. A split acts on the selected window and refuses when its
allocation cannot fit both children. Nested splits retain their proportions; a
frame that cannot fit the full layout shows the selected window alone until it
fits again.

A window is at least 10 columns wide beside another, as Emacs's
`window-min-width`, so a pair needs 21 columns and a 54-column phone can split:
on a narrower frame only the selected window shows, the other keeps its buffer
and place, and the pair returns when the frame is wide enough again. The
minimum is the setting `windows.min-width` in `config.toml` (the file described
under The log on disk):

```toml
[windows]
min-width = 10
```

It governs the divider drag, whether `C-x 3` can split, and when a narrow frame
shows one window. A `windows.min-width` below 4, or not a whole number, is
reported once in `*log*` and the default applies. It is read at start-up. `C-x 3`
when the selected window cannot fit two children says why it does nothing. In a
split, `q` on a window's last buffer deletes that window, as Emacs's
`quit-window` does; it ends
the viewer only when one window remains. Killing a buffer shown in several windows restores each window's own previous
buffer and remembered position. All replacements are prepared before the kill
applies. A window without usable history uses the existing emergency fallback;
a failed restoration names the affected window and buffer in the echo area.

### Frame rate

The default `none` policy (alias `no`) publishes frames as soon as they are
ready, at every terminal width. The `auto` policy is unrestricted on desktop
terminals and 60 FPS at phone width (60 columns or fewer); its pacing follows
terminal width changes. Rendering remains demand driven; worker readiness and intentional timer
deadlines still apply. No terminal backpressure detection is assumed.

Use `pere --fps none|auto|30|60|120 FILE` to override the startup policy for one
session. The same option works with directory startup and `pere pick`. An explicit
CLI policy, including `none`, overrides saved configuration:

```toml
[display]
frame-rate = "auto"
```

Configuration accepts `"none"`, `"no"`, `"auto"` or the integers 30, 60 and 120. Explicit rates
apply to the entire frame, including menus and previews, and survive splitting
and resizing. They limit sustained updates; the first input after a pause
responds immediately. The 8 ms work budget is independent of this setting.

The lone `Esc` key waits briefly for a following Alt-key byte. Configure the
wait with `[input] escape-time` in milliseconds or override it for one session
with `pere --escape-time MS FILE` (also accepted by `pere pick`). The default is
10 ms outside tmux and 1 ms inside tmux. The CLI overrides the saved value;
explicit values range from 0 to 1000 ms. Invalid saved values are reported in
`*log*` and use the default.

```toml
[input]
escape-time = 10
```

`M-x set-frame-rate` opens a minibuffer menu of the policies `none`, `auto`, `30`,
`60` and `120`, each with a note on what it does. The current policy is selected
and its note ends in `current`. `RET` applies the selected policy to the current
frame, resolving `auto` against the terminal's width, and the echo area shows
the new rate; saved configuration is unchanged. `ESC` or `C-g` leaves the rate
as it was. The menu takes the same completion keys as the theme menus.

### Repaint damage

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

### Background threads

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

### Interaction statistics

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

### Marks

| Key   | Action                                        |
|-------|-----------------------------------------------|
| `r`   | Search the global mark ring                   |
| `g m` | Search the marks of the buffer on screen only |
| `b`   | Return to the last mark                       |

`r` searches the global mark ring with rendered Org or Markdown lines, listing
each marked line once and leaving out marks in generated buffers such as `*log*`
and `*help*` (`g m` there still lists them). Its query takes the same editing
keys as the other minibuffers (`C-a`, `C-e`, `C-k`, `C-u`, `C-w`, `M-d`, `C-d`
and so on), and the lines of marks in other files fill in as they are read. Enter
on a source mark whose preview is still loading opens it once the preview is ready.
An Org mark on the document-title line displays the parsed title while keeping
the mark at its original source line. In a mark list for one file and revision,
line numbers are right-aligned for easier scanning.

Both menus omit marks inside hidden Org COMMENT subtrees and top-level `meta`
subtrees, including their descendants and hidden context labels. Showing drawers
makes those marks available. This filters the menus without deleting marks from
either ring; ordinary folded entries remain available. Org candidates appear
after their metadata visibility is checked in the background. The current buffer
uses its retained text and drawer setting, and the prompt reports loading or a
label-worker failure. Source and fundamental views keep literal mark access.

`g m` opens the same picker over the marks of the buffer on screen only, in
every buffer (Org, Markdown, source, a commit view, `*log*`): the marks set
since it was shown and those it left in the global ring on earlier visits. With
none, it says "No marks in this buffer" in the echo area.

### Pickers and the minibuffer

In every picker and minibuffer menu (`find-project-file`, `x b`, `r`, `g m`, `M-.`, `M-k`, `M-x`,
the theme commands, text search and `M-t`), PageDown moves the selection down
half a page of the list on screen; PageUp moves it up.
Both stop at the ends. Home and End select the first and last result; `C-a` and
`C-e` still move the query cursor to its start and end.
In their query fields, `C-<left>` and `C-<right>` move by a word, like `M-b`
and `M-f`; plain arrows still move by one character.
`C-d` and Delete remove the character after the query cursor, while Backspace
removes the character before it. Forward deletion does nothing at the end of
the query.

Input longer than one row wraps, as in Emacs with `resize-mini-windows`: the
minibuffer grows upward, taking rows from the window above, until the whole
label and query show, up to a quarter of the frame's height. Past that it
scrolls by rows to keep the query cursor in view. It shrinks back as text is
deleted and returns to one row when the prompt ends. This applies to every
prompt: `M-x`, isearch, pickers, the directory `Search:` field and the survey's
`o` answer. A minibuffer limited to one row, as on a very short frame, keeps a
horizontal viewport that follows the insertion point instead.

Directory, zoxide and overlay picker queries and native contents, heading and
tree searches share `core/minibuffer-self-insert`. Each typed character retains its own
command in interaction statistics, including a burst of keys. The command uses the
shared Unicode query editor and preserves shifted text. Entry paste supplies
explicit text to that same command, preserving control and newline sanitation.
Flat file picking and native contents search also insert bracketed paste through
the shared query editor; embedded newlines are omitted and do not accept a
picker choice. Help lists printable fallback separately from concrete keys.

Interactive terminal mode enables bracketed paste while the viewer owns the
terminal and disables it during exit, suspend and external-program handoff. A
multiline paste arrives as one event, inserts sanitized query text in supported
pickers and native contents search, and cannot accept a choice through its
newline.

#### Zoxide directories

`M-z` or `M-x zoxide-jump` opens pere's searchable directory menu. pere reads the
zoxide database (`db.zo` version 3 or `db.txt`) itself. It ranks by zoxide's
frecency, applies `_ZO_EXCLUDE_DIRS` (by default `$HOME`), and lists only
existing directories, following symlinks unless `_ZO_RESOLVE_SYMLINKS=1`.
Directories with equal scores may appear in a different order than in
`zoxide query --list`, whose order for ties is not fixed. The zoxide settings and data directory are captured
when pere starts; a relative `_ZO_DATA_DIR` is resolved against pere's startup
directory. Anything else zoxide may still read (an unknown database version,
content pere's reader rejects, a `db.txt` under a relative `_ZO_DATA_DIR`, or
both files at once) runs `zoxide query --list` instead; only read errors and a
database over 32 MiB fail directly. The menu keeps the best 4,096 distinct
choices and shows a notice if more are available. Filtering searches those
retained choices, and match counts describe that retained set.

Shared folders collapse into trees; sibling branches follow their first
appearance in the ranking. Paths under your home directory start at `~/` roots,
and other paths start at their full-path roots; `/` is not offered. Git project
roots are amber, directories inside projects use normal foreground, and
ancestors and connectors are muted. Names have no folder icons or gutter numbers.
The tree grows to fit names when space allows, and long directory names elide
at the end. Full-path roots elide at the start to keep their final name visible.
The ranked tree's divider stays in place as you filter its choices.

Type to filter full paths, including hidden ancestor prefixes.

A query that starts like a path (`/`, `~/`, `./` or `../`) lists a real
directory instead of zoxide's history, whether or not zoxide has indexed it:
everything up to the last `/` names the directory (`./` and `../` from the
menu's directory, spelled lexically as `cd` does), and the text after it filters
the subdirectory names. The directory itself is the first row while that filter
is empty; subdirectory rows show their names. Subdirectories follow the directory listing's ignore rules; hidden
names appear once the filter starts with `.`. Each row is a leaf, so Enter chooses it. A missing directory lists nothing. A directory with more entries than the
`x d` scan limit lists the entries it read and shows `x d`'s `limited scan` notice,
as `/nix/store/` does; a directory pere cannot read reports `Directory unreadable`
with its path in the echo area.

In `pere zoxide` and the jump from a document or listing (`M-z`), `RET` chooses
the focused directory at once, a shared stem included, with no narrowing. In
`pere pick --zoxide` and `M-z` inside `pere pick`, choosing opens the directory's
listing and picking continues (a shared stem narrows first, as the table below
says). `M-RET` (`zoxide-open-listing`) opens the focused directory's ordinary
listing in any of them, where the `x d` keys keep going: Enter on a child enters
it, `C-l` moves to the parent, and a click on a root path segment browses that
ancestor. In `pere pick` and `pere zoxide`, Enter on the listing's focused root
accepts it. An empty query
focuses the deepest common directory, or the first target when they share only
the filesystem root. Each query edit focuses the first displayed match; a
refresh with the same query keeps the selected match. Ancestor rows are
navigation targets.
The focused directory uses the existing directory preview and responsive layout.
The tree appears as soon as its rows are ready; the preview pane stays empty
until the focused directory's preview has loaded, and moving focus keeps the
previous preview until the next one is ready.

| Key                      | Action                                                              |
| ------------------------ | ------------------------------------------------------------------- |
| Up/Down, `C-p`/`C-n`     | Move focus                                                          |
| `RET`                    | Choose the directory (in `pere pick`, a shared stem narrows first)  |
| `M-RET`                  | Open the focused directory's listing (`zoxide-open-listing`)        |
| `TAB`                    | Select or unselect the focused directory (`selection-dwim`)         |
| Second consecutive `RET` | In `pere pick`, choose the narrowed stem itself                     |
| `C-l`                    | Leave one narrowed scope; restore its query and focus               |
| `C-s`, `C-r`             | Next/previous match, skipping connecting directory rows             |
| `M-p`                    | Toggle Git project roots only (`zoxide-toggle-projects`)            |
| `ESC`, `C-g`             | Cancel                                                              |

`TAB` adds the focused directory to the session's selections, or removes it, and moves to
the next match, as `TAB` does in the `x d` listing; selected rows show the same marks
there and here (see [Selections](#selections)).

While the menu is open, `M-x` and `*help*` suspend it. Cancelling `M-x` or
returning from help restores its query and selection. Hosted commands such as
`directory-refresh` can also be run through `M-x`.

In `pere pick`, only shared stems with descendants in the current tree need a second Enter.
Physical children shown in a leaf's preview do not make it a shared stem. Query
edits or navigation reset the second-Enter sequence; there is no timeout.
Projects-only filtering preserves the query and scope, matches project-root
paths, and retains ordinary ancestors as unselectable context. Empty results
keep the query and ignore Enter. Enter checks the chosen directory again with
the same symlink rule; unavailable destinations report an error and keep the
menu open. A missing database reports "No zoxide history found". Long labels clip only their display, preserving exact targets.

In `x d`, `x f` or `pere pick`, choosing a directory starts a fresh empty search in that
same interface at the chosen directory. From another buffer, it opens `x d`
there. The selected directory becomes the invocation endpoint, and its project
root is discovered afresh for `M-.`. Cancelling leaves the previous buffer or
picker unchanged. Zoxide is an optional program on `PATH`; pere owns all menu
input and drawing. Standalone picking keeps its original collection and result policy
through the menu and directory change.

#### Project files

`M-x find-project-file` opens the separate flat project file picker. Recently viewed files appear first; `rg`
fills in the other project files in the background, honoring Git ignore rules.
Closing the picker releases its listing in the background; on GNU/Linux, it also
returns free allocator pages to the system after outstanding scans finish.

Generated controller buffers can supply a filesystem navigation context. For
`cards:` packets, both the project file picker and directory mode start at the application project selected by `c`,
including an explicit `c --root`; the notes directory and packet link directory
do not change that root. File-picker root toggles use the supplied directory and
project root. Explicit provider resources and links retain their addresses.

Dot files and dot folders are listed inside a project (a `.git` at or above the picker's
root) and left out elsewhere, such as a scan of `~` or `/usr`, where they would be most of
the list; the prompt then ends in `hidden off`. `M-h` lists and matches them, or hides them
again, keeping the query and the selected file. Moving the root (`C-l`, `M-o`, `M-.`)
applies the project rule to the new root, unless `M-h` was pressed in this picker.

`M-o` moves the root one directory toward the selected file; `M-1` to `M-4` move it that
many levels, stopping at the selected file's directory. Both keep the query and the
selected file. `C-l`, `C-o` and `M-.` start a new search with an empty query.

The picker keeps the directories it searched from while it is open, most recent first, as
`[` and `]` keep a window's buffers. `C-<up>` steps back through them and `C-<down>`
forward, wrapping at either end, and each comes back with the query and the selected file
it was left with; the files already listed under it show at once while it is scanned
again. Stepping keeps the order; any other move of the root puts the new directory first.

A project-root `.fzfxinclude` can list additional ignored files or directories
to include, one path per line; blank lines and `#` comments are skipped. A scan
that reaches its deadline, or an include scan that fails, keeps the files found
so far, and the echo area says the list is partial. Generated caches such as
`__pycache__` and `.pyc` are excluded, judged by the path below the picker's
root, so a project inside a directory named `target` still lists its files.
Binary files are hidden from the list, including the include scan: by
extension (images, audio and video, archives and compressed files, fonts,
office documents, executables and object files, databases; `.svg` is text and
stays), and, for a file with no extension, by a NUL byte or other binary
content in its first 8 KiB. Any other extension counts as text. A binary file
can still be opened by path.

For a query with search terms, matching project files prefer fewer directories below the
search root, then shorter relative paths. The existing listing order breaks ties.
Searching `tui.rs` therefore selects `src/tui.rs` before deeper Rust files under
`src/tui/`. With an empty query, recently viewed files stay first; `x b` keeps
open-buffer order.

Type [search terms](#searching) to filter paths. These keys work in the picker, which is
`find-file-mode`; the commands of its own map are named after it:

| Key                    | Action                                                                                                                          |
|------------------------|---------------------------------------------------------------------------------------------------------------------------------|
| Arrows, `C-n`, `C-p`   | Move the selection                                                                                                              |
| `M-<down>`, `M-<up>`   | Move, wrapping around                                                                                                           |
| `PageDown`             | Move half a page down the list, stopping at the end                                                                             |
| `PageUp`               | Move half a page up the list, stopping at the start                                                                             |
| `RET`                  | Keep the previewed file                                                                                                         |
| `C-l`   | Move to the parent directory (`find-file-parent-directory`)                                                                     |
| `M-o`, `M-1` to `M-4`  | Move one directory, or that many, toward the selected file, keeping the query (`find-file-child-directory`)                     |
| `C-o`                  | Start a new search in the selected file's directory (`find-file-file-directory`)                                                |
| `M-.`                  | Search from the directory this picker was opened in, or the start directory; again, from the project root (`find-file-toggle-root`)   |
| `M-h`                  | List and match hidden files and folders, or hide them again (`find-file-toggle-hidden`)                                         |
| `C-<up>`, `C-<down>`   | Step back or forward through the directories searched from (`find-file-previous-root`, `find-file-next-root`)                   |
| Wheel over preview     | Scroll preview content without changing the selection                                                                          |
| Left click in preview  | Open the displayed preview at the clicked source point                                                                          |

#### Preview

Preview loading runs in the background without delaying selection or query updates.
Directory and find-file panes can publish empty space before their first preview,
including after a query clears the pane. Replacing a target keeps the previous
complete preview until its replacement is ready, without a loading label.
Resizing or restyling a displayed preview keeps the last complete frame until
its visible rows are ready.

The preview follows the selection, also while a key is held or the wheel turns;
`RET` pressed while a preview is still loading opens the file once it is ready,
even if the background listing lands in between. The selection is previewed as
soon as there is one, so plain `pere` shows the first file when the listing
arrives. A preview appears only once its rows are coloured, keeping the
previous one until then, and once a held key stops only the file it stopped on
is shown. Source previews highlight only the visible rows and pause lookahead
and background full-file highlighting until the picker closes. Syntax context
before a distant location may still need to be parsed.

The wheel over preview content scrolls that preview one display row per tick,
without changing the selected result or query. Left click opens the displayed
file at the clicked source position, including after scrolling. Blank rows and
unmapped content do nothing. Clicking to the right of text uses its line end.
These experimental bindings also apply to
`directory-mode` previews, above or beside the tree; inactive directory previews
scroll without changing focus. The tree and candidate panel keep their usual
mouse behavior.

Replacing the displayed target resets manual preview scrolling; returning to it
uses its usual landing. Resize preserves manual scrolling. `RET` keeps its usual
file or searched-location landing, while cancellation restores the invoking
window. Preview content interaction prepares its source-cell map only on click.

Minibuffer menus and prompts retain the open buffer's companion visibility.
`M-x`, `g m`, and previews of another position in that buffer keep its companion.
These picker previews hide their header line and give the row to content, while
retaining the filename modeline. Previews of other buffers show contents only,
preserving their tree state for acceptance. Fresh source previews defer outline parsing until acceptance and
prepare no companion tree rows.

Previews of a location (`x b`, `r`, `g m`) highlight the previewed line; the project file picker
previews a file in general and does not. When a query matches nothing, the
picker says "No match" on the shared frame echo row below its panel, the window
shows its own buffer again, and `Enter` does nothing. This message behavior is
shared by `x f`, `x b`, and `r`; a nonempty unmatched query reports the notice
when `Enter` is pressed.

#### Switching files

Opening a file saves the previous location in the global mark ring, so `b`
returns to it. `x b`, `C-x b`, and `<f7> m` switch among the session's open
buffers, whichever window asks: buffers other windows show or have shown,
buried ones, generated buffers such as `*log*` and `*interaction-stats*`, and
controller resources. The list starts with the selected window's own buffers,
most recent first, then each other window's buffers in window order (left to
right, top to bottom, including windows a narrow terminal hides), then the
remaining open buffers. Controller buffers appear and match by their resource
URI, such as `cards:C354`, without needing a local disk file.

Choosing a buffer another window shows reuses that buffer, so its folds are
the same in both windows; each window keeps its own point, and a window that
has not shown the buffer before starts at its beginning. Killing a buffer
removes it from every window's list; file marks can still reopen its file.

#### Commands and modes

`M-x` opens a temporary command minibuffer with the same completion keys. It
lists each command's name, its doc (the one `*help*` shows) and its keyboard key
in the buffer you opened it from (mouse, wheel and hover bindings are listed only
in `*help*`), and filters by name; `&` terms match the doc
(`file &project`, see [Searching](#searching)); its commands include project files, outline search,
text search, the tree, marks, drawers, recentering, moving and paging
(`next-line`, `scroll-up-command`), sibling and parent headings, narrowing and
`M-x describe-bindings`, the theme commands (see
[Choosing themes](#choosing-themes)) and the heading display commands (see
[Headings](#headings)). Every command has a name, Emacs's where one exists
(`org-cycle` for `TAB`, `next-line`, `kill-buffer` for `q`), else a plain
one (`exit` for `x q`); `*help*` shows the name of each
command in its row. Every name is qualified by a namespace, and the built-in
ones are in `core`: `*help*` and the frame reports write `core/next-line` and
`core/org-mode`, while `M-x` leaves the `core/` prefix out of what it shows
(for now); typing `core/` in `M-x` still matches. The names elsewhere in this
README are written without the prefix. `M-x` lists only the commands it can start from a prompt,
which excludes those that need a key sequence or a picker's own keys.
Each command belongs to a mode, as in Emacs: the global commands, a major
mode's (inherited by the modes derived from it, as Org and Markdown derive
from `outline-mode`) or a minor mode's. `M-x` lists the commands of the
buffer's major mode, its active minor modes and the global ones, and `*help*`
leaves out the commands of other major modes.
With an empty query, `M-x` lists the commands you ran from it before, most
recent first, then the others alphabetically; typing filters that order, and
a query that is a command's whole name puts that command first, as Vertico
does.
It keeps the last 100 such commands across sessions in `command-history` in
`$XDG_STATE_HOME/peregrine` or `~/.local/state/peregrine`, read and written
in the background; viewers running at the same time merge their commands
into it. A file that exists but cannot be read is left as it is, and a
failure to read or write it is noted once in `*log*`. Quitting, or finishing
a standalone pick, while a write is still running shows `Saving…` and waits
up to about two seconds for it; a write still running then is dropped and the
viewer exits.
The list is limited to commands supported by the current major mode, input
state and resource: directory navigation stays in directory-mode, Org cycling stays in document
modes, and source outlines retain their fold commands. Tree acceptance requires
an active tree, survey answers require active survey-mode, and `widen` appears only
when narrowed. Mode entry remains available where the buffer can change mode;
special generated buffers keep their mode but can still open directory-mode.
Close an existing picker or prompt before opening `M-x`; its preview stays intact.

Each major mode is an `M-x` command too (`org-mode`, `markdown-mode`,
`text-mode`, `fundamental-mode`, `prog-mode` and the languages, such as
`rust-mode`): it shows the buffer again in that mode, keeping point, so
`M-x text-mode` shows an Org file's raw text and `M-x org-mode` renders it
again. A file opens in the mode its type picks; `*log*`, `*help*`,
`*interaction-stats*`, `*files*` and commit views keep theirs. The modeline shows
the buffer's mode at its right end, as `(Org)`.

Additional major modes registered for a session appear under their qualified
names in `M-x`. File opens, previews and buffer returns use that session's mode
rules, and derived modes inherit the capabilities they do not override.

#### File information

`x i` opens temporary file information with the path, permissions, modified time
(with its UTC offset), available Org ID, and recent Git commits (outside a Git
repository that section is left out). `q`, `ESC`, or `C-g` closes it. The file
facts are fetched once; its layout adapts to terminal resizes. `s` cycles the
information panel's visual skin without fetching those facts again.

### Source files

Clicking a source file link opens a syntax-highlighted source view inside `pere`;
`b` returns to the previous buffer; `q` closes the source buffer and returns. As in Org and Markdown, arrows and
PageUp/PageDown move point, and the view scrolls only when point would leave it;
Space scrolls a whole page and point keeps its screen row. The mouse wheel
scrolls the view and keeps point on screen. The source view hides line numbers
and highlights the selected line.

Source and raw text buffers wrap long lines by default, at word boundaries with
capped continuation indentation. A colored `↩` marks a continued row; `↪` marks
an indented continuation. These are display marks and do not change the file.
Arrows, paging and the wheel move through display rows. Search, clicks and marks
retain exact source positions when a window resizes or its wrap style changes.

The single `line-wrap-style` setting selects the implementation (see
[Source wrapping settings](#source-wrapping-settings)). With wrapping off, each
source line occupies one row. Point, search and restored marks scroll the window
horizontally as needed. A colored left gutter indicates text hidden to the left;
a colored right ellipsis indicates text hidden to the right. Each window keeps
its own horizontal offset, while all windows sharing a buffer use its wrap style.
CLI output keeps its existing layout.

Configuration files use `conf-mode`: `.conf`, `.ini`, `.cfg`, `.properties`,
`.desktop`, systemd unit files (`.service`, `.socket`, `.timer`, `.target`,
`.mount`, `.automount`, `.network`, `.netdev`), and `.env`, `.editorconfig`,
`.gitconfig`, `.gitmodules`, `.npmrc`, `.yarnrc`, files named `config`, and the
other configuration names Emacs recognizes (`Pipfile`, `.flake8`, `.hgrc`,
`.mailmap`, `.Xresources`). Existing filename rules
choose specialized grammars, including INI, nginx, Git and environment files.
Unrecognized configuration filenames use conservative generic configuration
highlighting for comments and quoted values. Source buffers, previews and directory
content excerpts share these rules; highlighting preserves the file's exact text.

File names follow the stock Emacs rules for the modes peregrine has: shell
startup files such as `.bashrc`, `.zshrc` and `.profile` and `PKGBUILD` open
in the shell mode, `go.work` with the Go module files, `Containerfile` as a
Dockerfile, `.mk` and `.am` as makefiles, `.emacs` as Emacs Lisp, and
`SConstruct` as Python. A shebang naming any common shell, `make` or
`emacs --script` picks the matching mode. Name patterns match as in Emacs:
any name ending in `makefile`, `Dockerfile.prod`, `app.conf.local`,
`index.html.erb`, and system files such as `/etc/fstab` and `/etc/pam.d/*`.
A backup or version suffix (`~`, `.~2~`, `.orig`, `.in`, `.bak`, `.1.2`) is
ignored when nothing matches the full name, so `Makefile.in` is a makefile
and `main.c.orig` is C. When no name rule matches, an image or zip signature
or an HTML document start in the first bytes picks the image, archive or HTML
mode.

Automatic mode selection reads the already loaded text, with no extra file probe.
Explicit mode choices and provider MIME types take precedence. For ordinary files,
the order is a first-line `-*- mode: python -*-` cookie (second line after a
shebang), a trailing `Local Variables:` block's `mode:` entry, a supported
shebang, content magic, then filename rules. Cookies also accept `-*- python -*-`
and registered names such as `core/python-mode`; local variables are data only,
so `eval:` entries never execute. The same two forms also set a buffer's fill
column (see Reflow). Unknown, malformed or conflicting declarations
fall through to the next rule. Generated buffers keep their provider mode.

Detection decodes at most 4 KiB at each end of the snapshot; it does not scan
the middle to validate UTF-8 again. Local-variable
blocks require matching comment prefixes/suffixes and an `End:` line. Shebangs
recognize Python (including numbered interpreters and `uv`), POSIX/Bash-family shells,
Node and Nushell, directly or through `/usr/bin/env`, including `-S`, environment
assignments and common env options. Magic recognizes `%YAML` directives; a leading
`---` selects YAML only for otherwise ambiguous fundamental, text or config files,
so Markdown front matter keeps Markdown mode. These rules are shared by startup,
file opening and previews; changing a buffer's mode explicitly preserves that
choice on reload. Named source modes select their own syntax grammar even
when a cookie or shebang contradicts the filename.

YAML (`.yaml` and `.yml`) uses `yaml-mode` and follows the selected source wrap style.
Literal `|` scalars color clear shell or Python bodies in that language, retaining
indentation and original source positions. Detection samples at most 8 KiB per
body on the source worker. Ambiguous or mixed bodies use plain text; folded `>`
scalars keep ordinary YAML styling. YAML outside a literal body keeps its own
colors. Quoted values and comments do not introduce embedded blocks.

| Key                 | Action                                                                                          |
|---------------------|-------------------------------------------------------------------------------------------------|
| `RET`               | Follow the source link under point, or the first link on the current displayed row                 |
| `C-s`, `C-r`, `/`   | Search source text                                                                              |
| `M-t`               | Open a hierarchical, searchable imenu picker of symbols                                         |
| `f 0` to `f 5`      | Set the fold depth for source symbols; `f 0` opens everything                                   |
| `r`                 | Search every mark in the global ring, this file's included                                      |
| `g m`               | Search only this file's marks                                                                   |
| `b`                 | Return to the last mark                                                                         |
| `t`                 | Show the symbol tree; focus it if only one pane fits or it is already open; in the tree, accept |

Source marks remain available when the same file is reopened. In the symbol
tree, arrows or `j`/`k` select a symbol, `/`, `C-s`, or `C-r` searches that
tree. Its selection previews the source; Enter keeps that position and
focuses the contents. The companion layout and cancel keys are the same as
for the heading tree.

Rust, Python, JavaScript (including `.mjs`), TypeScript/TSX, Go, Emacs Lisp,
C, Bash, SQL, Haskell, Lean, Nushell, LaTeX, JSON and TOML have tree-sitter outlines.
Haskell mode covers `.hs` and `.hs-boot`; literate `.lhs` and `.hsc` files
retain their fallback mode. Haskell colours use the bat/syntect syntax.
Lean outlines label theorem declarations as `theorem`.

Many more languages have a mode with syntax colours, a modeline label and a
listing icon, but no outline: XML, Perl, Ruby, Lua, PHP, Java, C#, Elixir,
Tcl, Singular, AWK, Scheme, Common Lisp, CMake, Fortran, Pascal, assembly, diffs,
reStructuredText, Windows batch, BibTeX, man pages, VHDL and Verilog, as in
stock Emacs, and Zig, Kotlin, Swift, Scala, Dart, Julia, OCaml, F#, Erlang,
Clojure, Elm, Nim, Crystal, R, Groovy, Terraform, Protocol Buffers, GraphQL,
Solidity, Svelte, Vue, PowerShell, fish, Typst, Sass, CoffeeScript, D,
Puppet, Racket, GLSL, WGSL, Jsonnet and Odin, and the Python family: Cython,
Starlark (Bazel `BUILD`, `.bzl`, `Tiltfile`), Snakemake and xonsh. Jupyter
notebooks open as JSON, and `.gyp`, `wscript` and `.vpy` files as Python. A Ruby, Perl, PHP, Lua, AWK,
Tcl, fish, R or other interpreter shebang selects its mode too, and an XML
declaration selects XML for a file whose name says nothing more specific.
LaTeX outlines include sections, labels, macros and environments. The new query-based
outlines support files up to 2 MiB. Other source files still open with bat highlighting.
On a file without an outline, `t` and `M-t` say "No outline for this file" and open nothing.

Rust, Python and Go are coloured by tree-sitter: a file of up to 4 MiB is
parsed once, in the background, for both its outline and its colours, and the
colours are kept without the parse. Until that parse lands, and for larger
files, rows on screen are coloured from a parse of the lines around them, so a
deep jump is coloured at once. The capture faces under [Faces and
colours](#faces-and-colours) set these colours.

#### Type information at point

In a live Rust source file, pausing on a symbol for half a second shows its
available type or signature in the echo area, such as `let index: usize`.
This uses the same warm rust-analyzer connection as LSP definition lookup:
`ra-multiplex status` must list the file's project. Opening `pere` does not start
a cold server or index the project. Unsupported modes and unavailable or empty
hover responses keep ordinary echo behavior; unavailable information retries
quietly after ten seconds.

Moving point or changing windows cancels stale information. Prompts, notices
and link hover take priority. The hint uses the shared echo row and fits its
width; keywords and types use the current source syntax theme. Theme changes
recolor the cached signature without requesting it again. Full hover documentation
is omitted. Historical views do not request
live language-server information.

#### Header and modeline

In source buffers, the header shows the current enclosing symbol and its parents,
even when their declarations are visible. Org and Markdown show heading ancestors
whose own lines are off screen. The header follows point, including during
fast scrolling. A shrinking breadcrumb may keep its names for up to 250 ms
while point remains inside those sections. When point leaves a section, its
name drops immediately.

When space permits, the modeline shows the full file path with `~` for the home directory. The directory is dimmer
than the filename. Hovering a directory segment makes it bold; click a segment
to open directory search there, or click the filename to open its directory.
Narrow windows use the shorter file label. When it fits, a revision-pinned file
shows its `@revision` suffix; the suffix itself is not a click target. These pointer
actions are named
`core/modeline-hover-path` and `core/modeline-open-path`.

Embedded headline links keep their individual link faces in the header. Hover
highlights only the link under the pointer; surrounding text keeps heading
navigation.

### Links and definitions

`M-.` searches the project for the definition of the symbol at point. Nothing on screen
changes while the search runs. A unique result then opens directly, several open
a picker, and none or an error only leave a message in the echo area. Point
lands on the first character of the definition's name and only that name
pulses. A key or
click before the search ends cancels it and acts as usual.
Each major mode names the xref backends `M-.` asks, in priority order. They run
at once. Once a backend finds a definition, earlier backends have up to 250 ms
to answer before that result opens. Remaining work is cancelled, so a late answer
cannot move point again. A backend error is reported only if no backend finds
definitions or mentions. Source modes ask these backends:

- `core/xref-locals` parses the buffer with tree-sitter and finds the binding
  the name at point refers to by scope: a `let` or parameter, a loop, match or
  destructuring variable, a closure or lambda argument, or a function, item or
  top-level variable defined in the same file. An inner binding shadows an
  outer one; visibility follows the mode's declaration rules. It covers Rust,
  Python, JavaScript, TypeScript, Go, Emacs Lisp, C, Bash, Lean and Nushell; a field, method, path
  segment or imported name passes to the next backend, as does `M-.` on a
  function's own name, so the project search can list its other definitions.
- `core/xref-lsp` asks a language server that already serves the project,
  for Rust buffers: the rust-analyzer that `ra-multiplex` runs for your editor
  when its workspace is the project root. It attaches through
  `ra-multiplex client` and keeps the connection for the session, but never
  starts a server of its own, so it costs no indexing. Its requests time out
  within a few seconds; a definite answer from project search waits only the
  250 ms grace described above. It finds methods, fields and names from other
  files and crates exactly.
- `core/xref-dumb-jump` searches the project's files of the same language.
  `rg` first finds files containing the name; the mode's tree-sitter query then
  confirms declarations and their exact name positions. Functions, macros,
  types, fields, variables and modules come from syntax rather than matching
  lines, so declarations inside multiline comments and strings are excluded.
  JavaScript searches include `.js`, `.jsx`, `.cjs` and `.mjs`; TypeScript
  searches include `.ts`, `.mts`, `.cts` and `.tsx`. C, Bash, SQL, Haskell,
  Lean, Nushell and LaTeX use the same search. Haskell searches `.hs` and
  `.hs-boot`; operator and qualified-name resolution are not supported. In
  LaTeX, `M-.` on `\ref{sec:intro}` finds
  `\label{sec:intro}`, and `\widget` finds its macro definition.
  The text around the name can narrow the definition kind. Files over 2 MiB
  are excluded from declaration search. If no declaration is found, the other
  lines mentioning the name appear under `Mentions:`; a single mention opens
  directly and says so in the echo area.

- `core/xref-ctags` reads an existing `tags` file at the project root for source
  modes without a grammar, including fundamental mode. It never runs ctags or
  builds an index. Decimal line addresses and literal searches beginning with
  `^` are supported; compound Ex commands and general regular expressions are
  skipped. Relative paths use the index directory or its `TAG_PROC_CWD` field.
  Targets must remain inside the project. A fresh source snapshot must contain
  the name once on the indexed line; ambiguous or stale entries are skipped.
  A literal pattern can relocate a moved declaration when it matches uniquely,
  or its `line:` hint still identifies a matching line. The index is limited to
  8 MiB, individual records to 64 KiB, and source files to 2 MiB. UTF-8 indexes
  and source text are supported, with up to 400 distinct matching records
  examined and 80 unique results. Regenerate the
  index after source changes; numeric addresses alone cannot detect every stale
  definition. This backend supplies definitions only.

`M-k` (`core/xref-find-references`) lists the places that use the symbol at
point, its definition included, with the same backends. References wait in
priority order without a grace, preserving the language server's exact list.
Results are the uses of a local binding by scope, everything the warm language
server knows for Rust, otherwise every line naming the symbol as a whole word, outside comments
and strings, in the project's files of the same language (lexical, so it can
include unrelated uses of the same name). The list reads in order, the current file first; a single use opens
directly.

The `M-.` and `M-k` picker previews the selected result in the window, as the
mark picker does: the window shows the result's file with point on the name,
and every result in that file is highlighted with the search faces, the
selected one in `isearch` and the others in `lazy-highlight`. A result in the
file you started from moves its own view. `RET` opens the selected result;
`C-g` or `Esc` puts the window back as it was.

The symbol at point follows the mode's characters, so an Emacs Lisp name such as
`pere-open-file`, a JavaScript name such as `$el`, a Nushell name with hyphens,
or a LaTeX macro or label such as `\widget` or `sec:intro` is one symbol.
Local lookup is syntactic: shell dynamic scope, imports and Lean elaboration
pass to project search where the local query cannot prove a binding. SQL names
are matched exactly, without database-specific case folding.

In Org documents, link descriptions may span source lines. The viewer renders
the label before wrapping the surrounding paragraph, and each wrapped part
follows the same target. Plain output keeps the Org syntax and source line breaks.

In Org documents, click an anchor sigil to list the links that resolve to that
anchor in the current document. `M-x org-anchor-backlinks`
(`core/org-anchor-backlinks`) uses the anchor at point or on the current displayed
line. The read-only `Backlinks:` menu uses the shared location chooser, including
when there is only one result. Moving its selection does not preview or move the
document. `RET` visits the selected link; `b` returns to the anchor. `C-g` or `Esc`
closes the menu. With no matching links, the echo area says "No backlinks found".

Backlinks include actual Org links such as `[[name]]`, `[[#name]]` and a same-file
`file:` link that resolves to the selected anchor. Literal code and verbatim
text, source and example blocks, export blocks and comment blocks do not supply
backlinks. Links to other documents or to a different target are excluded.
Ctrl-click on the anchor keeps the ordinary other-window link behavior.

A `file:` or `file-rev:` link whose current target is a directory opens directory
mode there in the current window, using the same view as `x d`. Home-relative
paths, spaces and directory symlinks are supported. `C-g` or `ESC` returns to the
invoking buffer. A current working-tree directory takes precedence over a
pinned revision; a directory that exists only in Git history reports that it
exists only at that revision. Historical files continue to open from the pinned
revision when no current file exists.

After a link lands, its target line pulses briefly. Background opens, buffer
returns and previews continue during the animation. Resizing preserves the
animation; reloading or replacing the document ends it.

When following a link fails, the echo area identifies the cause, such as a
missing local anchor, an empty file path, an unsupported link type or a malformed
slash-delimited regular expression. Alt-click remains available for custom link
types handled by the external editor.

#### Link preview

`M-x org-link-preview-mode` toggles a link preview in Org and Markdown
buffers. It is off by default.

| Key or command                  | Action                             |
|---------------------------------|------------------------------------|
| `x p` (Org)                     | Toggle the link preview mode       |
| `M-x org-link-preview-mode`      | Toggle in Org and Markdown buffers |
| Left click in preview           | Open at the clicked source point   |

The preview follows the link under the mouse, including links in the header,
then the link at point, then the first link on the current visual row. It does
not look across other wrapped rows of the same source line. Enabled mode is
window-local and survives buffer reloads and live provider refreshes. Through a
reload every window, selected or not, keeps showing its last preview until the
replacement is ready, without moving point.

If the preview already has a cursor-selected target when you hover a link, the
last hovered preview stays visible when the pointer leaves. This also applies
while the cursor-selected target is loading. Moving point within the same visual
row releases it. Moving to another visual row releases it when that row has an
eligible link; an unlinked row keeps it. After release, selection follows point
and the first link on its visual row again. Hovering another link always takes
precedence. Preview wheel scrolling and rewrapping do not release the retained
hover selection. Reloading the buffer or disabling the mode clears it.

The preview appears on the right when enough width is available, or above
contents on narrow screens. Wide but short windows keep it on the right. Right
placement keeps enough contents width to
retain the selected link. Very small windows show contents alone. Prompts,
search and menus hide the top preview; closing them restores the current
target.

While the mode is enabled, the pane stays open even on rows without links.
It is blank until the first target is available, then retains the last preview
between links and while the next target loads. All link previews load in the
background without holding point movement. No loading header is shown.
All preview windows omit their header line and use the reclaimed row for
content. On wide screens a faint inset border encloses the link preview content
and filename modeline, with one blank row outside the bottom edge. Right panes
with fewer than twelve rows omit that box, modeline and padding, using every row
for content and a vertical divider in the existing gap. On narrow screens the
preview starts at the top and uses the full width, with one separator below it
and no modeline or padding. The preview has no echo area.

Previewing keeps the current buffer, point, folds, zoom and navigation history.
Use `RET` or click the link to follow it. Local and file links use the same
resolution as following them. Links in registered resources use their provider,
including generated buffers without a source file. Ambiguous filesystem IDs,
web links and historical directory targets show an explanation. Local directory
links use the same bounded listing preview as a directory selected in `x d`,
sized to the preview pane. Unreadable entries keep that listing's existing
notice. Where present, the preview modeline shows the file name. Scroll the wheel
over the preview to browse it without moving contents point or changing the
selected link.

Left click enters the displayed file at the clicked source line and column,
including when the clicked text is a link. Border, separator, retained modeline
and unmapped padding clicks do nothing. `q` returns from another file; `b` returns
to the previous point after a same-file click.

#### Storing links

| Key | Command           | Action                                            |
|-----|-------------------|---------------------------------------------------|
| `c` | `core/store-link` | Copy an Org link to point to the system clipboard |

`c` copies the best Org link to point, as Emacs's `org-store-link` does, and
shows it in the echo area as `Stored: ...`. With the tree focused, the selected
entry counts as point.

| Point                                  | Link copied                                  |
|----------------------------------------|----------------------------------------------|
| Org heading (or its body) with an `ID` | `[[id:UUID][Heading text]]`                  |
| Org heading without an `ID`            | `[[file:PATH::*Heading text][Heading text]]` |
| Source file, or Org/Markdown text      | `[[file:PATH::LINE TEXT]]`                   |

The heading text leaves out the TODO keyword, priority, tags and statistics
cookies. The line text is point's line trimmed, without a leading `#` or `*`
run; an empty line names the nearest non-empty line above it, and a file with
none gets a plain `[[file:PATH]]`. Org links have no escape for brackets, so a
heading with brackets in its text gets the line form, and a line with brackets
keeps its longest part without them that still searches for text. A line that
would read as another kind of search (a number, `line:`, `id:`, `<<target>>`
or `/regexp/`) counts as empty. `PATH` is absolute, written from `~/` under
the home directory. A buffer showing a file at a revision (opened from a
`file-rev:` link to a file no longer present) copies `file-rev:REV:PATH`, which
opens the file again if it comes back and that revision otherwise, like every
`file-rev:` link. Generated buffers such as `*log*` and `*help*`, and
standard input, have no file to link to, and a file whose name holds control
characters gets no link.

The clipboard is reached through the terminal with OSC 52, so it works over SSH.
Inside tmux, the server needs `set -g set-clipboard on`; tmux then also keeps
the link as its newest paste buffer. A link longer than 64 KiB, base64 encoded,
is not sent, and the echo area says so.

#### Source links

Source links can target declarations by hierarchy, for example
`[[file:source.rs::symbol:graph/algorithms/shortest_route][route]]`. A unique
name also works as `::*shortest_route`; ambiguous names require their parent
path. Path segments match bare names without generics: `Foo/new` finds `new` in
`impl<T> Foo<T>`, a trait impl answers to `Display for Foo`, and `Foo` alone
means the type's definition rather than its impl blocks. Go methods sit under
their receiver type, as in `A/String`. A name that itself contains `/`, such as
Elisp `my/open` or a JSON key `"src/lib"`, matches as a whole before the target
is split into a path.

When a file type has no outline, or the outline has no such symbol, the link
still opens: at the first line containing the symbol's name, or at the top, with
the reason in the echo area. A `line:` target past the end of a source file
fails like one in an Org file ("line N is outside the file") and leaves you
where you were.

#### Web links

Org links and bare `http://` or `https://` URLs in source comments (after `//`,
or on lines starting with `#`, `/*` or `*`) are drawn in the link face and can
be clicked to follow. An Org link shows only its description, as in an Org
document (`[[https://example.com][the docs]]` reads `the docs`), or its target
when it has none; hovering it echoes the target, and search matches the text
as drawn. A bare URL shows as typed and ends before trailing punctuation such
as `).` and an unmatched closing bracket. Org and Markdown
prose link bare `http://` and `https://` URLs the same way (headings,
paragraphs, list items, table cells, comments), and they hover and open like any
link, with the same prompt.

A URL is not linked inside code, verbatim or math, a Markdown code span, a
source, example or quote block, a drawer, another link (bracket or Markdown link
text), or right after a letter or digit; it ends at whitespace, `<`, `>`, `"`,
`|` or a backtick.

#### Link base directories

An Org property drawer may declare `:BASE-DIRECTORY: DIRECTORY`. Relative
`file:` and `file-rev:` links in that node and its descendants use this directory;
a nested declaration overrides it. Relative directory values resolve from the
inherited directory, or from the declaring source's captured working directory
or file parent when no ancestor declares one. Included links do not rebase an
ancestor declaration against their own member file. An absolute child declaration
replaces its ancestors, including an invalid ancestor value. A property drawer before the first heading
applies throughout the document. `~/` directory values expand the home directory.
Empty or invalid directory values report a link error. Relative values also
require a known absolute working directory or source path.

Absolute link paths, `~/` link paths and links without this property retain their
usual behavior. The directory changes only authored file paths: revision and
selector spelling, provider authority, physical source positions and editor
handoff origins remain unchanged. Property examples in literal blocks are inert.
Following and passive preview use the same inherited directory, including in
stdin and generated documents. A local base directory containing `::` remains a
path, separate from the link selector. Controller and external-editor routes
that accept only link text report an explicit error for such a path.

#### file-rev links

A `file-rev:REV:path` link first resolves `path` like an ordinary `file:`
link and opens the current file without a revision label. Only when no current
file resolves does `pere` look for it at `REV`, trying the document's repository
and enclosing Git repositories before reporting a missing revision.

This order is intentional. A `file-rev:` link names a file, and the revision
is only a fallback that keeps the link working after the file moves or is
deleted; it is not a way to view old content of a file that still exists.
For that, pipe the revision in: `git show REV:path | pere --stdin --as path`.

A `.pere-related-map` file next to the document or in a parent directory up to the project root can add other
repositories and rewrite paths saved on another host. Paths on the right are
relative to the map file unless absolute or prefixed with `~/`:

```text
repo ../../other-project
map /Users/tavis => /home/tavis
alt-root: ../../main-project
```

The original path is tried first; each mapping is a path-prefix rewrite.
`alt-root:` sets the named project file picker's initial search root for files under the map file's
directory. `C-l` then moves upward from that root.

#### Commit views

A commit hash in Markdown backticks links to a commit view: `git show` output
colored by `delta`, which runs with `--no-gitconfig` and without
`DELTA_FEATURES`, `DELTA_NAVIGATE` and `DELTA_PAGER`, so personal delta settings
such as hyperlinks or side-by-side cannot break the layout. Without `delta` on
`PATH`, the commit view shows plain `git show` output.

A commit view has an outline: Summary (subject, author and dates), Stats (the
diffstat) and Files, with a heading per changed file (`old → new` for a rename)
and per hunk, labelled as `delta` labels it (`1254: struct Cli {`). `t`, `M-t`
and the header use it as they do a source file's symbols.

### Mouse

In document contents, `RET` (`core/org-enter`) follows the link under the
cursor, or the first link on the current displayed line when point is outside a
link. A point just after a link's last character counts as on that link, so
after a forward search, or `C-e` at the end of a row that ends in a link, `RET`
opens the link just before point. Between two links that touch, it opens the
one holding that character. A line without links leaves the buffer unchanged.
Source contents use the same command and precedence when their major mode supports comment links;
Fundamental mode keeps those links literal. Enter in source contents does not fold
symbols, and an unlinked row leaves the view unchanged. Link activation uses
the same history and landing behavior as a click.

| Binding                           | Action                                                          |
| --------------------------------- | --------------------------------------------------------------- |
| Left click on an Org anchor sigil | List links to that anchor in the current document               |
| `C-RET`                           | Open the link at point, or first on the line, in another window |
| Ctrl-left-click                   | Open a contents or header link in another window                |
| Left click on a modeline segment  | Open directory search at that segment or the filename's parent  |

`C-RET` and Ctrl-left-click invoke `core/open-link-other-window`. They reuse the
other live window, or split side by side when only one exists and the terminal
fits, then select the destination. The origin keeps its point, viewport and history; same-buffer
folds retain their normal shared ownership. A refused split leaves focus alone.
URL confirmation, editor handoff and directory pickers keep their ordinary
origin-window behavior. Ctrl-left-click on text that is not a link does
nothing; point stays where it was. Any left click in a window's contents ends
a key prefix you have started, as in Emacs.

Clicking beyond the text within a contents row moves point to its displayed
end, as `C-e` does. Visible Org heading stars and TODO keywords accept point
and cursor movement. Framing decoration leaves point unchanged.

Clicking in the window that is not selected selects it first, and dragging the
divider between two windows resizes them (see Windows).
Clicking an Org, Markdown or source link follows it. Alt-click opens a link
externally. Clicking an `http` or `https` link opens the confirmation window
(below). Empty `id:` and `file:` link targets report an error and keep the current
position.

In source files the mouse wheel scrolls the view and keeps point on screen; a
picker's preview follows the selection while the wheel turns.

### Confirmation window

A question the viewer asks before acting outside itself, such as opening a web
link in the browser, appears in a small window over the view: the question as
its title, the whole link (control characters shown as `?`, wrapped over as many
rows as it needs), an `[y] Open` and an `[n] Cancel` button, and a countdown.
With no answer after 5 seconds it answers No by itself. `y` or a click on
`[y] Open` opens the link with `xdg-open` (`open` on macOS); `n`, `q`, `ESC`,
`C-g` or a click on `[n] Cancel` closes it. While it is open, other keys, pointer
motion, the wheel and clicks outside its buttons do nothing, and `M--` still
quits. Answering yes queues the launcher immediately; point movement remains
available while it runs. The echo area and `*log*` first show a pending request
number, then success or one failure with the URL and the same number. The
launcher has a 15-second deadline. Quitting cancels pending launches; a browser
left running after a successful launcher exit remains open.

| Key                    | Command            | Action                         |
|------------------------|--------------------|--------------------------------|
| `y`                    | `core/confirm-yes` | Answer yes: open the link      |
| `n`, `q`, `ESC`, `C-g` | `core/confirm-no`  | Answer no and close the window |

### Survey mode

`core/survey-mode` answers a batch of questions in an Org file and submits each
answer for saving as it is given. A question is a plain list item with a
checkbox, usually carrying links to explore; the questions are grouped under
headings that may have an `[n/m]` or `[n%]` statistics cookie. A file whose
preamble has `#+pere_survey: t` starts in the mode; `M-x core/survey-mode`
toggles it in any Org buffer. The modeline shows `(Org Survey 3/51)`: the
answered and total questions.

```org
#+pere_survey: t
* Closes [1/2]
- [ ] C123: close as delivered? [[file:../C123/index.org][card]]
- [X] C59: park? [[file:../C59/index.org][card]] → other: keep only code-block styles
```

The keys act on the question at point (the item containing point, else the
next item on its line). An answer ticks the checkbox, ends the item's own last
text line (before any nested list) with `→ yes`, `→ no` or `→ other: TEXT`,
replaces an earlier answer and updates the heading's cookie, which counts the
checkbox items of that heading's own section.

One worker saves answers in order. After a successful save, the file is
reloaded and point moves to the next unanswered question. Up to 32 survey
commands typed during saving or reloading wait in order; a full queue refuses
the new command with an echo message. Each queued command uses the newly
reloaded text and point, so rapid `y n y` answers successive questions.

A write is refused when the file on disk no longer matches the buffer; `C-l`
reloads it first. The new text goes to a temporary file in the same directory,
with the original's permissions, and replaces the file by rename. A failed
write stops replay: the echo says the write failed and counts the discarded
answers, while `g l` shows the full error and file. A saved answer whose reload
fails remains saved; the viewer keeps its accepted display and offers `C-l`.

Navigation remains available during a save. An admitted write finishes against
its original file, while unstarted survey commands are discarded with a
notice if their originating view, resource, mode or survey activation changes.
No completion moves point in the newly selected view. Returning to a stale
survey uses `C-l` to show its saved text. Only one survey save pipeline runs
at a time; answers for another survey are refused as busy until it settles.

Quitting with pending survey saves shows `Saving survey answers…` and waits
for them, and for a pending `M-x` history write, for about two seconds.
Successful completion exits. A survey write failure or timeout keeps the
viewer open with an error; a timed-out admitted write continues to a
collected result. Quitting again after reviewing the error is
an explicit new request.

Only local files whose shown text is the file as written (no `#+include`)
can be surveyed. Links work as usual, and `q` returns to the survey with point
and folds kept. These keys shadow the global ones only while the mode is on,
and not while a search, picker, prompt or the tree has input.

| Key | Command                            | Action                                                   |
|-----|------------------------------------|----------------------------------------------------------|
| `y` | `core/survey-yes`                  | Answer yes                                               |
| `n` | `core/survey-no`                   | Answer no                                                |
| `o` | `core/survey-other`                | Answer with text read in the minibuffer (prefilled)      |
| `u` | `core/survey-clear`                | Clear the answer: `[ ]` again and no marker              |
| `N` | `core/survey-next-unanswered`      | Move to the next question without an answer              |
| `P` | `core/survey-previous-unanswered`  | Move to the previous question without an answer          |

In the `o` minibuffer, `RET` saves the text (one line), `ESC` or `C-g`
cancels, and the minibuffer editing keys work as in every prompt.

### Echo area and log

#### Echo area

The modified time flashes at the far right of the echo area when a file opens.
The position appears briefly in the echo area when it changes, then fades;
messages take its place. A message lasts until the next command: a key other
than `C-l` (movement, `b`, `q` and the rest), a wheel scroll or a click clears
it, and a buffer left for another file keeps none, so no message outlives the
action it reported, and accepting a picker result clears one too; `*log*` keeps
them all.

A message wider than the row (one column short of the screen, as the modeline
is) loses the middle of its longest path, or the middle of the message, so the
reason stays visible.

#### The log buffer

`g l` or `M-x messages` shows `*log*`, the in-memory message log; `q`, `ESC` or
`C-g` goes back to the buffer before it, and `g l` on `*log*` stays there. File
opens are recorded in `*log*` without appearing in the echo area; errors still
appear there. Every link a click follows or opens is recorded with its target:
`Following` for a heading, ID or file link, `Opening … externally` for an
Alt-click, and for a web link the question (`Opening … in browser: asking`)
followed by pending admission and its completed result (`Opened … in browser`),
or its cancellation (`Did not open …: declined` or `no answer in time`).
Accepted requests retain a request number in pending and completed messages;
an opener that fails, times out or exits with an error adds one
`ERROR` entry. An internal error in a background thread appears in the echo area
and `*log*`, and a background job that panics reports the same detail. `*log*`
keeps the most recent 1000 entries.

Each entry is its own Org heading: a level keyword (`INFO`, `WARN` for a partial
project scan or a duplicate Org ID, `PERF` for a frame over the 8 ms budget, a
start over 16 ms to the first frame, or a file the fast Org renderer does not cover
yet, drawn by the slower reference renderer instead (once per file and construct,
with the construct's line), `ERROR`), the time to the millisecond, and
a one-line summary; details such as the files that share an Org ID or the rest
of a multi-line error are the heading's body; a `PERF` entry lists the frame's
phases (input, update, code hold, canvas, terminal write) and what was on
screen, and never shows in the echo area. File names are links to the file.
Message text shows as typed, as in `*help*`: stars, `=`, `~`, backticks,
`\alpha` or `<<target>>` in a message are never read as Org markup, while a
bare `https://` URL in it is still a link.

Heading movement, `t`, `M-t` and folding work on entries as on any Org file.
While `*log*` is shown it follows new entries: with point on the last entry,
point moves to each new one, as in Emacs's `*Messages*`. A file opened from a
`*log*` link returns to `*log*` with `q`. Crash reports, with file, line and any
backtrace, print after the terminal is restored.

#### The log on disk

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

### Extension configuration

The experimental WebAssembly host builds with the `ext` feature; default builds
stay Wasmtime-free. The existing `config.toml` reader accepts extension directories:

```toml
[extensions]
directories = ["extensions/demo", "/opt/peregrine/extensions/example"]
```

Relative paths resolve against the directory containing `config.toml`. Startup
retains the list without opening, scanning or checking those directories. The
live integrations for outline requests and extension command discovery are still
being built. Configuring the list alone does not activate an extension.

Each directory holds `manifest.toml` and its pinned component. The manifest
specifies a unique top-level `namespace` (`core` is reserved), `component` as a
relative path without `..`, and `sha256` as 64 lowercase hexadecimal digits.
Optional `capabilities` declare `kind = "outline"` with a qualified
`mode`, or `kind = "command"` with a qualified `name` and `doc`. Names may nest
beneath the extension's root; session registration enforces ownership. `grants`
must be empty: no host imports are available yet. An unknown capability or grant,
an incorrect pin, or a disagreement with an optional `describe` export refuses
the candidate before it is installed.

The metadata format also accepts `modes` records with a qualified `name`, a
built-in `parent`, `label`, `doc` and optional literal `rules`. Each rule has
`kind` (`extension`, `name` or `path`) and `text`. Commands may declare a
`binding` and an `interactive` table with `requires` and `standalone-pick`.
The default requirement is `window-input`. Accepted requirements are
`window-input`, `document`, `outline`, `links`, `whole-file`, `file-edit`, `reload`,
`mode-update`, `editor`, `file-info`, `multiple-windows`, `can-split`, `narrowed`
and `tree-visible`; `standalone-pick` defaults to false.
These records prepare an atomic successor catalog; live activation is pending.
Outline metadata may name a declared derived mode, but live outline registration
is currently refused, including document parents whose trees use heading facts.

### Faces and colours

Every colour the viewer draws is a named face, as in Emacs: `org-level-1`,
`org-todo`, `link`, `hl-line` and the rest in the table below. The built-in
faces make up the default theme. A faces file changes any of them. `pere` reads
it once at start-up, before the first frame, from the first of:

1. the file `PERE_FACES` names, to try a file without touching your own;
2. `$XDG_CONFIG_HOME/peregrine/faces.toml`;
3. `~/.config/peregrine/faces.toml`.

No file at the default places leaves the default theme. `--print` output uses
the faces too; with no faces file it is unchanged.

Each face takes any of `fg` and `bg` (`"#rrggbb"`, `"#rgb"`, or `"default"`
for the terminal's own colour) and `bold`, `italic`, `underline`, `dim`,
`strike-through`, `inverse-video` and `overline` (`true` or `false`). A face
or attribute the file leaves out keeps its value from the layer below.

The file holds named sparse themes under `[themes.NAME]`, the list `active` of
themes applied at start-up (in order, a later theme winning where two set the
same attribute), and your own faces under `[faces]`, applied last. For
example, a cool gradation of heading colours kept as a theme and made active,
and your own link colour:

```toml
active = ["cool-headings"]

[faces]
link = { fg = "#7aa2f7" }

[themes.cool-headings]
org-level-1 = { fg = "#5fd7ff", bold = true }
org-level-2 = { fg = "#5fafff", bold = true }
org-level-3 = { fg = "#5f87ff", bold = true }
org-level-4 = { fg = "#8787ff" }
org-level-5 = { fg = "#af87ff" }
org-level-6 = { fg = "#af87d7" }
org-level-7 = { fg = "#8787af" }
org-level-8 = { fg = "#6c6c8a" }
```

An unknown face, attribute or theme name, a bad colour or a file that is not
valid TOML is reported once in `*log*` (and briefly in the echo area); the
rest of the file still applies. Output without the viewer (`--print`,
`--tree`) prints the problems on stderr.

Syntax colours in source files and source blocks come from a syntax theme;
the frames, links and targets drawn around them are faces. A theme chooses
one of bat's themes with the setting `syntax-theme` beside its faces:

```toml
[themes.nord-frost]
syntax-theme = "Nord"
org-level-1 = { fg = "#88c0d0", bold = true }
```

The topmost theme in the stack that sets `syntax-theme` decides (the file's
`[faces]` may set it too, over every theme). With none, `pere` takes the
theme your own `bat` would use, read once at start-up in bat's order:
`BAT_OPTS` if set, else `/etc/bat/config` and then your bat config file
(`$BAT_CONFIG_PATH`, else `config` in `$BAT_CONFIG_DIR` or
`~/.config/bat/`), and then `BAT_THEME`, `BAT_THEME_DARK` and
`BAT_THEME_LIGHT`, which win. `pere` never asks the terminal for its colour
scheme, so bat's `auto` takes the dark theme. Custom themes in bat's cache
are not read; a theme name the built-in bat lacks is reported in `*log*`.
Without any of these, source files, source blocks and `--print` use bat's
`Monokai Extended`. Tree-sitter source modes also use the named syntax faces shown by
the viewer. A printed source excerpt starts fresh syntax
context at the excerpt. A name bat does not know is reported in
`*log*` with the names it does, and so is a theme drawn from the terminal's
palette (`ansi`, `base16`, `base16-256`), which the viewer cannot draw; the
theme's faces still apply. `bat --list-themes` lists bat's themes, though the
bat installed on your system may be another version than the one built into
`pere`.

In a source file coloured by tree-sitter (Rust, Python and Go), each highlight capture
also has a face over the syntax theme: `syntax-keyword`, `syntax-string`,
`syntax-function` and the rest in the table below. These faces are empty by
default, so a capture keeps the syntax theme's colour for it; a theme or your
`[faces]` sets only what it names over that colour. A narrower face such as
`syntax-keyword-storage` (`fn`, `let`) inherits what its family face
`syntax-keyword` sets, attribute by attribute, unless it sets the attribute
itself. Source rows draw the foreground, `bold` and `underline` of these faces:

```toml
[faces]
syntax-keyword = { fg = "#c678dd" }
syntax-keyword-storage = { bold = true }
syntax-comment = { fg = "#7f848e" }
```

Other source files and source blocks are coloured by syntect's grammars and
use the syntax theme alone.

Emphasis and code markers (`*bold*`, `~code~`, a Markdown code span's
backticks) are hidden by default, as with Emacs's `org-hide-emphasis-markers`.
A theme shows them with the setting `hide-emphasis-markers = false`, usually
as an overlay you enable when you want to see the markup:

```toml
[themes.show-markers]
hide-emphasis-markers = false
```

As with `syntax-theme`, the topmost theme that sets it decides. Shown or
hidden changes the width of the text, so a change renders and wraps the
buffer on screen again; `--print` follows it too.

Latencies of 8 ms and more in the statistics tables blend smoothly between
gradient points, each a face: `stats-table-over-budget` at 8 ms, the
`stats-table-slow-NNms` faces at 12, 14, 16, 17 and 25 ms, and
`stats-table-over-frame` at 33 ms and above. A latency between two points
takes a colour on a smooth curve through the points, in steps of a quarter
millisecond, so a theme that changes a point's colour changes the blend around
it.

A face can inherit another, as Emacs's `:inherit` does: it starts from the
parent's colours in the active theme, then its own defaults, then whatever a
theme sets for the face itself. The `directory-entry-*` faces colour the names
and icons in a directory-mode listing this way, so a theme that restyles the
mode-line icons restyles the listing too, and a theme can restyle the listing
alone by naming the `directory-entry-*` faces. The Markdown, Python and
TypeScript entries default to their own colours, away from the directory blue.
`directory-search-match` inherits `lazy-highlight` but sets no foreground and
no bold, so a match in a listing only shades the name in grey and the name
keeps its own colour and weight; the selected row's match stays `isearch`.

| Face                            | Default                                  | Used for                                                               |
|---------------------------------|------------------------------------------|------------------------------------------------------------------------|
| `org-level-1`                   | #afd7ff bold                             | Level 1 headings.                                                      |
| `org-level-2`                   | #c57bdb                                  | Level 2 headings.                                                      |
| `org-level-3`                   | #a991f1 bold                             | Level 3 headings.                                                      |
| `org-level-4`                   | #7cc3f3 bold                             | Level 4 headings.                                                      |
| `org-level-5`                   | #d39ce4 bold                             | Level 5 headings.                                                      |
| `org-level-6`                   | #a8d7f7 bold                             | Level 6 headings.                                                      |
| `org-level-7`                   | #e2bded bold                             | Level 7 headings.                                                      |
| `org-level-8`                   | #dceffb bold                             | Level 8 headings and deeper.                                           |
| `org-headline-done`             | #999999                                  | The title of a heading marked DONE.                                    |
| `org-hide`                      | #242730                                  | The leading stars of a heading.                                        |
| `org-todo`                      | #005fff dim                              | The TODO keyword.                                                      |
| `org-done`                      | #228b22 dim                              | The DONE and CANCELLED keywords.                                       |
| `org-todo-started`              | #ffa500 dim                              | The STARTED keyword.                                                   |
| `org-todo-waiting`              | #ffa500 dim                              | The WAITING keyword.                                                   |
| `org-priority`                  | #ffa500                                  | A heading's priority cookie.                                           |
| `org-tag`                       | #62686e                                  | A heading's tags.                                                      |
| `org-level-number`              | #34373c dim                              | The level number after a heading's bullet.                             |
| `org-comment`                   | #60656f                                  | Comment lines and the COMMENT heading keyword.                         |
| `org-meta-line`                 | #7e7e87                                  | `#+RESULTS:` lines.                                                    |
| `link`                          | #51afef bold underline                   | Links.                                                                 |
| `org-target`                    | #c6a46c bold                             | Link anchors (`<<target>>`).                                           |
| `org-coderef`                   | #c6a46c                                  | Link targets inside source blocks.                                     |
| `org-code`                      | #ffd39b                                  | Inline code, Markdown code spans and fixed-width lines.                |
| `org-verbatim`                  | #7bc275                                  | Verbatim text.                                                         |
| `bold`                          | bold                                     | Bold text.                                                             |
| `italic`                        | italic                                   | Italic text.                                                           |
| `underline`                     | underline                                | Underlined text.                                                       |
| `strike-through`                | strike-through                           | Struck-through text.                                                   |
| `org-emphasis-marker`           | #363a42                                  | Emphasis markers and Markdown backticks.                               |
| `org-date`                      | #1e90ff                                  | Timestamps.                                                            |
| `org-latex-and-related`         | #bc8fcb                                  | LaTeX fragments and environments.                                      |
| `org-superscript`               | #84648e                                  | Superscripts with no Unicode superscript characters.                   |
| `org-subscript`                 | #3c7f88                                  | Subscripts with no Unicode subscript characters.                       |
| `org-checkbox`                  | #7bc275 bold                             | List checkboxes.                                                       |
| `org-drawer`                    | #62686e                                  | Drawer delimiters (`:PROPERTIES:`, `:END:`).                           |
| `org-special-keyword`           | #555555                                  | Property keys and CLOCK outside a logbook.                             |
| `org-property-value`            | #7e7e87                                  | Property values.                                                       |
| `org-logbook`                   | #b1b4b7                                  | Logbook entries.                                                       |
| `org-table-border`              | #62686e                                  | Table borders and rules.                                               |
| `org-block`                     | on #1a1d24                               | Source block backgrounds.                                              |
| `org-block-border`              | #62686e                                  | Source block frames.                                                   |
| `line-wrap-continuation`        | #44484e                                  | The continuation sigil on a wrapped source or table row.               |
| `line-wrap-indicator`           | #5ca5ce                                  | The end marker on a wrapped source row.                                |
| `line-truncation-gutter`        | on #274150                               | The left gutter when source text is hidden to the left.                |
| `line-truncation-indicator`     | #5ca5ce                                  | The ellipsis when source text is hidden to the right.                  |
| `stats-key`                     | #6dbe77                                  | Keyboard events.                                                       |
| `stats-mouse`                   | #dc8bc5                                  | Mouse button and motion events.                                        |
| `stats-wheel`                   | #5ac3d2                                  | Mouse wheel events.                                                    |
| `stats-resize`                  | #efa65c                                  | Terminal resize events.                                                |
| `stats-focus`                   | #aa94de                                  | Terminal focus events.                                                 |
| `stats-paste`                   | #b5ca73                                  | Paste events.                                                          |
| `stats-timer`                   | #919aa5                                  | Timer events.                                                          |
| `stats-file`                    | #e7c464                                  | File change events.                                                    |
| `stats-socket`                  | #649fe2                                  | Socket and controller events.                                          |
| `stats-worker`                  | #e1757c                                  | Worker completion events.                                              |
| `stats-async-preview`           | #6c7ea8                                  | Asynchronous preview events.                                           |
| `stats-mixed`                   | #dcdcdc                                  | Equal dominant event types in one aggregated chart cell.               |
| `stats-guide`                   | #69919b                                  | Statistics labels and the 60fps frame reference.                       |
| `stats-120fps`                  | #50e6f0                                  | The 120fps frame reference.                                            |
| `stats-30fps`                   | #d787af                                  | The 30fps distribution reference.                                      |
| `stats-memory`                  | #e84898                                  | The platform memory plot under the statistics timeline.                |
| `stats-table-header`            | #f5f5f5                                  | The compact statistics table header.                                   |
| `stats-table-aggregate`         | #eeeeee                                  | Aggregate labels and counts in the statistics table.                   |
| `stats-table-event`             | #dddddd                                  | Event-type labels and counts in the statistics table.                  |
| `stats-table-command`           | #cccccc                                  | Command labels and counts in the statistics table.                     |
| `stats-table-fast-00`           | #9bd28a                                  | Green latency ramp, level 1 of 16 (fast to slow).                      |
| `stats-table-fast-01`           | #96cd86                                  | Green latency ramp, level 2 of 16 (fast to slow).                      |
| `stats-table-fast-02`           | #90c882                                  | Green latency ramp, level 3 of 16 (fast to slow).                      |
| `stats-table-fast-03`           | #8bc37d                                  | Green latency ramp, level 4 of 16 (fast to slow).                      |
| `stats-table-fast-04`           | #85be79                                  | Green latency ramp, level 5 of 16 (fast to slow).                      |
| `stats-table-fast-05`           | #80b975                                  | Green latency ramp, level 6 of 16 (fast to slow).                      |
| `stats-table-fast-06`           | #7bb471                                  | Green latency ramp, level 7 of 16 (fast to slow).                      |
| `stats-table-fast-07`           | #75af6d                                  | Green latency ramp, level 8 of 16 (fast to slow).                      |
| `stats-table-fast-08`           | #70a968                                  | Green latency ramp, level 9 of 16 (fast to slow).                      |
| `stats-table-fast-09`           | #6aa464                                  | Green latency ramp, level 10 of 16 (fast to slow).                     |
| `stats-table-fast-10`           | #659f60                                  | Green latency ramp, level 11 of 16 (fast to slow).                     |
| `stats-table-fast-11`           | #609a5c                                  | Green latency ramp, level 12 of 16 (fast to slow).                     |
| `stats-table-fast-12`           | #5a9558                                  | Green latency ramp, level 13 of 16 (fast to slow).                     |
| `stats-table-fast-13`           | #559053                                  | Green latency ramp, level 14 of 16 (fast to slow).                     |
| `stats-table-fast-14`           | #4f8b4f                                  | Green latency ramp, level 15 of 16 (fast to slow).                     |
| `stats-table-fast-15`           | #4a864b                                  | Green latency ramp, level 16 of 16 (fast to slow).                     |
| `stats-table-slow-12ms`         | #4280d6                                  | Slow latency gradient point at 12 ms.                                  |
| `stats-table-slow-14ms`         | #3eaca0                                  | Slow latency gradient point at 14 ms.                                  |
| `stats-table-slow-16ms`         | #b3c752                                  | Slow latency gradient point at 16 ms.                                  |
| `stats-table-slow-17ms`         | #e8cb48                                  | Slow latency gradient point at 17 ms.                                  |
| `stats-table-slow-25ms`         | #e0913c                                  | Slow latency gradient point at 25 ms.                                  |
| `stats-table-microseconds`      | #aaaaaa                                  | Microsecond units in the compact statistics table.                     |
| `stats-table-over-budget`       | #246238                                  | Slow latency gradient point at 8 ms, the frame budget.                 |
| `stats-table-over-frame`        | #a32c2c                                  | Slow latency gradient point at 33 ms (a 30fps frame) and above.        |
| `stats-summary`                 | #808080                                  | Compact distribution numerical summaries.                              |
| `stats-distribution`            | #8c8c8c                                  | Aggregate and command distribution bars.                               |
| `stats-distribution-selected`   | #ffd75f                                  | Selected distribution bars sharing inspected events.                   |
| `stats-axis`                    | #d0d0d0                                  | Distribution axes and count/latency ticks.                             |
| `stats-p50-marker`              | #87af87                                  | The p50 distribution marker and label.                                 |
| `stats-p75-marker`              | #87af5f                                  | The p75 distribution marker and label.                                 |
| `stats-p95-marker`              | #d7af87                                  | The p95 distribution marker and label.                                 |
| `stats-p50`                     | on #001800                               | The rolling p50 latency band background.                               |
| `stats-p75`                     | on #000e00                               | The rolling p75 latency band background.                               |
| `stats-p95`                     | on #000600                               | The rolling p95 latency band background.                               |
| `org-document-info-keyword`     | #898c91                                  | The document title row's label.                                        |
| `org-document-title`            | #d2b48c bold                             | The document title row's title.                                        |
| `log-error`                     | #dc5f5f bold                             | ERROR entries in `*log*`.                                              |
| `log-warn`                      | #ffa500 bold                             | WARN entries in `*log*`.                                               |
| `log-perf`                      | #bc8fcb bold                             | PERF entries in `*log*`.                                               |
| `log-info`                      | #898c91                                  | INFO entries in `*log*`.                                               |
| `syntax-keyword`                | syntax theme                             | Keywords in source coloured by tree-sitter.                            |
| `syntax-keyword-storage`        | syntax theme                             | Storage keywords such as `fn`, `let` and `struct`.                     |
| `syntax-keyword-modifier`       | syntax theme                             | Modifier keywords such as `pub` and `mut`.                             |
| `syntax-function`               | syntax theme                             | Function and method calls.                                             |
| `syntax-function-definition`    | syntax theme                             | Function names where they are defined.                                 |
| `syntax-function-method`        | syntax theme                             | Method calls.                                                          |
| `syntax-function-macro`         | syntax theme                             | Macro invocations.                                                     |
| `syntax-type`                   | syntax theme                             | Type names.                                                            |
| `syntax-type-definition`        | syntax theme                             | Type names where they are defined.                                     |
| `syntax-type-builtin`           | syntax theme                             | Built-in types such as `u32` and `str`.                                |
| `syntax-constructor`            | syntax theme                             | Constructors and capitalized names such as enum variants.              |
| `syntax-property`               | syntax theme                             | Fields and properties.                                                 |
| `syntax-variable-parameter`     | syntax theme                             | Function and closure parameters.                                       |
| `syntax-variable-builtin`       | syntax theme                             | Built-in variables such as `self`.                                     |
| `syntax-label`                  | syntax theme                             | Labels and lifetimes.                                                  |
| `syntax-comment`                | syntax theme                             | Comments.                                                              |
| `syntax-comment-documentation`  | syntax theme                             | Documentation comments.                                                |
| `syntax-string`                 | syntax theme                             | Strings and characters.                                                |
| `syntax-escape`                 | syntax theme                             | Escape sequences in strings.                                           |
| `syntax-constant`               | syntax theme                             | Constants.                                                             |
| `syntax-constant-builtin`       | syntax theme                             | Built-in constants such as `true` and numbers.                         |
| `syntax-number`                 | syntax theme                             | Numbers, in grammars that capture them apart from constants.           |
| `syntax-attribute`              | syntax theme                             | Attributes.                                                            |
| `syntax-operator`               | syntax theme                             | Operators.                                                             |
| `syntax-tag`                    | syntax theme                             | Markup tags.                                                           |
| `mode-line`                     | on #222222                               | The mode line band; segments set their own foreground.                 |
| `mode-line-inactive`            | #767676 on #161616                       | Laid over the mode line of every window but the selected one.          |
| `auto-dim-other-buffers`        | terminal default                         | The body background of the other windows; off by default.              |
| `mode-line-directory`           | #a0a0a0                                  | The directory in the mode line.                                        |
| `mode-line-buffer-id`           | #e7e7e7 bold                             | The file name in the mode line.                                        |
| `mode-line-icon-org`            | #c57bdb                                  | The Org mode icon in the mode line.                                    |
| `mode-line-icon-markdown`       | #dddddd                                  | The Markdown mode icon in the mode line.                               |
| `mode-line-icon-rust`           | #de8f4a                                  | The Rust mode icon in the mode line.                                   |
| `mode-line-icon-python`         | #ffbc03                                  | The Python mode icon in the mode line.                                 |
| `mode-line-icon-javascript`     | #dbc159                                  | The JavaScript mode icon in the mode line.                             |
| `mode-line-icon-typescript`     | #5a99d7                                  | The TypeScript mode icon in the mode line.                             |
| `mode-line-icon-json`           | #cbcb41                                  | The JSON mode icon in the mode line.                                   |
| `mode-line-icon-toml`           | #9c4221                                  | The TOML mode icon in the mode line.                                   |
| `mode-line-icon-elisp`          | #9d74c6                                  | The Emacs Lisp mode icon in the mode line.                             |
| `mode-line-icon-go`             | #00add8                                  | Go file icon colour.                                                   |
| `mode-line-icon-c`              | #599eff                                  | C file icon colour.                                                    |
| `mode-line-icon-bash`           | #4d5a5e                                  | Bash file icon colour.                                                 |
| `mode-line-icon-nix`            | #7ebae4                                  | Nix file icon colour.                                                  |
| `mode-line-icon-makefile`       | #6d8086                                  | Makefile file icon colour.                                             |
| `mode-line-icon-lock`           | #bbbbbb                                  | Lock file icon colour.                                                 |
| `mode-line-icon-license`        | #d0bf41                                  | License file icon colour.                                              |
| `mode-line-icon-image`          | #a074c4                                  | Image file icon colour.                                                |
| `mode-line-icon-archive`        | #eca517                                  | Archive file icon colour.                                              |
| `mode-line-icon-pdf`            | #b30b00                                  | Pdf file icon colour.                                                  |
| `mode-line-icon-dockerfile`     | #458ee6                                  | Dockerfile file icon colour.                                           |
| `mode-line-icon-css`            | #663399                                  | Css file icon colour.                                                  |
| `mode-line-icon-html`           | #e44d26                                  | Html file icon colour.                                                 |
| `mode-line-icon-cpp`            | #519aba                                  | Cpp file icon colour.                                                  |
| `mode-line-icon-xml`            | #e37933                                  | XML file icon colour.                                                  |
| `mode-line-icon-perl`           | #5aa0d2                                  | Perl file icon colour.                                                 |
| `mode-line-icon-ruby`           | #f05a50                                  | Ruby file icon colour.                                                 |
| `mode-line-icon-lua`            | #51a0cf                                  | Lua file icon colour.                                                  |
| `mode-line-icon-php`            | #a074c4                                  | PHP file icon colour.                                                  |
| `mode-line-icon-java`           | #e6645a                                  | Java file icon colour.                                                 |
| `mode-line-icon-csharp`         | #aa78e6                                  | C# file icon colour.                                                   |
| `mode-line-icon-elixir`         | #b482dc                                  | Elixir file icon colour.                                               |
| `mode-line-icon-zig`            | #f7a41d                                  | Zig file icon colour.                                                  |
| `mode-line-icon-kotlin`         | #a97bff                                  | Kotlin file icon colour.                                               |
| `mode-line-icon-swift`          | #f05138                                  | Swift file icon colour.                                                |
| `mode-line-icon-scala`          | #eb5a55                                  | Scala file icon colour.                                                |
| `mode-line-icon-dart`           | #40c4ff                                  | Dart file icon colour.                                                 |
| `mode-line-icon-other`          | #a4a4a4                                  | Every other mode's icon in the mode line.                              |
| `header-line`                   | terminal default                         | The breadcrumb header, unfilled by default.                            |
| `header-line-active`            | bold                                     | A companion header while its window has keyboard focus.                |
| `outline-selected-active`       | bold                                     | The selected companion row while its window has keyboard focus.        |
| `outline-inactive`              | dim                                      | The text of an outline companion without keyboard focus.               |
| `outline-front-matter`          | #a0a0aa (italic)                         | The outline preamble entry.                                            |
| `header-line-separator`         | #696c71                                  | The separator between breadcrumbs.                                     |
| `file-picker-directory-near`    | #c7c7c7                                  | The nearest directory of a file picker path.                           |
| `file-picker-directory-middle`  | #b5b5b5                                  | The second directory of a file picker path.                            |
| `file-picker-directory-far`     | #a3a3a3                                  | The third directory of a file picker path.                             |
| `file-picker-directory-distant` | #9a9a9a                                  | Directories further out in a file picker path.                         |
| `hl-line`                       | on #262626                               | The current-line marker and selected tree row background.              |
| `hl-line-inactive`              | on #1e1e1e                               | The current-line marker and tree selection of every unselected window. |
| `link-hover`                    | on #403d39                               | The background under a hovered link; the link keeps its foreground.    |
| `lazy-highlight`                | #dfdfdf on #387aa7 bold                  | Search matches.                                                        |
| `isearch`                       | #ffffff on #8b0000                       | The current search match.                                              |
| `search-line-number`            | #7d8088                                  | Line numbers of search results.                                        |
| `search-wrapped-line-number`    | #dbb559                                  | Result line numbers on the opposite side of the search origin.         |
| `search-marker`                 | #54a6db                                  | The marker of the selected search result.                              |
| `picker-collected`              | on #a6da95                               | The background of the first tree cell for a collected picker target.   |
| `diff-hunk-header`              | #54a6db                                  | Delta's hunk header in a commit view: file name, line number and box.  |
| `which-key-key`                 | #82cdfa bold                             | Pending prefix key labels.                                             |
| `which-key-command`             | #dcdcdc                                  | Pending prefix command names.                                          |
| `which-key-prefix`              | #bda5ee bold                             | A prefix group within the pending choices.                             |
| `minibuffer-prompt`             | #c29bb9                                  | A minibuffer prompt's label.                                           |
| `directory-search-prompt`       | #c29bb9                                  | A directory window's search prompt label.                              |
| `directory-search-count`        | #808080                                  | The match count beside a directory search prompt.                      |
| `path-tree-project`             | #dead74                                  | A Git project root in a generated directory tree.                      |
| `path-tree-connector`           | #303030                                  | Dim connectors in a generated directory tree.                          |
| `path-tree-ancestor`            | #9a9a9a                                  | Context directories outside a project.                                 |
| `path-tree-directory`           | terminal default                         | Directories inside a project.                                          |
| `directory-project-root`        | #c57bdb bold                             | The project component in a current-directory path below its root.      |
| `directory-entry-directory`     | inherits `link`, no underline            | Directories in a directory-mode listing.                               |
| `directory-entry-org`           | inherits `mode-line-icon-org`            | Org files in a directory-mode listing.                                 |
| `directory-entry-markdown`      | inherits `mode-line-icon-markdown`        | Markdown files in a directory-mode listing.                            |
| `directory-entry-rust`          | inherits `mode-line-icon-rust`           | Rust files in a directory-mode listing.                                |
| `directory-entry-python`        | inherits `mode-line-icon-python`          | Python files in a directory-mode listing.                              |
| `directory-entry-javascript`    | inherits `mode-line-icon-javascript`     | JavaScript files in a directory-mode listing.                          |
| `directory-entry-typescript`    | #dc7882 over `mode-line-icon-typescript` | TypeScript files in a directory-mode listing.                          |
| `directory-entry-json`          | inherits `mode-line-icon-json`           | JSON files in a directory-mode listing.                                |
| `directory-entry-toml`          | #dc9169 over `mode-line-icon-toml`           | TOML files in a directory-mode listing.                                |
| `directory-entry-elisp`         | inherits `mode-line-icon-elisp`          | Emacs Lisp files in a directory-mode listing.                          |
| `directory-entry-go`            | inherits `mode-line-icon-go`             | Go file icon colour.                                                   |
| `directory-entry-c`             | inherits `mode-line-icon-c`              | C file icon colour.                                                    |
| `directory-entry-bash`          | #9bafb4 over `mode-line-icon-bash`       | Bash file icon colour.                                                 |
| `directory-entry-nix`           | inherits `mode-line-icon-nix`            | Nix file icon colour.                                                  |
| `directory-entry-makefile`      | #96b1b9 over `mode-line-icon-makefile`   | Makefile file icon colour.                                             |
| `directory-entry-lock`          | inherits `mode-line-icon-lock`           | Lock file icon colour.                                                 |
| `directory-entry-license`       | inherits `mode-line-icon-license`        | License file icon colour.                                              |
| `directory-entry-image`         | inherits `mode-line-icon-image`          | Image file icon colour.                                                |
| `directory-entry-archive`       | inherits `mode-line-icon-archive`        | Archive file icon colour.                                              |
| `directory-entry-pdf`           | #f57369 over `mode-line-icon-pdf`        | Pdf file icon colour.                                                  |
| `directory-entry-dockerfile`    | inherits `mode-line-icon-dockerfile`     | Dockerfile file icon colour.                                           |
| `directory-entry-css`           | #b991e6 over `mode-line-icon-css`        | Css file icon colour.                                                  |
| `directory-entry-html`          | #f06946 over `mode-line-icon-html`       | Html file icon colour.                                                 |
| `directory-entry-cpp`           | inherits `mode-line-icon-cpp`            | Cpp file icon colour.                                                  |
| `directory-entry-xml`           | inherits `mode-line-icon-xml`            | XML file icon colour.                                                  |
| `directory-entry-perl`          | inherits `mode-line-icon-perl`           | Perl file icon colour.                                                 |
| `directory-entry-ruby`          | inherits `mode-line-icon-ruby`           | Ruby file icon colour.                                                 |
| `directory-entry-lua`           | inherits `mode-line-icon-lua`            | Lua file icon colour.                                                  |
| `directory-entry-php`           | inherits `mode-line-icon-php`            | PHP file icon colour.                                                  |
| `directory-entry-java`          | inherits `mode-line-icon-java`           | Java file icon colour.                                                 |
| `directory-entry-csharp`        | inherits `mode-line-icon-csharp`         | C# file icon colour.                                                   |
| `directory-entry-elixir`        | inherits `mode-line-icon-elixir`         | Elixir file icon colour.                                               |
| `directory-entry-zig`           | inherits `mode-line-icon-zig`            | Zig file icon colour.                                                  |
| `directory-entry-kotlin`        | inherits `mode-line-icon-kotlin`         | Kotlin file icon colour.                                               |
| `directory-entry-swift`         | inherits `mode-line-icon-swift`          | Swift file icon colour.                                                |
| `directory-entry-scala`         | inherits `mode-line-icon-scala`          | Scala file icon colour.                                                |
| `directory-entry-dart`          | inherits `mode-line-icon-dart`           | Dart file icon colour.                                                 |
| `directory-entry-other`         | inherits `mode-line-icon-other`          | Other files in a directory-mode listing.                               |
| `directory-search-match`        | on #3c3c3c over `lazy-highlight`         | Unselected search matches in a directory-mode listing.                 |
| `cursor`                        | on #dc322f                               | The minibuffer's cursor.                                               |
| `search-result`                 | terminal default                         | The minibuffer, echo area and picker result rows.                      |
| `search-selected-result`        | on #181818                               | The selected picker result and the selected tree row while searching.  |
| `completions-annotations`       | #898c91                                  | Locations and descriptions beside picker results.                      |
| `xref-location`                 | #8c8c8c                                  | The file and line of a definition in the xref picker.                  |
| `position-notice`               | #808080                                  | The position notice in the echo area, which fades from this colour.    |
| `link-target-title`             | #898c91                                  | The target Org file's title beside its hovered link target in the echo area. |
| `outline-path`                  | #808080                                  | Separators and the ellipsis of an outline path in heading search.      |
| `outline-id`                    | #60656f                                  | A heading's ID beside it in the tree.                                  |
| `vertical-border`               | #5a5a5a                                  | Divider between a buffer's tree companion and contents.                |
| `preview-border`                | #464646                                  | The faint inset border around a link preview.                          |
| `vertical-border-highlight`     | #54a6db bold                             | The divider between two windows while hovered or dragged.              |
| `outline-symbol`                | #52aedf                                  | Symbol names in a source outline and imenu.                            |
| `outline-keyword`               | #c594c5                                  | Declaration keywords in a source outline and imenu.                    |
| `fold-marker`                   | #6e7076                                  | The ellipsis after a folded definition's first line.                   |
| `pulse-highlight-start`         | on #2c5da4                               | The landing pulse at its brightest.                                    |
| `pulse-rest`                    | on #0c131b                               | The colour the landing pulse fades to on a row with no background.     |
| `damage-repaint`                | on #e63737                               | Peak colour mixed faintly into repainted cells by the damage overlay.  |
| `damage-shift`                  | on #2dbe55                               | Peak colour for terminal-shifted cells (scroll reuse).                 |
| `damage-rest`                   | on #0c131b                               | Damage overlay underlay when a cell uses the unknown terminal default. |
| `file-info-header`              | on #1e1e1e                               | The file info panel's header band.                                     |
| `file-info-title`               | #d2b48c bold                             | The file info panel's title.                                           |
| `file-info-section`             | #919191                                  | The file info panel's section headings.                                |
| `file-info-sha`                 | #82af82                                  | Commit hashes in the file info panel.                                  |
| `file-info-path`                | #999b9f                                  | The path in the file info panel's mode line.                           |
| `file-info-warm-header`         | on #2a231f                               | The file info panel's header band in its warm skin.                    |
| `file-info-warm-title`          | #deb27b bold                             | The file info panel's title in its warm skin.                          |
| `file-info-warm-section`        | #ad9482                                  | The file info panel's section headings in its warm skin.               |
| `file-info-warm-sha`            | #b2a770                                  | Commit hashes in the file info panel's warm skin.                      |
| `file-info-warm-mode-line`      | on #251f1d                               | The file info panel's mode line band in its warm skin.                 |
| `confirm-window`                | #d0d0d0 on #1e1e1e                       | The confirmation window's text and background.                         |
| `confirm-border`                | #696c71                                  | The confirmation window's border.                                      |
| `confirm-target`                | #51afef                                  | The link or file a confirmation asks about.                            |
| `custom-button`                 | #e7e7e7 on #3e3e3e bold                  | The confirmation window's buttons.                                     |
| `confirm-countdown`             | #dbb559                                  | The confirmation window's countdown to its automatic No.               |

#### Choosing themes

The active theme is a stack: a base theme (the built-in `default` or any
`[themes.NAME]`), overlays on top of it in order, and the file's `[faces]`
last. Three `M-x` commands change it, each in a minibuffer menu with the same
completion keys as `M-x`:

- `M-x load-theme` chooses the base; the overlays stay on top.
- `M-x enable-theme` stacks another theme on top as an overlay.
- `M-x disable-theme` removes an overlay.

Moving the selection previews its result in every visible split window.
Retained windows use the current theme when shown again. A theme that shows
or hides emphasis markers rewraps the text, and each theme's note names its
syntax theme and marker setting. `ESC` or `C-g` restores the opening themes
in every window; `RET` keeps the previewed stack. A swap renders the visible
documents again, which takes a moment on a very large file. Once chosen, a
theme costs nothing more than the default. A source file recolours when the syntax theme changes: its
rows on screen are highlighted again in the background while the previous
frame stays on screen, and the file is not parsed again.

The choice is kept for the next start in a state file beside the faces file,
named after it (`faces.toml` keeps `faces.state.toml`), so your faces file is
never rewritten. While the state file exists it replaces `active`; delete it
to start from `active` again. A theme the faces file no longer defines is
dropped and reported in `*log*`.

## Develop

```sh
cargo fmt --check
scripts/guarded-cargo test  # workspace crates; one build at a time, under choom
scripts/guarded-cargo clippy --all-targets -- -D warnings
scripts/guarded-cargo build --profile profiling  # release code with line tables
nix flake check --no-build --all-systems  # evaluates every exposed system
nix build .#peregrine --no-link
```

`python3 bench.py --control PATH/TO/RETAINED/BINARY --perf --cache` generates
an Org fixture under `target/bench`, checks output parity, and alternates
control and candidate measurements after a discarded warm-up round
(`--warmup`). CPU and cache counters require a working Linux `perf`; omit
those flags elsewhere. A counter perf cannot read is reported as `null`, and
hybrid CPUs' per-core-type counts are summed. The scripts run from any
directory. The benchmark reads no personal Org
files. `bench_tui.py`, `bench_scroll.py` and `bench_bursts.py` drive the TUI in
a pseudo terminal; `python3 -m unittest bench_test` checks that they still
detect its frames and parse `perf stat` output. peregrine requires Rust 1.100
or newer (`rust-version` in `Cargo.toml`).

The [standing performance rules](performance.org) define the interaction budget,
worker and cache requirements, and the control/candidate comparison recipe.

The [performance review](docs/performance-review-2026-09-26.md) records the
retained-control comparison and the remaining memory tradeoff.
