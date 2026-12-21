# Command line, picking, and shell integration

Complete CLI reference for `pere`, including subcommands (`peek`, `pick`, `zoxide`,
`tmux-pick`, `fix-org-links`), shell completions, standard input, controller
resources, jump targets, and `pere-query` dynamic blocks.

Run `pere -h` or `pere <command> --help` for live flag summaries.

## Command line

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

### Directory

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
[Session results](navigation.md#session-results)); `M-q` (`session-exit-cd`) exits asking the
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
selections (see [Selections](navigation.md#selections)), which survive query changes, rerooting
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

### Picker results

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
[Zoxide directories](navigation.md#zoxide-directories)): `C-l` or a root path segment click,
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
from any buffer with `S` and `TAB` (see [Session results](navigation.md#session-results)).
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
### Bash completion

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

### Bash directory jumps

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

### Tmux file insertion

`pere-tmux-pick` runs a viewer session (`pere --result-file`, see
[Session results](navigation.md#session-results)) in a tmux popup and inserts its selections into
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
instead (see [Session results](navigation.md#session-results)). Paths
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

### Multiple files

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

### Standard input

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

### Controller resources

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

Provider refreshes use the shared [reload behavior](navigation.md#reloading-files). Retained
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

### Jump targets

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
file node), names the whole file. Heading matching uses [search terms](navigation.md#searching) against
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

### Org ID lookup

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


## Native Org queries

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
| `:files`    | Optional glob, relative to the scope, that selects files    |
| `:entries`  | `headings` (default) or `files`                             |
| `:metadata` | `meta` (default) or `none` for file properties alone        |
| `:query`    | Required data expression                                    |
| `:format`   | `table` (default), `list` or `include`                      |
| `:columns`  | Comma-separated fields; default `@title`                    |
| `:sort`     | Comma-separated fields; default `@path,@line:number`        |
| `:group`    | Optional field whose values label groups                    |
| `:limit`    | Result limit from 1 to 1,000; default 100                   |

`:files` narrows a `project` or directory scope before any file is read, such as
`:scope ".." :files "C*/index.org"`. `*` and `?` stay within one path component
and `**` spans directories. A glob without `**` also limits how deep the scope
is walked, so prefer one in a large tree. Matching is case-sensitive, and
ignored files stay excluded.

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
is bounded by 10,000 listed files, 64 MiB of input, 4 MiB per queried file,
100,000 records, 64 blocks per host, 16 KiB per header, 32 columns and 1 MiB of
generated output. The file bound applies after `:files` and counts every file
type. Includes additionally limit each block to 20 entries, 2,000 source lines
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

