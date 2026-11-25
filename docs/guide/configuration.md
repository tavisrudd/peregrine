# Configuration, themes, and faces

Reference for `config.toml` display/input/extension settings, `faces.toml` custom
faces, theme stacks, and the complete table of built-in faces.

## Frame rate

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


## Extension configuration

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

## Faces and colours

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

| Face                             | Default                                  | Used for                                                               |
|----------------------------------|------------------------------------------|------------------------------------------------------------------------|
| `org-level-1`                    | #afd7ff bold                             | Level 1 headings.                                                      |
| `org-level-2`                    | #c57bdb                                  | Level 2 headings.                                                      |
| `org-level-3`                    | #a991f1 bold                             | Level 3 headings.                                                      |
| `org-level-4`                    | #7cc3f3 bold                             | Level 4 headings.                                                      |
| `org-level-5`                    | #d39ce4 bold                             | Level 5 headings.                                                      |
| `org-level-6`                    | #a8d7f7 bold                             | Level 6 headings.                                                      |
| `org-level-7`                    | #e2bded bold                             | Level 7 headings.                                                      |
| `org-level-8`                    | #dceffb bold                             | Level 8 headings and deeper.                                           |
| `org-headline-done`              | #999999                                  | The title of a heading marked DONE.                                    |
| `org-hide`                       | #242730                                  | The leading stars of a heading.                                        |
| `org-todo`                       | #005fff dim                              | The TODO keyword.                                                      |
| `org-done`                       | #228b22 dim                              | The DONE and CANCELLED keywords.                                       |
| `org-todo-started`               | #ffa500 dim                              | The STARTED keyword.                                                   |
| `org-todo-waiting`               | #ffa500 dim                              | The WAITING keyword.                                                   |
| `org-priority`                   | #ffa500                                  | A heading's priority cookie.                                           |
| `org-tag`                        | #62686e                                  | A heading's tags.                                                      |
| `org-level-number`               | #34373c dim                              | The level number after a heading's bullet.                             |
| `org-comment`                    | #60656f                                  | Comment lines and the COMMENT heading keyword.                         |
| `org-meta-line`                  | #7e7e87                                  | `#+RESULTS:` lines.                                                    |
| `link`                           | #51afef bold underline                   | Links.                                                                 |
| `org-target`                     | #c6a46c bold                             | Link anchors (`<<target>>`).                                           |
| `org-coderef`                    | #c6a46c                                  | Link targets inside source blocks.                                     |
| `org-code`                       | #ffd39b                                  | Inline code, Markdown code spans and fixed-width lines.                |
| `org-verbatim`                   | #7bc275                                  | Verbatim text.                                                         |
| `bold`                           | bold                                     | Bold text.                                                             |
| `italic`                         | italic                                   | Italic text.                                                           |
| `underline`                      | underline                                | Underlined text.                                                       |
| `strike-through`                 | strike-through                           | Struck-through text.                                                   |
| `org-emphasis-marker`            | #363a42                                  | Emphasis markers and Markdown backticks.                               |
| `org-date`                       | #1e90ff                                  | Timestamps.                                                            |
| `org-latex-and-related`          | #bc8fcb                                  | LaTeX fragments and environments.                                      |
| `org-superscript`                | #84648e                                  | Superscripts with no Unicode superscript characters.                   |
| `org-subscript`                  | #3c7f88                                  | Subscripts with no Unicode subscript characters.                       |
| `org-checkbox`                   | #7bc275 bold                             | List checkboxes.                                                       |
| `org-drawer`                     | #62686e                                  | Drawer delimiters (`:PROPERTIES:`, `:END:`).                           |
| `org-special-keyword`            | #555555                                  | Property keys and CLOCK outside a logbook.                             |
| `org-property-value`             | #7e7e87                                  | Property values.                                                       |
| `org-logbook`                    | #b1b4b7                                  | Logbook entries.                                                       |
| `org-table-border`               | #62686e                                  | Table borders and rules.                                               |
| `org-block`                      | on #1a1d24                               | Source block backgrounds.                                              |
| `org-block-border`               | #62686e                                  | Source block frames.                                                   |
| `line-wrap-continuation`         | #44484e                                  | The continuation sigil on a wrapped source or table row.               |
| `line-wrap-indicator`            | #5ca5ce                                  | The end marker on a wrapped source row.                                |
| `line-truncation-gutter`         | on #274150                               | The left gutter when source text is hidden to the left.                |
| `line-truncation-indicator`      | #5ca5ce                                  | The ellipsis when source text is hidden to the right.                  |
| `stats-key`                      | #6dbe77                                  | Keyboard events.                                                       |
| `stats-mouse`                    | #dc8bc5                                  | Mouse button and motion events.                                        |
| `stats-wheel`                    | #5ac3d2                                  | Mouse wheel events.                                                    |
| `stats-resize`                   | #efa65c                                  | Terminal resize events.                                                |
| `stats-focus`                    | #aa94de                                  | Terminal focus events.                                                 |
| `stats-paste`                    | #b5ca73                                  | Paste events.                                                          |
| `stats-timer`                    | #919aa5                                  | Timer events.                                                          |
| `stats-file`                     | #e7c464                                  | File change events.                                                    |
| `stats-socket`                   | #649fe2                                  | Socket and controller events.                                          |
| `stats-worker`                   | #e1757c                                  | Worker completion events.                                              |
| `stats-async-preview`            | #6c7ea8                                  | Asynchronous preview events.                                           |
| `stats-mixed`                    | #dcdcdc                                  | Equal dominant event types in one aggregated chart cell.               |
| `stats-guide`                    | #69919b                                  | Statistics labels and the 60fps frame reference.                       |
| `stats-120fps`                   | #50e6f0                                  | The 120fps frame reference.                                            |
| `stats-30fps`                    | #d787af                                  | The 30fps distribution reference.                                      |
| `stats-memory`                   | #e84898                                  | The platform memory plot under the statistics timeline.                |
| `stats-table-header`             | #f5f5f5                                  | The compact statistics table header.                                   |
| `stats-table-aggregate`          | #eeeeee                                  | Aggregate labels and counts in the statistics table.                   |
| `stats-table-event`              | #dddddd                                  | Event-type labels and counts in the statistics table.                  |
| `stats-table-command`            | #cccccc                                  | Command labels and counts in the statistics table.                     |
| `stats-table-fast-00`            | #9bd28a                                  | Green latency ramp, level 1 of 16 (fast to slow).                      |
| `stats-table-fast-01`            | #96cd86                                  | Green latency ramp, level 2 of 16 (fast to slow).                      |
| `stats-table-fast-02`            | #90c882                                  | Green latency ramp, level 3 of 16 (fast to slow).                      |
| `stats-table-fast-03`            | #8bc37d                                  | Green latency ramp, level 4 of 16 (fast to slow).                      |
| `stats-table-fast-04`            | #85be79                                  | Green latency ramp, level 5 of 16 (fast to slow).                      |
| `stats-table-fast-05`            | #80b975                                  | Green latency ramp, level 6 of 16 (fast to slow).                      |
| `stats-table-fast-06`            | #7bb471                                  | Green latency ramp, level 7 of 16 (fast to slow).                      |
| `stats-table-fast-07`            | #75af6d                                  | Green latency ramp, level 8 of 16 (fast to slow).                      |
| `stats-table-fast-08`            | #70a968                                  | Green latency ramp, level 9 of 16 (fast to slow).                      |
| `stats-table-fast-09`            | #6aa464                                  | Green latency ramp, level 10 of 16 (fast to slow).                     |
| `stats-table-fast-10`            | #659f60                                  | Green latency ramp, level 11 of 16 (fast to slow).                     |
| `stats-table-fast-11`            | #609a5c                                  | Green latency ramp, level 12 of 16 (fast to slow).                     |
| `stats-table-fast-12`            | #5a9558                                  | Green latency ramp, level 13 of 16 (fast to slow).                     |
| `stats-table-fast-13`            | #559053                                  | Green latency ramp, level 14 of 16 (fast to slow).                     |
| `stats-table-fast-14`            | #4f8b4f                                  | Green latency ramp, level 15 of 16 (fast to slow).                     |
| `stats-table-fast-15`            | #4a864b                                  | Green latency ramp, level 16 of 16 (fast to slow).                     |
| `stats-table-slow-12ms`          | #4280d6                                  | Slow latency gradient point at 12 ms.                                  |
| `stats-table-slow-14ms`          | #3eaca0                                  | Slow latency gradient point at 14 ms.                                  |
| `stats-table-slow-16ms`          | #b3c752                                  | Slow latency gradient point at 16 ms.                                  |
| `stats-table-slow-17ms`          | #e8cb48                                  | Slow latency gradient point at 17 ms.                                  |
| `stats-table-slow-25ms`          | #e0913c                                  | Slow latency gradient point at 25 ms.                                  |
| `stats-table-microseconds`       | #aaaaaa                                  | Microsecond units in the compact statistics table.                     |
| `stats-table-over-budget`        | #246238                                  | Slow latency gradient point at 8 ms, the frame budget.                 |
| `stats-table-over-frame`         | #a32c2c                                  | Slow latency gradient point at 33 ms (a 30fps frame) and above.        |
| `stats-summary`                  | #808080                                  | Compact distribution numerical summaries.                              |
| `stats-distribution`             | #8c8c8c                                  | Aggregate and command distribution bars.                               |
| `stats-distribution-selected`    | #ffd75f                                  | Selected distribution bars sharing inspected events.                   |
| `stats-axis`                     | #d0d0d0                                  | Distribution axes and count/latency ticks.                             |
| `stats-p50-marker`               | #87af87                                  | The p50 distribution marker and label.                                 |
| `stats-p75-marker`               | #87af5f                                  | The p75 distribution marker and label.                                 |
| `stats-p95-marker`               | #d7af87                                  | The p95 distribution marker and label.                                 |
| `stats-p50`                      | on #001800                               | The rolling p50 latency band background.                               |
| `stats-p75`                      | on #000e00                               | The rolling p75 latency band background.                               |
| `stats-p95`                      | on #000600                               | The rolling p95 latency band background.                               |
| `org-document-info-keyword`      | #898c91                                  | The document title row's label.                                        |
| `org-document-title`             | #d2b48c bold                             | The document title row's title.                                        |
| `log-error`                      | #dc5f5f bold                             | ERROR entries in `*log*`.                                              |
| `log-warn`                       | #ffa500 bold                             | WARN entries in `*log*`.                                               |
| `log-perf`                       | #bc8fcb bold                             | PERF entries in `*log*`.                                               |
| `log-info`                       | #898c91                                  | INFO entries in `*log*`.                                               |
| `syntax-keyword`                 | syntax theme                             | Keywords in source coloured by tree-sitter.                            |
| `syntax-keyword-storage`         | syntax theme                             | Storage keywords such as `fn`, `let` and `struct`.                     |
| `syntax-keyword-modifier`        | syntax theme                             | Modifier keywords such as `pub` and `mut`.                             |
| `syntax-function`                | syntax theme                             | Function and method calls.                                             |
| `syntax-function-definition`     | syntax theme                             | Function names where they are defined.                                 |
| `syntax-function-method`         | syntax theme                             | Method calls.                                                          |
| `syntax-function-macro`          | syntax theme                             | Macro invocations.                                                     |
| `syntax-type`                    | syntax theme                             | Type names.                                                            |
| `syntax-type-definition`         | syntax theme                             | Type names where they are defined.                                     |
| `syntax-type-builtin`            | syntax theme                             | Built-in types such as `u32` and `str`.                                |
| `syntax-constructor`             | syntax theme                             | Constructors and capitalized names such as enum variants.              |
| `syntax-property`                | syntax theme                             | Fields and properties.                                                 |
| `syntax-variable-parameter`      | syntax theme                             | Function and closure parameters.                                       |
| `syntax-variable-builtin`        | syntax theme                             | Built-in variables such as `self`.                                     |
| `syntax-label`                   | syntax theme                             | Labels and lifetimes.                                                  |
| `syntax-comment`                 | syntax theme                             | Comments.                                                              |
| `syntax-comment-documentation`   | syntax theme                             | Documentation comments.                                                |
| `syntax-string`                  | syntax theme                             | Strings and characters.                                                |
| `syntax-escape`                  | syntax theme                             | Escape sequences in strings.                                           |
| `syntax-constant`                | syntax theme                             | Constants.                                                             |
| `syntax-constant-builtin`        | syntax theme                             | Built-in constants such as `true` and numbers.                         |
| `syntax-number`                  | syntax theme                             | Numbers, in grammars that capture them apart from constants.           |
| `syntax-attribute`               | syntax theme                             | Attributes.                                                            |
| `syntax-operator`                | syntax theme                             | Operators.                                                             |
| `syntax-tag`                     | syntax theme                             | Markup tags.                                                           |
| `mode-line`                      | on #222222                               | The mode line band; segments set their own foreground.                 |
| `mode-line-inactive`             | #767676 on #161616                       | Laid over the mode line of every window but the selected one.          |
| `auto-dim-other-buffers`         | terminal default                         | The body background of the other windows; off by default.              |
| `mode-line-directory`            | #a0a0a0                                  | The directory in the mode line.                                        |
| `mode-line-buffer-id`            | #e7e7e7 bold                             | The file name in the mode line.                                        |
| `mode-line-icon-org`             | #c57bdb                                  | The Org mode icon in the mode line.                                    |
| `mode-line-icon-markdown`        | #dddddd                                  | The Markdown mode icon in the mode line.                               |
| `mode-line-icon-rust`            | #de8f4a                                  | The Rust mode icon in the mode line.                                   |
| `mode-line-icon-python`          | #ffbc03                                  | The Python mode icon in the mode line.                                 |
| `mode-line-icon-javascript`      | #dbc159                                  | The JavaScript mode icon in the mode line.                             |
| `mode-line-icon-typescript`      | #5a99d7                                  | The TypeScript mode icon in the mode line.                             |
| `mode-line-icon-json`            | #cbcb41                                  | The JSON mode icon in the mode line.                                   |
| `mode-line-icon-toml`            | #9c4221                                  | The TOML mode icon in the mode line.                                   |
| `mode-line-icon-elisp`           | #9d74c6                                  | The Emacs Lisp mode icon in the mode line.                             |
| `mode-line-icon-go`              | #00add8                                  | Go file icon colour.                                                   |
| `mode-line-icon-c`               | #599eff                                  | C file icon colour.                                                    |
| `mode-line-icon-bash`            | #4d5a5e                                  | Bash file icon colour.                                                 |
| `mode-line-icon-nix`             | #7ebae4                                  | Nix file icon colour.                                                  |
| `mode-line-icon-makefile`        | #6d8086                                  | Makefile file icon colour.                                             |
| `mode-line-icon-lock`            | #bbbbbb                                  | Lock file icon colour.                                                 |
| `mode-line-icon-license`         | #d0bf41                                  | License file icon colour.                                              |
| `mode-line-icon-image`           | #a074c4                                  | Image file icon colour.                                                |
| `mode-line-icon-archive`         | #eca517                                  | Archive file icon colour.                                              |
| `mode-line-icon-pdf`             | #b30b00                                  | Pdf file icon colour.                                                  |
| `mode-line-icon-dockerfile`      | #458ee6                                  | Dockerfile file icon colour.                                           |
| `mode-line-icon-css`             | #663399                                  | Css file icon colour.                                                  |
| `mode-line-icon-html`            | #e44d26                                  | Html file icon colour.                                                 |
| `mode-line-icon-cpp`             | #519aba                                  | Cpp file icon colour.                                                  |
| `mode-line-icon-xml`             | #e37933                                  | XML file icon colour.                                                  |
| `mode-line-icon-perl`            | #5aa0d2                                  | Perl file icon colour.                                                 |
| `mode-line-icon-ruby`            | #f05a50                                  | Ruby file icon colour.                                                 |
| `mode-line-icon-lua`             | #51a0cf                                  | Lua file icon colour.                                                  |
| `mode-line-icon-php`             | #a074c4                                  | PHP file icon colour.                                                  |
| `mode-line-icon-java`            | #e6645a                                  | Java file icon colour.                                                 |
| `mode-line-icon-csharp`          | #aa78e6                                  | C# file icon colour.                                                   |
| `mode-line-icon-elixir`          | #b482dc                                  | Elixir file icon colour.                                               |
| `mode-line-icon-zig`             | #f7a41d                                  | Zig file icon colour.                                                  |
| `mode-line-icon-kotlin`          | #a97bff                                  | Kotlin file icon colour.                                               |
| `mode-line-icon-swift`           | #f05138                                  | Swift file icon colour.                                                |
| `mode-line-icon-scala`           | #eb5a55                                  | Scala file icon colour.                                                |
| `mode-line-icon-dart`            | #40c4ff                                  | Dart file icon colour.                                                 |
| `mode-line-icon-other`           | #a4a4a4                                  | Every other mode's icon in the mode line.                              |
| `header-line`                    | terminal default                         | The breadcrumb header, unfilled by default.                            |
| `header-line-active`             | bold                                     | A companion header while its window has keyboard focus.                |
| `outline-selected-active`        | bold                                     | The selected companion row while its window has keyboard focus.        |
| `outline-inactive`               | dim                                      | The text of an outline companion without keyboard focus.               |
| `outline-front-matter`           | #a0a0aa (italic)                         | The outline preamble entry.                                            |
| `header-line-separator`          | #696c71                                  | The separator between breadcrumbs.                                     |
| `file-picker-directory-near`     | #c7c7c7                                  | The nearest directory of a file picker path.                           |
| `file-picker-directory-middle`   | #b5b5b5                                  | The second directory of a file picker path.                            |
| `file-picker-directory-far`      | #a3a3a3                                  | The third directory of a file picker path.                             |
| `file-picker-directory-distant`  | #9a9a9a                                  | Directories further out in a file picker path.                         |
| `hl-line`                        | on #262626                               | The current-line marker and selected tree row background.              |
| `hl-line-inactive`               | on #1e1e1e                               | The current-line marker and tree selection of every unselected window. |
| `link-hover`                     | on #403d39                               | The background under a hovered link; the link keeps its foreground.    |
| `region`                         | on #3d4451                               | The active region in the selected contents window.                     |
| `lazy-highlight`                 | #dfdfdf on #387aa7 bold                  | Search matches.                                                        |
| `isearch`                        | #ffffff on #8b0000                       | The current search match.                                              |
| `search-line-number`             | #7d8088                                  | Line numbers of search results.                                        |
| `search-wrapped-line-number`     | #dbb559                                  | Result line numbers on the opposite side of the search origin.         |
| `search-marker`                  | #54a6db                                  | The marker of the selected search result.                              |
| `picker-collected`               | on #a6da95                               | The background of the first tree cell for a collected picker target.   |
| `diff-hunk-header`               | #54a6db                                  | Delta's hunk header in a commit view: file name, line number and box.  |
| `which-key-key`                  | #82cdfa bold                             | Pending prefix key labels.                                             |
| `which-key-command`              | #dcdcdc                                  | Pending prefix command names.                                          |
| `which-key-prefix`               | #bda5ee bold                             | A prefix group within the pending choices.                             |
| `minibuffer-prompt`              | #c29bb9                                  | A minibuffer prompt's label.                                           |
| `directory-search-prompt`        | #c29bb9                                  | A directory window's search prompt label.                              |
| `directory-search-count`         | #808080                                  | The match count beside a directory search prompt.                      |
| `path-tree-project`              | #dead74                                  | A Git project root in a generated directory tree.                      |
| `path-tree-connector`            | #303030                                  | Dim connectors in a generated directory tree.                          |
| `path-tree-ancestor`             | #9a9a9a                                  | Context directories outside a project.                                 |
| `path-tree-directory`            | terminal default                         | Directories inside a project.                                          |
| `directory-project-root`         | #c57bdb bold                             | The project component in a current-directory path below its root.      |
| `directory-entry-directory`      | inherits `link`, no underline            | Directories in a directory-mode listing.                               |
| `directory-entry-symlink`        | #89dceb                                  | A symbolic link's icon and name in a directory-mode listing.           |
| `directory-entry-symlink-target` | #5fa3ad                                  | The leading part of a link's target text, before its last component.   |
| `directory-entry-symlink-broken` | #f38ba8 underline                        | The arrow and target of a broken link: missing, looping or unreadable. |
| `directory-entry-org`            | inherits `mode-line-icon-org`            | Org files in a directory-mode listing.                                 |
| `directory-entry-markdown`       | inherits `mode-line-icon-markdown`       | Markdown files in a directory-mode listing.                            |
| `directory-entry-rust`           | inherits `mode-line-icon-rust`           | Rust files in a directory-mode listing.                                |
| `directory-entry-python`         | inherits `mode-line-icon-python`         | Python files in a directory-mode listing.                              |
| `directory-entry-javascript`     | inherits `mode-line-icon-javascript`     | JavaScript files in a directory-mode listing.                          |
| `directory-entry-typescript`     | #dc7882 over `mode-line-icon-typescript` | TypeScript files in a directory-mode listing.                          |
| `directory-entry-json`           | inherits `mode-line-icon-json`           | JSON files in a directory-mode listing.                                |
| `directory-entry-toml`           | #dc9169 over `mode-line-icon-toml`       | TOML files in a directory-mode listing.                                |
| `directory-entry-elisp`          | inherits `mode-line-icon-elisp`          | Emacs Lisp files in a directory-mode listing.                          |
| `directory-entry-go`             | inherits `mode-line-icon-go`             | Go file icon colour.                                                   |
| `directory-entry-c`              | inherits `mode-line-icon-c`              | C file icon colour.                                                    |
| `directory-entry-bash`           | #9bafb4 over `mode-line-icon-bash`       | Bash file icon colour.                                                 |
| `directory-entry-nix`            | inherits `mode-line-icon-nix`            | Nix file icon colour.                                                  |
| `directory-entry-makefile`       | #96b1b9 over `mode-line-icon-makefile`   | Makefile file icon colour.                                             |
| `directory-entry-lock`           | inherits `mode-line-icon-lock`           | Lock file icon colour.                                                 |
| `directory-entry-license`        | inherits `mode-line-icon-license`        | License file icon colour.                                              |
| `directory-entry-image`          | inherits `mode-line-icon-image`          | Image file icon colour.                                                |
| `directory-entry-archive`        | inherits `mode-line-icon-archive`        | Archive file icon colour.                                              |
| `directory-entry-pdf`            | #f57369 over `mode-line-icon-pdf`        | Pdf file icon colour.                                                  |
| `directory-entry-dockerfile`     | inherits `mode-line-icon-dockerfile`     | Dockerfile file icon colour.                                           |
| `directory-entry-css`            | #b991e6 over `mode-line-icon-css`        | Css file icon colour.                                                  |
| `directory-entry-html`           | #f06946 over `mode-line-icon-html`       | Html file icon colour.                                                 |
| `directory-entry-cpp`            | inherits `mode-line-icon-cpp`            | Cpp file icon colour.                                                  |
| `directory-entry-xml`            | inherits `mode-line-icon-xml`            | XML file icon colour.                                                  |
| `directory-entry-perl`           | inherits `mode-line-icon-perl`           | Perl file icon colour.                                                 |
| `directory-entry-ruby`           | inherits `mode-line-icon-ruby`           | Ruby file icon colour.                                                 |
| `directory-entry-lua`            | inherits `mode-line-icon-lua`            | Lua file icon colour.                                                  |
| `directory-entry-php`            | inherits `mode-line-icon-php`            | PHP file icon colour.                                                  |
| `directory-entry-java`           | inherits `mode-line-icon-java`           | Java file icon colour.                                                 |
| `directory-entry-csharp`         | inherits `mode-line-icon-csharp`         | C# file icon colour.                                                   |
| `directory-entry-elixir`         | inherits `mode-line-icon-elixir`         | Elixir file icon colour.                                               |
| `directory-entry-zig`            | inherits `mode-line-icon-zig`            | Zig file icon colour.                                                  |
| `directory-entry-kotlin`         | inherits `mode-line-icon-kotlin`         | Kotlin file icon colour.                                               |
| `directory-entry-swift`          | inherits `mode-line-icon-swift`          | Swift file icon colour.                                                |
| `directory-entry-scala`          | inherits `mode-line-icon-scala`          | Scala file icon colour.                                                |
| `directory-entry-dart`           | inherits `mode-line-icon-dart`           | Dart file icon colour.                                                 |
| `directory-entry-other`          | inherits `mode-line-icon-other`          | Other files in a directory-mode listing.                               |
| `directory-search-match`         | on #3c3c3c over `lazy-highlight`         | Unselected search matches in a directory-mode listing.                 |
| `cursor`                         | on #dc322f                               | The minibuffer's cursor.                                               |
| `search-result`                  | terminal default                         | The minibuffer, echo area and picker result rows.                      |
| `search-selected-result`         | on #181818                               | The selected picker result and the selected tree row while searching.  |
| `completions-annotations`        | #898c91                                  | Locations and descriptions beside picker results.                      |
| `xref-location`                  | #8c8c8c                                  | The file and line of a definition in the xref picker.                  |
| `position-notice`                | #808080                                  | The position notice in the echo area, which fades from this colour.    |
| `link-target-title`              | #898c91                                  | The target Org file's title beside its hovered link target in the echo area. |
| `outline-path`                   | #808080                                  | Separators and the ellipsis of an outline path in heading search.      |
| `outline-id`                     | #60656f                                  | A heading's ID beside it in the tree.                                  |
| `vertical-border`                | #5a5a5a                                  | Divider between a buffer's tree companion and contents.                |
| `preview-border`                 | #464646                                  | The faint inset border around a link preview.                          |
| `vertical-border-highlight`      | #54a6db bold                             | The divider between two windows while hovered or dragged.              |
| `outline-symbol`                 | #52aedf                                  | Symbol names in a source outline and imenu.                            |
| `outline-keyword`                | #c594c5                                  | Declaration keywords in a source outline and imenu.                    |
| `fold-marker`                    | #6e7076                                  | The ellipsis after a folded definition's first line.                   |
| `pulse-highlight-start`          | on #2c5da4                               | The landing pulse at its brightest.                                    |
| `pulse-rest`                     | on #0c131b                               | The colour the landing pulse fades to on a row with no background.     |
| `damage-repaint`                 | on #e63737                               | Peak colour mixed faintly into repainted cells by the damage overlay.  |
| `damage-shift`                   | on #2dbe55                               | Peak colour for terminal-shifted cells (scroll reuse).                 |
| `damage-rest`                    | on #0c131b                               | Damage overlay underlay when a cell uses the unknown terminal default. |
| `file-info-header`               | on #1e1e1e                               | The file info panel's header band.                                     |
| `file-info-title`                | #d2b48c bold                             | The file info panel's title.                                           |
| `file-info-section`              | #919191                                  | The file info panel's section headings.                                |
| `file-info-sha`                  | #82af82                                  | Commit hashes in the file info panel.                                  |
| `file-info-path`                 | #999b9f                                  | The path in the file info panel's mode line.                           |
| `file-info-warm-header`          | on #2a231f                               | The file info panel's header band in its warm skin.                    |
| `file-info-warm-title`           | #deb27b bold                             | The file info panel's title in its warm skin.                          |
| `file-info-warm-section`         | #ad9482                                  | The file info panel's section headings in its warm skin.               |
| `file-info-warm-sha`             | #b2a770                                  | Commit hashes in the file info panel's warm skin.                      |
| `file-info-warm-mode-line`       | on #251f1d                               | The file info panel's mode line band in its warm skin.                 |
| `confirm-window`                 | #d0d0d0 on #1e1e1e                       | The confirmation window's text and background.                         |
| `confirm-border`                 | #696c71                                  | The confirmation window's border.                                      |
| `confirm-target`                 | #51afef                                  | The link or file a confirmation asks about.                            |
| `custom-button`                  | #e7e7e7 on #3e3e3e bold                  | The confirmation window's buttons.                                     |
| `confirm-countdown`              | #dbb559                                  | The confirmation window's countdown to its automatic No.               |

### Choosing themes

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

