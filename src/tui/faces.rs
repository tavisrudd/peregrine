//! Named faces: the one table of every colour the viewer draws, as in
//! Emacs. Each face has a kebab-case name (`org-level-1`, `link`,
//! `hl-line`) and a built-in default; together the defaults are the
//! complete default theme.
//!
//! A theme is a sparse map from face names to attributes (foreground,
//! background, bold, italic, underline and the other SGR attributes; any
//! subset). The active theme is a stack, the default theme at the bottom
//! and sparse overlays above it, later overlays winning. The stack is
//! composited once, off the frame path, into a flat [`ResolvedTheme`]: one
//! [`FaceSpec`] per face with its channels and its SGR string precomputed.
//! Everything on the render and draw paths reads that flat table through a
//! [`FaceId`], an index: no name lookup, no merging and no allocation.
//!
//! A [`Gradient`] is a family of named faces at points along a scale (the
//! statistics table's latencies). Resolving a theme also generates unnamed
//! faces blended between its points from that theme's colours, with ids
//! after the named faces, so a position on the scale is a face too.
//!
//! [`activate`] swaps the table. Each distinct table carries its own
//! generation, and every cache holding styled output records the
//! generation it was drawn with ([`generation`]), so a swap redraws the
//! visible buffer and interface on the next frame. Tables are leaked and
//! interned by content: a table stays valid for the rest of the process,
//! so styled strings keep `'static` lifetimes, and switching back to an
//! earlier stack reuses its table and generation, which keeps the leak
//! bounded by the number of distinct stacks.
//!
//! The user's faces file (`faces.toml`, see [`load_user_faces`]) is read
//! once at start-up, before the first frame. A [`ThemeStack`] names the
//! active themes (a base and overlays); [`activate_stack`] makes one
//! active, as the theme picker does on every selection, and
//! [`save_stack`] keeps the chosen one in a state file beside the faces
//! file ([`state_path`]) for the next start.
//!
//! Besides faces, a theme carries display settings ([`ThemeSettings`]),
//! each a key beside its faces: `syntax-theme`, one of bat's themes for
//! the colours of source files and source blocks, and
//! `hide-emphasis-markers`, whether Org and Markdown emphasis and code
//! markers show (a layout setting: it changes widths, so the views that
//! restyle for a new generation render and wrap again). Settings are sparse
//! like faces and composite through the same stack: the topmost theme that
//! sets one decides, and with none it keeps its built-in default. They are
//! part of the resolved table, so a change of settings is a new generation
//! like any change of faces.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use ov_render::Face;

/// A face's resolved channels and the SGR sequence that selects it in
/// styled text. `None` is the terminal's default colour.
pub(crate) struct FaceSpec {
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub attrs: u16,
    /// The SGR sequence that selects this face in styled text: empty for a
    /// face that sets nothing.
    pub ansi: &'static str,
}

/// A face: an index into the active [`ResolvedTheme`]. Dereferencing reads
/// the active table, so `faces::LINK.ansi` is always the current theme's.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct FaceId(u16);

impl FaceId {
    /// This face in the active theme.
    pub(crate) fn get(self) -> &'static FaceSpec {
        &current().specs[self.0 as usize]
    }

    #[cfg(test)]
    pub(crate) fn name(self) -> &'static str {
        DEFAULTS[self.0 as usize].0
    }

    /// Whether this is a source syntax face (see [`SyntaxFaces`]).
    fn is_syntax(self) -> bool {
        DEFAULTS[self.0 as usize].0.starts_with("syntax-")
    }

    /// The face called `name`.
    pub(crate) fn named(name: &str) -> Option<Self> {
        DEFAULTS
            .iter()
            .position(|(face, _, _)| *face == name)
            .map(|index| Self(index as u16))
    }

    /// Every face, in table order.
    #[cfg(test)]
    pub(crate) fn all() -> impl Iterator<Item = Self> {
        (0..DEFAULTS.len()).map(|index| Self(index as u16))
    }

    /// What the face is for, as the README lists it.
    #[cfg(test)]
    pub(crate) fn doc(self) -> &'static str {
        DEFAULTS[self.0 as usize].2.trim()
    }

    /// The built-in default of this face.
    #[cfg(test)]
    pub(crate) fn default_style(self) -> FaceStyle {
        DEFAULTS[self.0 as usize].1
    }
}

/// Formats as the face's SGR sequence, so `format!("{FACE}text")` styles.
impl std::fmt::Display for FaceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.ansi)
    }
}

impl Deref for FaceId {
    type Target = FaceSpec;

    fn deref(&self) -> &FaceSpec {
        self.get()
    }
}

/// A complete face: every channel decided.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub(crate) struct FaceStyle {
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub attrs: u16,
}

impl FaceStyle {
    const fn plain() -> Self {
        Self {
            fg: None,
            bg: None,
            attrs: 0,
        }
    }
    const fn fg(self, r: u8, g: u8, b: u8) -> Self {
        Self {
            fg: Some([r, g, b]),
            ..self
        }
    }
    const fn bg(self, r: u8, g: u8, b: u8) -> Self {
        Self {
            bg: Some([r, g, b]),
            ..self
        }
    }
    const fn with(self, attr: u16) -> Self {
        Self {
            attrs: self.attrs | attr,
            ..self
        }
    }
    const fn bold(self) -> Self {
        self.with(Face::BOLD)
    }

    /// The SGR parameter groups that select this face, in a fixed order:
    /// attributes, then foreground, then background.
    fn sgr_groups(self) -> Vec<String> {
        let mut groups: Vec<String> = ATTRIBUTES
            .iter()
            .filter(|(_, bit, _)| self.attrs & bit != 0)
            .map(|(_, _, code)| (*code).to_owned())
            .collect();
        if let Some([r, g, b]) = self.fg {
            groups.push(format!("38;2;{r};{g};{b}"));
        }
        if let Some([r, g, b]) = self.bg {
            groups.push(format!("48;2;{r};{g};{b}"));
        }
        groups
    }

    /// The one SGR sequence that selects this face, or nothing.
    fn sgr(self) -> String {
        sgr_of(&self.sgr_groups())
    }
}

fn sgr_of(groups: &[String]) -> String {
    if groups.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", groups.join(";"))
    }
}

/// Attribute names as a faces file spells them (Emacs's where it has
/// one), their bits, and their SGR codes, in the order the SGR string
/// lists them.
const ATTRIBUTES: &[(&str, u16, &str)] = &[
    ("bold", Face::BOLD, "1"),
    ("dim", Face::DIM, "2"),
    ("italic", Face::ITALIC, "3"),
    ("underline", Face::UNDERLINE, "4"),
    ("inverse-video", Face::REVERSE, "7"),
    ("strike-through", Face::STRIKE, "9"),
    ("overline", Face::OVERLINE, "53"),
];

const fn fg(r: u8, g: u8, b: u8) -> FaceStyle {
    FaceStyle::plain().fg(r, g, b)
}
const fn bg(r: u8, g: u8, b: u8) -> FaceStyle {
    FaceStyle::plain().bg(r, g, b)
}
const fn attrs(attrs: u16) -> FaceStyle {
    FaceStyle::plain().with(attrs)
}

/// Declares every face: its constant, its name, its default and its
/// documentation, which the README's face table repeats (a test keeps the
/// two in step).
macro_rules! faces {
    ($($(#[doc = $doc:literal])+ $id:ident $name:literal = $style:expr;)*) => {
        // The variants only number the faces, named as their constants,
        // and are never constructed.
        #[allow(non_camel_case_types, clippy::upper_case_acronyms, dead_code)]
        #[repr(u16)]
        enum Index {
            $($id),*
        }
        $(
            $(#[doc = $doc])+
            pub(crate) const $id: FaceId = FaceId(Index::$id as u16);
        )*
        /// Every face's name, default and documentation, indexed by `FaceId`.
        const DEFAULTS: &[(&str, FaceStyle, &str)] = &[
            $(($name, $style, concat!($($doc),+))),*
        ];
    };
}

const PROMPT_DEFAULT: FaceStyle = fg(194, 155, 185);

faces! {
    /// Pending prefix key labels.
    WHICH_KEY_KEY "which-key-key" = fg(130, 205, 250).bold();
    /// Pending prefix command names.
    WHICH_KEY_COMMAND "which-key-command" = fg(220, 220, 220);
    /// A prefix group within the pending choices.
    WHICH_KEY_PREFIX "which-key-prefix" = fg(189, 165, 238).bold();
    // Org and Markdown documents.
    /// Level 1 headings.
    ORG_LEVEL_1 "org-level-1" = fg(81, 175, 239).bold();
    /// Level 2 headings.
    ORG_LEVEL_2 "org-level-2" = fg(197, 123, 219);
    /// Level 3 headings.
    ORG_LEVEL_3 "org-level-3" = fg(169, 145, 241).bold();
    /// Level 4 headings.
    ORG_LEVEL_4 "org-level-4" = fg(124, 195, 243).bold();
    /// Level 5 headings.
    ORG_LEVEL_5 "org-level-5" = fg(211, 156, 228).bold();
    /// Level 6 headings.
    ORG_LEVEL_6 "org-level-6" = fg(168, 215, 247).bold();
    /// Level 7 headings.
    ORG_LEVEL_7 "org-level-7" = fg(226, 189, 237).bold();
    /// Level 8 headings and deeper.
    ORG_LEVEL_8 "org-level-8" = fg(220, 239, 251).bold();
    /// The title of a heading marked DONE.
    ORG_HEADLINE_DONE "org-headline-done" = fg(153, 153, 153);
    /// The leading stars of a heading.
    ORG_HIDE "org-hide" = fg(36, 39, 48);
    /// The TODO keyword.
    ORG_TODO "org-todo" = fg(0, 95, 255).with(Face::DIM);
    /// The DONE and CANCELLED keywords.
    ORG_DONE "org-done" = fg(34, 139, 34).with(Face::DIM);
    /// The STARTED keyword.
    ORG_TODO_STARTED "org-todo-started" = fg(255, 165, 0).with(Face::DIM);
    /// The WAITING keyword.
    ORG_TODO_WAITING "org-todo-waiting" = fg(255, 165, 0).with(Face::DIM);
    /// A heading's priority cookie.
    ORG_PRIORITY "org-priority" = fg(255, 165, 0);
    /// A heading's tags.
    ORG_TAG "org-tag" = fg(98, 104, 110);
    /// The level number after a heading's bullet.
    ORG_LEVEL_NUMBER "org-level-number" = fg(52, 55, 60).with(Face::DIM);
    /// Comment lines and the COMMENT heading keyword.
    ORG_COMMENT "org-comment" = fg(96, 101, 111);
    /// `#+RESULTS:` lines.
    ORG_META_LINE "org-meta-line" = fg(126, 126, 135);
    /// Links.
    LINK "link" = fg(81, 175, 239).bold().with(Face::UNDERLINE);
    /// Link anchors (`<<target>>`).
    ORG_TARGET "org-target" = fg(198, 164, 108).bold();
    /// Link targets inside source blocks.
    ORG_CODEREF "org-coderef" = fg(198, 164, 108);
    /// Inline code, Markdown code spans and fixed-width lines.
    ORG_CODE "org-code" = fg(255, 211, 155);
    /// Verbatim text.
    ORG_VERBATIM "org-verbatim" = fg(123, 194, 117);
    /// Bold text.
    BOLD "bold" = attrs(Face::BOLD);
    /// Italic text.
    ITALIC "italic" = attrs(Face::ITALIC);
    /// Underlined text.
    UNDERLINE "underline" = attrs(Face::UNDERLINE);
    /// Struck-through text.
    STRIKE_THROUGH "strike-through" = attrs(Face::STRIKE);
    /// Emphasis markers and Markdown backticks.
    ORG_EMPHASIS_MARKER "org-emphasis-marker" = fg(54, 58, 66);
    /// Timestamps.
    ORG_DATE "org-date" = fg(30, 144, 255);
    /// LaTeX fragments and environments.
    ORG_LATEX_AND_RELATED "org-latex-and-related" = fg(188, 143, 203);
    /// Superscripts with no Unicode superscript characters.
    ORG_SUPERSCRIPT "org-superscript" = fg(132, 100, 142);
    /// Subscripts with no Unicode subscript characters.
    ORG_SUBSCRIPT "org-subscript" = fg(60, 127, 136);
    /// List checkboxes.
    ORG_CHECKBOX "org-checkbox" = fg(123, 194, 117).bold();
    /// Drawer delimiters (`:PROPERTIES:`, `:END:`).
    ORG_DRAWER "org-drawer" = fg(98, 104, 110);
    /// Property keys and CLOCK outside a logbook.
    ORG_SPECIAL_KEYWORD "org-special-keyword" = fg(85, 85, 85);
    /// Property values.
    ORG_PROPERTY_VALUE "org-property-value" = fg(126, 126, 135);
    /// Logbook entries.
    ORG_LOGBOOK "org-logbook" = fg(177, 180, 183);
    /// Table borders and rules.
    ORG_TABLE_BORDER "org-table-border" = fg(98, 104, 110);
    /// Source block backgrounds.
    ORG_BLOCK "org-block" = bg(26, 29, 36);
    /// Source block frames.
    ORG_BLOCK_BORDER "org-block-border" = fg(98, 104, 110);
    /// The continuation sigil on a wrapped source or table row.
    LINE_WRAP_CONTINUATION "line-wrap-continuation" = fg(68, 72, 78);
    /// The end marker on a wrapped source row.
    LINE_WRAP_INDICATOR "line-wrap-indicator" = fg(92, 165, 206);
    /// The left gutter when source text is hidden to the left.
    LINE_TRUNCATION_GUTTER "line-truncation-gutter" = bg(39, 65, 80);
    /// The ellipsis when source text is hidden to the right.
    LINE_TRUNCATION_INDICATOR "line-truncation-indicator" = fg(92, 165, 206);
    /// Keyboard events.
    STATS_KEY "stats-key" = fg(109, 190, 119);
    /// Mouse button and motion events.
    STATS_MOUSE "stats-mouse" = fg(220, 139, 197);
    /// Mouse wheel events.
    STATS_WHEEL "stats-wheel" = fg(90, 195, 210);
    /// Terminal resize events.
    STATS_RESIZE "stats-resize" = fg(239, 166, 92);
    /// Terminal focus events.
    STATS_FOCUS "stats-focus" = fg(170, 148, 222);
    /// Paste events.
    STATS_PASTE "stats-paste" = fg(181, 202, 115);
    /// Timer events.
    STATS_TIMER "stats-timer" = fg(145, 154, 165);
    /// File change events.
    STATS_FILE "stats-file" = fg(231, 196, 100);
    /// Socket and controller events.
    STATS_SOCKET "stats-socket" = fg(100, 159, 226);
    /// Worker completion events.
    STATS_WORKER "stats-worker" = fg(225, 117, 124);
    /// Asynchronous preview events.
    STATS_ASYNC_PREVIEW "stats-async-preview" = fg(108, 126, 168);
    /// Equal dominant event types in one aggregated chart cell.
    STATS_MIXED "stats-mixed" = fg(220, 220, 220);
    /// Statistics labels and the 60fps frame reference.
    STATS_GUIDE "stats-guide" = fg(105, 145, 155);
    /// The 120fps frame reference.
    STATS_120FPS "stats-120fps" = fg(80, 230, 240);
    /// The 30fps distribution reference.
    STATS_30FPS "stats-30fps" = fg(215, 135, 175);
    /// The platform memory plot under the statistics timeline.
    STATS_MEMORY "stats-memory" = fg(232, 72, 152);
    /// The compact statistics table header.
    STATS_TABLE_HEADER "stats-table-header" = fg(245, 245, 245).bold();
    /// Aggregate labels and counts in the statistics table.
    STATS_TABLE_AGGREGATE "stats-table-aggregate" = fg(238, 238, 238);
    /// Event-type labels and counts in the statistics table.
    STATS_TABLE_EVENT "stats-table-event" = fg(221, 221, 221);
    /// Command labels and counts in the statistics table.
    STATS_TABLE_COMMAND "stats-table-command" = fg(204, 204, 204);
    /// Green latency ramp, level 1 of 16 (fast to slow).
    STATS_TABLE_FAST_00 "stats-table-fast-00" = fg(155, 210, 138);
    /// Green latency ramp, level 2 of 16 (fast to slow).
    STATS_TABLE_FAST_01 "stats-table-fast-01" = fg(150, 205, 134);
    /// Green latency ramp, level 3 of 16 (fast to slow).
    STATS_TABLE_FAST_02 "stats-table-fast-02" = fg(144, 200, 130);
    /// Green latency ramp, level 4 of 16 (fast to slow).
    STATS_TABLE_FAST_03 "stats-table-fast-03" = fg(139, 195, 125);
    /// Green latency ramp, level 5 of 16 (fast to slow).
    STATS_TABLE_FAST_04 "stats-table-fast-04" = fg(133, 190, 121);
    /// Green latency ramp, level 6 of 16 (fast to slow).
    STATS_TABLE_FAST_05 "stats-table-fast-05" = fg(128, 185, 117);
    /// Green latency ramp, level 7 of 16 (fast to slow).
    STATS_TABLE_FAST_06 "stats-table-fast-06" = fg(123, 180, 113);
    /// Green latency ramp, level 8 of 16 (fast to slow).
    STATS_TABLE_FAST_07 "stats-table-fast-07" = fg(117, 175, 109);
    /// Green latency ramp, level 9 of 16 (fast to slow).
    STATS_TABLE_FAST_08 "stats-table-fast-08" = fg(112, 169, 104);
    /// Green latency ramp, level 10 of 16 (fast to slow).
    STATS_TABLE_FAST_09 "stats-table-fast-09" = fg(106, 164, 100);
    /// Green latency ramp, level 11 of 16 (fast to slow).
    STATS_TABLE_FAST_10 "stats-table-fast-10" = fg(101, 159, 96);
    /// Green latency ramp, level 12 of 16 (fast to slow).
    STATS_TABLE_FAST_11 "stats-table-fast-11" = fg(96, 154, 92);
    /// Green latency ramp, level 13 of 16 (fast to slow).
    STATS_TABLE_FAST_12 "stats-table-fast-12" = fg(90, 149, 88);
    /// Green latency ramp, level 14 of 16 (fast to slow).
    STATS_TABLE_FAST_13 "stats-table-fast-13" = fg(85, 144, 83);
    /// Green latency ramp, level 15 of 16 (fast to slow).
    STATS_TABLE_FAST_14 "stats-table-fast-14" = fg(79, 139, 79);
    /// Green latency ramp, level 16 of 16 (fast to slow).
    STATS_TABLE_FAST_15 "stats-table-fast-15" = fg(74, 134, 75);
    /// Microsecond units in the compact statistics table.
    STATS_TABLE_MICROSECONDS "stats-table-microseconds" = fg(170, 170, 170);
    /// Slow latency gradient point at 8 ms, the frame budget.
    STATS_TABLE_OVER_BUDGET "stats-table-over-budget" = fg(36, 98, 56);
    /// Slow latency gradient point at 12 ms.
    STATS_TABLE_SLOW_12MS "stats-table-slow-12ms" = fg(66, 128, 214);
    /// Slow latency gradient point at 14 ms.
    STATS_TABLE_SLOW_14MS "stats-table-slow-14ms" = fg(62, 172, 160);
    /// Slow latency gradient point at 16 ms.
    STATS_TABLE_SLOW_16MS "stats-table-slow-16ms" = fg(179, 199, 82);
    /// Slow latency gradient point at 17 ms.
    STATS_TABLE_SLOW_17MS "stats-table-slow-17ms" = fg(232, 203, 72);
    /// Slow latency gradient point at 25 ms.
    STATS_TABLE_SLOW_25MS "stats-table-slow-25ms" = fg(224, 145, 60);
    /// Slow latency gradient point at 33 ms (a 30fps frame) and above.
    STATS_TABLE_OVER_FRAME "stats-table-over-frame" = fg(163, 44, 44);
    /// Compact distribution numerical summaries.
    STATS_SUMMARY "stats-summary" = fg(128, 128, 128);
    /// Aggregate and command distribution bars.
    STATS_DISTRIBUTION "stats-distribution" = fg(140, 140, 140);
    /// Selected distribution bars sharing inspected events.
    STATS_DISTRIBUTION_SELECTED "stats-distribution-selected" = fg(255, 215, 95);
    /// Distribution axes and count/latency ticks.
    STATS_AXIS "stats-axis" = fg(208, 208, 208);
    /// The p50 distribution marker and label.
    STATS_P50_MARKER "stats-p50-marker" = fg(135, 175, 135);
    /// The p75 distribution marker and label.
    STATS_P75_MARKER "stats-p75-marker" = fg(135, 175, 95);
    /// The p95 distribution marker and label.
    STATS_P95_MARKER "stats-p95-marker" = fg(215, 175, 135);
    /// The rolling p50 latency band background.
    STATS_P50 "stats-p50" = bg(0, 24, 0);
    /// The rolling p75 latency band background.
    STATS_P75 "stats-p75" = bg(0, 14, 0);
    /// The rolling p95 latency band background.
    STATS_P95 "stats-p95" = bg(0, 6, 0);
    /// The title in a document header.
    DOCUMENT_HEADER_TITLE "document-header-title" = fg(197, 123, 219).bold();
    /// The file name in a document header.
    DOCUMENT_HEADER_FILE "document-header-file" = attrs(Face::DIM);
    /// The document title row's label.
    ORG_DOCUMENT_INFO_KEYWORD "org-document-info-keyword" = fg(137, 140, 145);
    /// The document title row's title.
    ORG_DOCUMENT_TITLE "org-document-title" = fg(210, 180, 140).bold();
    /// ERROR entries in `*log*`.
    LOG_ERROR "log-error" = fg(220, 95, 95).bold();
    /// WARN entries in `*log*`.
    LOG_WARN "log-warn" = fg(255, 165, 0).bold();
    /// PERF entries in `*log*`.
    LOG_PERF "log-perf" = fg(188, 143, 203).bold();
    /// INFO entries in `*log*`.
    LOG_INFO "log-info" = fg(137, 140, 145);

    // Source syntax captures (see `SyntaxFaces`): a face sets only what it
    // names over the syntax theme's colour, so their defaults are empty.
    /// Keywords in source coloured by tree-sitter.
    SYNTAX_KEYWORD "syntax-keyword" = FaceStyle::plain();
    /// Storage keywords such as `fn`, `let` and `struct`.
    SYNTAX_KEYWORD_STORAGE "syntax-keyword-storage" = FaceStyle::plain();
    /// Modifier keywords such as `pub` and `mut`.
    SYNTAX_KEYWORD_MODIFIER "syntax-keyword-modifier" = FaceStyle::plain();
    /// Function and method calls.
    SYNTAX_FUNCTION "syntax-function" = FaceStyle::plain();
    /// Function names where they are defined.
    SYNTAX_FUNCTION_DEFINITION "syntax-function-definition" = FaceStyle::plain();
    /// Method calls.
    SYNTAX_FUNCTION_METHOD "syntax-function-method" = FaceStyle::plain();
    /// Macro invocations.
    SYNTAX_FUNCTION_MACRO "syntax-function-macro" = FaceStyle::plain();
    /// Type names.
    SYNTAX_TYPE "syntax-type" = FaceStyle::plain();
    /// Type names where they are defined.
    SYNTAX_TYPE_DEFINITION "syntax-type-definition" = FaceStyle::plain();
    /// Built-in types such as `u32` and `str`.
    SYNTAX_TYPE_BUILTIN "syntax-type-builtin" = FaceStyle::plain();
    /// Constructors and capitalized names such as enum variants.
    SYNTAX_CONSTRUCTOR "syntax-constructor" = FaceStyle::plain();
    /// Fields and properties.
    SYNTAX_PROPERTY "syntax-property" = FaceStyle::plain();
    /// Function and closure parameters.
    SYNTAX_VARIABLE_PARAMETER "syntax-variable-parameter" = FaceStyle::plain();
    /// Built-in variables such as `self`.
    SYNTAX_VARIABLE_BUILTIN "syntax-variable-builtin" = FaceStyle::plain();
    /// Labels and lifetimes.
    SYNTAX_LABEL "syntax-label" = FaceStyle::plain();
    /// Comments.
    SYNTAX_COMMENT "syntax-comment" = FaceStyle::plain();
    /// Documentation comments.
    SYNTAX_COMMENT_DOCUMENTATION "syntax-comment-documentation" = FaceStyle::plain();
    /// Strings and characters.
    SYNTAX_STRING "syntax-string" = FaceStyle::plain();
    /// Escape sequences in strings.
    SYNTAX_ESCAPE "syntax-escape" = FaceStyle::plain();
    /// Constants.
    SYNTAX_CONSTANT "syntax-constant" = FaceStyle::plain();
    /// Built-in constants such as `true` and numbers.
    SYNTAX_CONSTANT_BUILTIN "syntax-constant-builtin" = FaceStyle::plain();
    /// Numbers, in grammars that capture them apart from constants.
    SYNTAX_NUMBER "syntax-number" = FaceStyle::plain();
    /// Attributes.
    SYNTAX_ATTRIBUTE "syntax-attribute" = FaceStyle::plain();
    /// Operators.
    SYNTAX_OPERATOR "syntax-operator" = FaceStyle::plain();
    /// Markup tags.
    SYNTAX_TAG "syntax-tag" = FaceStyle::plain();

    // Interface.
    /// The mode line band; segments set their own foreground.
    MODELINE_BAR "mode-line" = bg(34, 34, 34);
    /// Laid over the mode line of every window but the selected one.
    MODELINE_INACTIVE "mode-line-inactive" = fg(118, 118, 118).bg(22, 22, 22);
    /// The body background of the other windows; off by default.
    AUTO_DIM "auto-dim-other-buffers" = FaceStyle::plain();
    /// The directory in the mode line.
    MODELINE_DIRECTORY "mode-line-directory" = fg(160, 160, 160);
    /// The file name in the mode line.
    MODELINE_FILENAME "mode-line-buffer-id" = fg(231, 231, 231).bold();
    /// The Org mode icon in the mode line.
    MODELINE_ICON_ORG "mode-line-icon-org" = fg(197, 123, 219);
    /// The Markdown mode icon in the mode line.
    MODELINE_ICON_MARKDOWN "mode-line-icon-markdown" = fg(84, 166, 219);
    /// The Rust mode icon in the mode line.
    MODELINE_ICON_RUST "mode-line-icon-rust" = fg(222, 143, 74);
    /// The Python mode icon in the mode line.
    MODELINE_ICON_PYTHON "mode-line-icon-python" = fg(113, 166, 218);
    /// The JavaScript mode icon in the mode line.
    MODELINE_ICON_JAVASCRIPT "mode-line-icon-javascript" = fg(219, 193, 89);
    /// The TypeScript mode icon in the mode line.
    MODELINE_ICON_TYPESCRIPT "mode-line-icon-typescript" = fg(90, 153, 215);
    /// The JSON mode icon in the mode line.
    MODELINE_ICON_JSON "mode-line-icon-json" = fg(195, 179, 89);
    /// The TOML mode icon in the mode line.
    MODELINE_ICON_TOML "mode-line-icon-toml" = fg(174, 174, 174);
    /// The Emacs Lisp mode icon in the mode line.
    MODELINE_ICON_ELISP "mode-line-icon-elisp" = fg(157, 116, 198);
    /// Every other mode's icon in the mode line.
    MODELINE_ICON_OTHER "mode-line-icon-other" = fg(164, 164, 164);
    /// The breadcrumb header, unfilled by default.
    HEADER "header-line" = FaceStyle::plain();
    /// A companion header while its window has keyboard focus.
    HEADER_ACTIVE "header-line-active" = attrs(Face::BOLD);
    /// The selected companion row while its window has keyboard focus.
    OUTLINE_SELECTED_ACTIVE "outline-selected-active" = attrs(Face::BOLD);
    /// The text of an outline companion without keyboard focus.
    OUTLINE_INACTIVE "outline-inactive" = attrs(Face::DIM);
    /// The outline preamble entry.
    OUTLINE_FRONT_MATTER "outline-front-matter" = fg(160, 160, 170).with(Face::ITALIC);
    /// The separator between breadcrumbs.
    HEADER_SEPARATOR "header-line-separator" = fg(105, 108, 113);
    /// The nearest directory of a file picker path.
    FILE_PICKER_DIRECTORY_NEAR "file-picker-directory-near" = fg(199, 199, 199);
    /// The second directory of a file picker path.
    FILE_PICKER_DIRECTORY_MIDDLE "file-picker-directory-middle" = fg(181, 181, 181);
    /// The third directory of a file picker path.
    FILE_PICKER_DIRECTORY_FAR "file-picker-directory-far" = fg(163, 163, 163);
    /// Directories further out in a file picker path.
    FILE_PICKER_DIRECTORY_DISTANT "file-picker-directory-distant" = fg(154, 154, 154);
    /// The current-line marker and selected tree row background.
    SELECTED_LINE "hl-line" = bg(38, 38, 38);
    /// The current-line marker and tree selection of every unselected window.
    SELECTED_LINE_INACTIVE "hl-line-inactive" = bg(30, 30, 30);
    /// The background under a hovered link; the link keeps its foreground.
    LINK_HOVER "link-hover" = bg(64, 61, 57);
    /// Search matches.
    SEARCH_MATCH "lazy-highlight" = fg(223, 223, 223).bg(56, 122, 167).bold();
    /// The current search match.
    SEARCH_CURRENT_MATCH "isearch" = fg(255, 255, 255).bg(139, 0, 0);
    /// Line numbers of search results.
    SEARCH_LINE "search-line-number" = fg(125, 128, 136);
    /// Result line numbers on the opposite side of the search origin.
    SEARCH_WRAPPED_LINE "search-wrapped-line-number" = fg(219, 181, 89);
    /// The marker of the selected search result.
    SEARCH_MARKER "search-marker" = fg(84, 166, 219);
    /// The background of the first tree cell for a collected picker target.
    PICKER_COLLECTED "picker-collected" = bg(166, 218, 149);
    /// Delta's hunk header in a commit view: file name, line number and box.
    HUNK_HEADER "diff-hunk-header" = fg(84, 166, 219);
    /// A minibuffer prompt's label.
    SEARCH_PROMPT "minibuffer-prompt" = PROMPT_DEFAULT;
    /// A directory window's search prompt label.
    DIRECTORY_SEARCH_PROMPT "directory-search-prompt" = PROMPT_DEFAULT;
    /// The match count beside a directory search prompt.
    DIRECTORY_SEARCH_COUNT "directory-search-count" = fg(128, 128, 128);
    /// A Git project root in a generated directory tree.
    PATH_TREE_PROJECT "path-tree-project" = fg(222, 173, 116);
    /// Dim connectors in a generated directory tree.
    PATH_TREE_CONNECTOR "path-tree-connector" = fg(48, 48, 48);
    /// Context directories outside a project.
    PATH_TREE_ANCESTOR "path-tree-ancestor" = fg(154, 154, 154);
    /// Directories inside a project.
    PATH_TREE_DIRECTORY "path-tree-directory" = FaceStyle::plain();
    /// The project component in a current-directory path below its root.
    DIRECTORY_PROJECT_ROOT "directory-project-root" = fg(197, 123, 219).bold();
    // Directory-mode entries. Each inherits the face named in `INHERITS`, so
    // a theme can restyle the listing alone.
    /// Directories in a directory-mode listing.
    DIRECTORY_ENTRY_DIRECTORY "directory-entry-directory" = fg(81, 175, 239).bold();
    /// Org files in a directory-mode listing.
    DIRECTORY_ENTRY_ORG "directory-entry-org" = fg(197, 123, 219);
    /// Markdown files in a directory-mode listing.
    DIRECTORY_ENTRY_MARKDOWN "directory-entry-markdown" = fg(110, 200, 150);
    /// Rust files in a directory-mode listing.
    DIRECTORY_ENTRY_RUST "directory-entry-rust" = fg(222, 143, 74);
    /// Python files in a directory-mode listing.
    DIRECTORY_ENTRY_PYTHON "directory-entry-python" = fg(160, 200, 110);
    /// JavaScript files in a directory-mode listing.
    DIRECTORY_ENTRY_JAVASCRIPT "directory-entry-javascript" = fg(219, 193, 89);
    /// TypeScript files in a directory-mode listing.
    DIRECTORY_ENTRY_TYPESCRIPT "directory-entry-typescript" = fg(220, 120, 130);
    /// JSON files in a directory-mode listing.
    DIRECTORY_ENTRY_JSON "directory-entry-json" = fg(195, 179, 89);
    /// TOML files in a directory-mode listing.
    DIRECTORY_ENTRY_TOML "directory-entry-toml" = fg(174, 174, 174);
    /// Emacs Lisp files in a directory-mode listing.
    DIRECTORY_ENTRY_ELISP "directory-entry-elisp" = fg(157, 116, 198);
    /// Other files in a directory-mode listing.
    DIRECTORY_ENTRY_OTHER "directory-entry-other" = fg(164, 164, 164);
    /// Unselected search matches in a directory-mode listing.
    DIRECTORY_SEARCH_MATCH "directory-search-match" = bg(60, 60, 60);
    /// The minibuffer's cursor.
    MINIBUFFER_CURSOR "cursor" = bg(220, 50, 47);
    /// The minibuffer, echo area and picker result rows.
    SEARCH_RESULT "search-result" = FaceStyle::plain();
    /// The selected picker result and the selected tree row while searching.
    SEARCH_SELECTED_RESULT "search-selected-result" = bg(24, 24, 24);
    /// Locations and descriptions beside picker results.
    COMPLETIONS_ANNOTATIONS "completions-annotations" = fg(137, 140, 145);
    /// The file and line of a definition in the xref picker.
    XREF_LOCATION "xref-location" = fg(140, 140, 140);
    /// The position notice in the echo area, which fades from this colour.
    POSITION_NOTICE "position-notice" = fg(128, 128, 128);
    /// The target Org file's title beside its hovered link target in the echo area.
    LINK_TARGET_TITLE "link-target-title" = fg(137, 140, 145);
    /// Separators and the ellipsis of an outline path in heading search.
    OUTLINE_PATH "outline-path" = fg(128, 128, 128);
    /// A heading's ID beside it in the tree.
    OUTLINE_ID "outline-id" = fg(96, 101, 111);
    /// Symbol names in a source outline and imenu.
    OUTLINE_SYMBOL "outline-symbol" = fg(82, 174, 223);
    /// Declaration keywords in a source outline and imenu.
    OUTLINE_KEYWORD "outline-keyword" = fg(197, 148, 197);
    /// Divider between a buffer's tree companion and contents.
    VERTICAL_BORDER "vertical-border" = fg(90, 90, 90);
    /// The faint inset border around a link preview.
    PREVIEW_BORDER "preview-border" = fg(70, 70, 70);
    /// The divider between two windows while hovered or dragged.
    VERTICAL_BORDER_HIGHLIGHT "vertical-border-highlight" = fg(84, 166, 219).bold();
    /// The ellipsis after a folded definition's first line.
    FOLD_MARKER "fold-marker" = fg(110, 112, 118);
    /// The landing pulse at its brightest.
    PULSE_START "pulse-highlight-start" = bg(44, 93, 164);
    /// The colour the landing pulse fades to on a row with no background.
    PULSE_REST "pulse-rest" = bg(12, 19, 27);
    /// Peak colour mixed faintly into repainted cells by the damage overlay.
    DAMAGE_REPAINT "damage-repaint" = bg(230, 55, 55);
    /// Peak colour for terminal-shifted cells (scroll reuse).
    DAMAGE_SHIFT "damage-shift" = bg(45, 190, 85);
    /// Damage overlay underlay when a cell uses the unknown terminal default.
    DAMAGE_REST "damage-rest" = bg(12, 19, 27);
    /// The file info panel's header band.
    FILE_INFO_HEADER "file-info-header" = bg(30, 30, 30);
    /// The file info panel's title.
    FILE_INFO_TITLE "file-info-title" = fg(210, 180, 140).bold();
    /// The file info panel's section headings.
    FILE_INFO_SECTION "file-info-section" = fg(145, 145, 145);
    /// Commit hashes in the file info panel.
    FILE_INFO_SHA "file-info-sha" = fg(130, 175, 130);
    /// The path in the file info panel's mode line.
    FILE_INFO_PATH "file-info-path" = fg(153, 155, 159);
    /// The file info panel's header band in its warm skin.
    FILE_INFO_WARM_HEADER "file-info-warm-header" = bg(42, 35, 31);
    /// The file info panel's title in its warm skin.
    FILE_INFO_WARM_TITLE "file-info-warm-title" = fg(222, 178, 123).bold();
    /// The file info panel's section headings in its warm skin.
    FILE_INFO_WARM_SECTION "file-info-warm-section" = fg(173, 148, 130);
    /// Commit hashes in the file info panel's warm skin.
    FILE_INFO_WARM_SHA "file-info-warm-sha" = fg(178, 167, 112);
    /// The file info panel's mode line band in its warm skin.
    FILE_INFO_WARM_MODE_LINE "file-info-warm-mode-line" = bg(37, 31, 29);
    /// The confirmation window's text and background.
    CONFIRM_WINDOW "confirm-window" = fg(208, 208, 208).bg(30, 30, 30);
    /// The confirmation window's border.
    CONFIRM_BORDER "confirm-border" = fg(105, 108, 113);
    /// The link or file a confirmation asks about.
    CONFIRM_TARGET "confirm-target" = fg(81, 175, 239);
    /// The confirmation window's buttons.
    CONFIRM_BUTTON "custom-button" = fg(231, 231, 231).bg(62, 62, 62).bold();
    /// The confirmation window's countdown to its automatic No.
    CONFIRM_COUNTDOWN "confirm-countdown" = fg(219, 181, 89);
}
/// Theme-backed duration ramp below the frame budget, by floor in exact
/// microseconds; from the budget up, [`STATS_TABLE_SLOW`] blends.
const STATS_TABLE_FAST: [(u64, FaceId); 16] = [
    (0, STATS_TABLE_FAST_00),
    (63, STATS_TABLE_FAST_01),
    (87, STATS_TABLE_FAST_02),
    (122, STATS_TABLE_FAST_03),
    (169, STATS_TABLE_FAST_04),
    (236, STATS_TABLE_FAST_05),
    (329, STATS_TABLE_FAST_06),
    (458, STATS_TABLE_FAST_07),
    (638, STATS_TABLE_FAST_08),
    (889, STATS_TABLE_FAST_09),
    (1239, STATS_TABLE_FAST_10),
    (1726, STATS_TABLE_FAST_11),
    (2404, STATS_TABLE_FAST_12),
    (3349, STATS_TABLE_FAST_13),
    (4666, STATS_TABLE_FAST_14),
    (6500, STATS_TABLE_FAST_15),
];

/// Latencies from the frame budget up: named points in microseconds,
/// blended every quarter millisecond.
pub(crate) const STATS_TABLE_SLOW: Gradient = Gradient {
    points: &[
        (8000, STATS_TABLE_OVER_BUDGET),
        (12_000, STATS_TABLE_SLOW_12MS),
        (14_000, STATS_TABLE_SLOW_14MS),
        (16_000, STATS_TABLE_SLOW_16MS),
        (17_000, STATS_TABLE_SLOW_17MS),
        (25_000, STATS_TABLE_SLOW_25MS),
        (33_000, STATS_TABLE_OVER_FRAME),
    ],
    step: 250,
    first: DEFAULTS.len() as u16,
};

/// Every gradient, its generated faces laid out after the named ones in
/// this order (each `first` follows the one before).
const GRADIENTS: &[&Gradient] = &[&STATS_TABLE_SLOW];

const _: () = assert!(STATS_TABLE_SLOW.is_valid());

/// The face of a latency of `us` microseconds in the statistics table: the
/// green ramp below the frame budget, the blended gradient from it up.
pub(crate) fn stats_table_duration(us: u64) -> FaceId {
    if let Some(face) = STATS_TABLE_SLOW.face(us) {
        return face;
    }
    let index = STATS_TABLE_FAST.partition_point(|(floor, _)| *floor <= us);
    STATS_TABLE_FAST[index.saturating_sub(1)].1
}

/// Whether `face` is one [`stats_table_duration`] gives.
#[cfg(test)]
pub(crate) fn is_stats_table_duration(face: FaceId) -> bool {
    STATS_TABLE_FAST.iter().any(|(_, fast)| *fast == face) || STATS_TABLE_SLOW.contains(face)
}

/// A gradient face family: named faces at points along a scale, such as
/// latencies in microseconds, and unnamed faces between them. When a theme
/// resolves, it generates one face per `step` from the first point to the
/// last, its colour on a smooth curve through the points' colours in Oklab
/// ([`OklabCurve`]), so a theme that sets a point's colour moves the blend
/// around it. The
/// generated faces have [`FaceId`]s of their own after the named ones, so a
/// position maps to a face by arithmetic and drawing stays a table lookup.
pub(crate) struct Gradient {
    /// Positions, ascending, each a multiple of `step` from the first.
    points: &'static [(u32, FaceId)],
    step: u32,
    /// The [`FaceId`] index of the generated face at the first point.
    first: u16,
}

impl Gradient {
    /// Generated faces, one per step from the first point to the last.
    const fn len(&self) -> usize {
        ((self.points[self.points.len() - 1].0 - self.points[0].0) / self.step) as usize + 1
    }

    /// Whether the points ascend on the step grid.
    const fn is_valid(&self) -> bool {
        if self.points.len() < 2 || self.step == 0 {
            return false;
        }
        let mut index = 1;
        while index < self.points.len() {
            let (before, after) = (self.points[index - 1].0, self.points[index].0);
            if after <= before || !(after - self.points[0].0).is_multiple_of(self.step) {
                return false;
            }
            index += 1;
        }
        true
    }

    /// The face at `position`: a named point's own face there, the
    /// generated face of the step at or below it between points, the last
    /// point's face beyond the last, and `None` before the first.
    pub(crate) fn face(&self, position: u64) -> Option<FaceId> {
        let start = u64::from(self.points[0].0);
        if position < start {
            return None;
        }
        let slot = ((position - start) / u64::from(self.step)).min(self.len() as u64 - 1);
        let at = start + slot * u64::from(self.step);
        Some(
            self.points
                .iter()
                .find(|(point, _)| u64::from(*point) == at)
                .map_or(FaceId(self.first + slot as u16), |(_, face)| *face),
        )
    }

    /// Whether `face` is one of this gradient's, named or generated.
    #[cfg(test)]
    pub(crate) fn contains(&self, face: FaceId) -> bool {
        self.points.iter().any(|(_, point)| *point == face)
            || (self.first..self.first + self.len() as u16).contains(&face.0)
    }

    /// The generated styles from the named ones in `styles`, in slot order.
    /// A colour every point sets follows a smooth curve through the points;
    /// anything else is the nearer point's.
    fn generate<'a>(&'a self, styles: &'a [FaceStyle]) -> impl Iterator<Item = FaceStyle> + 'a {
        let positions: Vec<f32> = self.points.iter().map(|(at, _)| *at as f32).collect();
        let curve = |channel: fn(&FaceStyle) -> Option<[u8; 3]>| {
            let colours: Option<Vec<[u8; 3]>> = self
                .points
                .iter()
                .map(|(_, face)| channel(&styles[face.0 as usize]))
                .collect();
            colours.map(|colours| OklabCurve::new(&positions, &colours))
        };
        let (fg, bg) = (curve(|style| style.fg), curve(|style| style.bg));
        (0..self.len()).map(move |slot| {
            let position = self.points[0].0 + slot as u32 * self.step;
            let upper = self
                .points
                .partition_point(|(point, _)| *point <= position)
                .clamp(1, self.points.len() - 1);
            let (from, below) = self.points[upper - 1];
            let (to, above) = self.points[upper];
            let nearer = if (position - from) * 2 < to - from {
                below
            } else {
                above
            };
            let nearer = styles[nearer.0 as usize];
            FaceStyle {
                fg: fg
                    .as_ref()
                    .map_or(nearer.fg, |curve| Some(curve.at(position as f32))),
                bg: bg
                    .as_ref()
                    .map_or(nearer.bg, |curve| Some(curve.at(position as f32))),
                attrs: nearer.attrs,
            }
        })
    }
}

/// A smooth colour curve through points in Oklab: per channel a monotone
/// cubic (Fritsch–Carlson), so it passes through every point, turns
/// without a visible crease at one, and never overshoots between two.
struct OklabCurve {
    positions: Vec<f32>,
    colours: Vec<[f32; 3]>,
    /// Each point's slope per channel.
    slopes: Vec<[f32; 3]>,
}

impl OklabCurve {
    fn new(positions: &[f32], colours: &[[u8; 3]]) -> Self {
        let colours: Vec<[f32; 3]> = colours.iter().map(|rgb| to_oklab(*rgb)).collect();
        let last = positions.len() - 1;
        let secant = |index: usize, channel: usize| {
            (colours[index + 1][channel] - colours[index][channel])
                / (positions[index + 1] - positions[index])
        };
        let slopes = (0..=last)
            .map(|index| {
                std::array::from_fn(|channel| {
                    if index == 0 {
                        return secant(0, channel);
                    }
                    if index == last {
                        return secant(last - 1, channel);
                    }
                    let (before, after) = (secant(index - 1, channel), secant(index, channel));
                    if before * after <= 0.0 {
                        // A turn in this channel: flat, so it cannot overshoot.
                        return 0.0;
                    }
                    let left = positions[index] - positions[index - 1];
                    let right = positions[index + 1] - positions[index];
                    let (w1, w2) = (2.0 * right + left, right + 2.0 * left);
                    (w1 + w2) / (w1 / before + w2 / after)
                })
            })
            .collect();
        Self {
            positions: positions.to_vec(),
            colours,
            slopes,
        }
    }

    /// The colour at `position`, between the first and last points.
    fn at(&self, position: f32) -> [u8; 3] {
        let upper = self
            .positions
            .partition_point(|point| *point <= position)
            .clamp(1, self.positions.len() - 1);
        let (from, to) = (self.positions[upper - 1], self.positions[upper]);
        let width = to - from;
        let t = (position - from) / width;
        let (t2, t3) = (t * t, t * t * t);
        from_oklab(std::array::from_fn(|channel| {
            (2.0 * t3 - 3.0 * t2 + 1.0) * self.colours[upper - 1][channel]
                + (t3 - 2.0 * t2 + t) * width * self.slopes[upper - 1][channel]
                + (3.0 * t2 - 2.0 * t3) * self.colours[upper][channel]
                + (t3 - t2) * width * self.slopes[upper][channel]
        }))
    }
}

fn to_oklab(rgb: [u8; 3]) -> [f32; 3] {
    let [r, g, b] = rgb.map(|channel| {
        let c = f32::from(channel) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    let l = (0.412_221_47 * r + 0.536_332_55 * g + 0.051_445_99 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn from_oklab([lightness, a, b]: [f32; 3]) -> [u8; 3] {
    let l = (lightness + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m = (lightness - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s = (lightness - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ]
    .map(|linear| {
        let c = if linear <= 0.003_130_8 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        (c * 255.0).round().clamp(0.0, 255.0) as u8
    })
}

/// Heading faces by level, deeper levels taking the last.
const LEVELS: [FaceId; 8] = [
    ORG_LEVEL_1,
    ORG_LEVEL_2,
    ORG_LEVEL_3,
    ORG_LEVEL_4,
    ORG_LEVEL_5,
    ORG_LEVEL_6,
    ORG_LEVEL_7,
    ORG_LEVEL_8,
];

/// The face of a heading at `level` (1 and up).
pub(crate) fn level(level: usize) -> FaceId {
    LEVELS[level.clamp(1, LEVELS.len()) - 1]
}

/// Blend a diagnostic tint into a cell's resolved background. Indexed colors
/// use the conventional xterm palette; an unknown terminal default uses the
/// configurable damage-rest face. Light themes can set that underlay too.
pub(super) fn damage_background(
    rgb: Option<[u8; 3]>,
    indexed: Option<u8>,
    shifted: bool,
    strength: f32,
) -> [u8; 3] {
    const ANSI: [[u8; 3]; 16] = [
        [0, 0, 0],
        [128, 0, 0],
        [0, 128, 0],
        [128, 128, 0],
        [0, 0, 128],
        [128, 0, 128],
        [0, 128, 128],
        [192, 192, 192],
        [128, 128, 128],
        [255, 0, 0],
        [0, 255, 0],
        [255, 255, 0],
        [0, 0, 255],
        [255, 0, 255],
        [0, 255, 255],
        [255, 255, 255],
    ];
    let under = rgb
        .or_else(|| {
            indexed.map(|index| match index {
                0..=15 => ANSI[usize::from(index)],
                16..=231 => {
                    let index = index - 16;
                    let channel = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
                    [
                        channel(index / 36),
                        channel(index / 6 % 6),
                        channel(index % 6),
                    ]
                }
                _ => [8 + 10 * (index - 232); 3],
            })
        })
        .or(DAMAGE_REST.bg)
        .unwrap_or_default();
    let peak = if shifted {
        DAMAGE_SHIFT.bg
    } else {
        DAMAGE_REPAINT.bg
    }
    .unwrap_or(under);
    let strength = strength.clamp(0.0, 1.0) * 0.18;
    std::array::from_fn(|i| {
        (f32::from(under[i]) + (f32::from(peak[i]) - f32::from(under[i])) * strength).round() as u8
    })
}

/// A composited, flat theme: every face resolved, with its SGR string.
pub(crate) struct ResolvedTheme {
    generation: u64,
    styles: Box<[FaceStyle]>,
    settings: ThemeSettings,
    specs: Box<[FaceSpec]>,
    link_continuation: &'static str,
    /// The composited sparse attributes of each syntax face a theme sets,
    /// by face (see [`SyntaxFaces`]).
    syntax: Box<[(FaceId, FaceAttributes)]>,
}

impl ResolvedTheme {
    fn build(styles: Vec<FaceStyle>, settings: ThemeSettings, generation: u64) -> Self {
        let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        // The named faces, then each gradient's generated ones at its ids.
        let mut all = styles.clone();
        for gradient in GRADIENTS {
            assert_eq!(all.len(), gradient.first as usize, "gradient ids overlap");
            all.extend(gradient.generate(&styles));
        }
        let mut specs: Vec<FaceSpec> = all
            .iter()
            .map(|style| FaceSpec {
                fg: style.fg,
                bg: style.bg,
                attrs: style.attrs,
                ansi: leak(style.sgr()),
            })
            .collect();
        // Link hit testing finds links by their sequence, so the link face
        // always has one: "not underlined" when it sets nothing.
        let mut link = styles[LINK.0 as usize].sgr_groups();
        if link.is_empty() {
            link.push("24".to_owned());
        }
        specs[LINK.0 as usize].ansi = leak(sgr_of(&link));
        let link_continuation = leak(link_continuation_sgr(link));
        Self {
            generation,
            styles: styles.into_boxed_slice(),
            settings,
            specs: specs.into_boxed_slice(),
            link_continuation,
            syntax: Box::default(),
        }
    }

    fn with_syntax(mut self, syntax: Vec<(FaceId, FaceAttributes)>) -> Self {
        self.syntax = syntax.into_boxed_slice();
        self
    }
}

/// The SGR sequence that restarts a link on a wrapped row, from the link
/// face's parameter groups. It renders as the link face does but differs
/// from its sequence, so link hit testing can tell a continued link from a
/// new one: the first two groups swapped, or the only one repeated.
fn link_continuation_sgr(mut groups: Vec<String>) -> String {
    match groups.len() {
        0 => {}
        1 => groups.push(groups[0].clone()),
        _ => groups.swap(0, 1),
    }
    sgr_of(&groups)
}

/// The SGR sequence that restarts a link on a wrapped row (see
/// [`link_continuation_sgr`]).
pub(crate) fn link_continuation() -> &'static str {
    current().link_continuation
}

static DEFAULT_THEME: OnceLock<&'static ResolvedTheme> = OnceLock::new();
/// The active table, or null for the default theme.
static CURRENT: AtomicPtr<ResolvedTheme> = AtomicPtr::new(std::ptr::null_mut());
/// Every table built so far, for reuse by content.
static TABLES: Mutex<Vec<&'static ResolvedTheme>> = Mutex::new(Vec::new());

fn default_theme() -> &'static ResolvedTheme {
    DEFAULT_THEME.get_or_init(|| {
        let theme: &'static ResolvedTheme = Box::leak(Box::new(ResolvedTheme::build(
            composite(&[]),
            ThemeSettings::default(),
            0,
        )));
        TABLES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(theme);
        theme
    })
}

#[cfg(test)]
thread_local! {
    /// Tests run in parallel threads of one process: a test's theme swap
    /// is its own thread's, so it cannot restyle another test's render.
    static TEST_THEME: std::cell::Cell<Option<&'static ResolvedTheme>> =
        const { std::cell::Cell::new(None) };
}

/// The active theme.
pub(crate) fn current() -> &'static ResolvedTheme {
    #[cfg(test)]
    if let Some(theme) = TEST_THEME.with(std::cell::Cell::get) {
        return theme;
    }
    let active = CURRENT.load(Ordering::Acquire);
    if active.is_null() {
        default_theme()
    } else {
        // SAFETY: `CURRENT` only ever holds pointers from `Box::leak` in
        // `intern`, which are never freed.
        unsafe { &*active }
    }
}

/// The active theme's generation, which caches of styled output compare
/// with the one they were drawn with.
pub(crate) fn generation() -> u64 {
    current().generation
}

/// The active theme's settings; one left unset keeps its built-in default.
pub(crate) fn settings() -> ThemeSettings {
    current().settings
}

/// The active theme's syntax colours: its syntax theme and the syntax faces
/// it sets.
pub(crate) fn syntax_colours() -> SyntaxColours {
    let table = current();
    SyntaxColours {
        theme: table.settings.syntax_theme,
        faces: SyntaxFaces(&table.syntax),
    }
}

/// The table for `styles`, `settings` and the syntax faces' layers
/// `syntax`: an earlier one with the same content, or a new one with the
/// next generation.
fn intern(
    styles: Vec<FaceStyle>,
    settings: ThemeSettings,
    syntax: Vec<(FaceId, FaceAttributes)>,
) -> &'static ResolvedTheme {
    default_theme();
    let mut tables = TABLES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(table) = tables.iter().find(|table| {
        *table.styles == *styles && table.settings == settings && *table.syntax == *syntax
    }) {
        return table;
    }
    let generation = tables.len() as u64;
    let table: &'static ResolvedTheme = Box::leak(Box::new(
        ResolvedTheme::build(styles, settings, generation).with_syntax(syntax),
    ));
    tables.push(table);
    table
}

/// A sparse set of face attributes: `None` leaves the layer below.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct FaceAttributes {
    /// `Some(None)` is the terminal's default colour.
    pub fg: Option<Option<[u8; 3]>>,
    pub bg: Option<Option<[u8; 3]>>,
    /// The attribute bits this layer decides...
    pub attrs_mask: u16,
    /// ...and their values.
    pub attrs: u16,
}

impl FaceAttributes {
    /// These attributes over `below`: each one set here wins.
    fn over(self, below: Self) -> Self {
        Self {
            fg: self.fg.or(below.fg),
            bg: self.bg.or(below.bg),
            attrs_mask: self.attrs_mask | below.attrs_mask,
            attrs: (below.attrs & !self.attrs_mask) | (self.attrs & self.attrs_mask),
        }
    }

    fn apply(self, style: &mut FaceStyle) {
        if let Some(fg) = self.fg {
            style.fg = fg;
        }
        if let Some(bg) = self.bg {
            style.bg = bg;
        }
        style.attrs = (style.attrs & !self.attrs_mask) | (self.attrs & self.attrs_mask);
    }
}

/// A sparse theme: attributes for some faces, and some settings.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Theme {
    pub name: String,
    pub faces: Vec<(FaceId, FaceAttributes)>,
    pub settings: ThemeSettings,
}

/// A theme's display settings besides its faces, each a key beside the
/// faces in the theme's table (see [`SETTINGS`]). In a theme they are
/// sparse, `None` leaving the layer below; composited
/// ([`composite_settings`]) each comes from the topmost theme that sets
/// it, and `None` is the built-in default.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ThemeSettings {
    /// `syntax-theme`: the colours of source files and source blocks. The
    /// default leaves each highlighter its own built-in theme.
    pub syntax_theme: Option<SyntaxTheme>,
    /// `hide-emphasis-markers`, as Emacs's `org-hide-emphasis-markers`:
    /// whether the markers of emphasis and code spans (`*bold*`, `~code~`,
    /// a Markdown code span's backticks) are left out of the displayed
    /// text. The default hides them.
    pub hide_emphasis_markers: Option<bool>,
}

impl ThemeSettings {
    /// These settings over `below`: each one set here wins.
    fn over(self, below: Self) -> Self {
        Self {
            syntax_theme: self.syntax_theme.or(below.syntax_theme),
            hide_emphasis_markers: self.hide_emphasis_markers.or(below.hide_emphasis_markers),
        }
    }

    /// Whether emphasis and code markers are hidden: the setting, else the
    /// built-in default, hidden.
    pub(crate) fn hides_emphasis_markers(self) -> bool {
        self.hide_emphasis_markers.unwrap_or(true)
    }
}

/// Reads one setting's value into a theme's settings, or says why not.
type SettingParser =
    fn(&toml::Value, &mut SettingsLoader, &mut ThemeSettings) -> Result<(), String>;

/// Every theme setting: its key beside the faces, and its parser.
const SETTINGS: &[(&str, SettingParser)] = &[
    ("syntax-theme", parse_syntax_theme),
    ("hide-emphasis-markers", parse_hide_emphasis_markers),
];

fn parse_hide_emphasis_markers(
    value: &toml::Value,
    _: &mut SettingsLoader,
    settings: &mut ThemeSettings,
) -> Result<(), String> {
    settings.hide_emphasis_markers = Some(value.as_bool().ok_or("expected true or false")?);
    Ok(())
}

fn parse_syntax_theme(
    value: &toml::Value,
    loader: &mut SettingsLoader,
    settings: &mut ThemeSettings,
) -> Result<(), String> {
    let name = value
        .as_str()
        .ok_or("expected a bat theme name such as \"Nord\"")?;
    settings.syntax_theme = Some(loader.syntax_theme(name)?);
    Ok(())
}

/// A syntax theme, as a faces file names it with `syntax-theme`: one of
/// bat's themes, loaded once and kept for the process, so the handle is a
/// pointer that compares by identity and a highlighter can hold the theme
/// on any thread.
#[derive(Clone, Copy)]
pub(crate) struct SyntaxTheme(&'static LoadedSyntaxTheme);

struct LoadedSyntaxTheme {
    name: String,
    /// Loaded on first use, which [`activate`] makes: a theme the faces
    /// file names but the stack never shows costs only its name check.
    theme: OnceLock<syntect::highlighting::Theme>,
}

/// bat's themes drawn from the terminal's palette: bat marks their colours
/// with alpha 0 (and the default colour with 1), and the viewer draws exact
/// colours only. Known by name, so reading a faces file loads no theme
/// (`bats_palette_themes_are_the_ones_named` keeps the list true).
const PALETTE_THEMES: &[&str] = &["ansi", "base16", "base16-256"];

impl SyntaxTheme {
    /// Its name, as the faces file spells it.
    pub(crate) fn name(self) -> &'static str {
        &self.0.name
    }

    /// Whether [`Self::theme`] has loaded its colours.
    pub(crate) fn is_loaded(self) -> bool {
        self.0.theme.get().is_some()
    }

    /// Its colours, loaded from bat's theme set the first time.
    pub(crate) fn theme(self) -> &'static syntect::highlighting::Theme {
        self.0.theme.get_or_init(|| {
            bat::assets::HighlightingAssets::from_binary()
                .get_theme(&self.0.name)
                .clone()
        })
    }
}

impl PartialEq for SyntaxTheme {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for SyntaxTheme {}

impl std::fmt::Debug for SyntaxTheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SyntaxTheme({:?})", self.name())
    }
}

/// The syntax faces a theme sets (`syntax-keyword`, `syntax-string` and the
/// rest), each a source syntax capture's face. Unlike other faces they have
/// no complete default: a capture takes its colour from the syntax theme,
/// and its face's attributes, where a theme sets them, go over that. Only
/// the sparse attributes themes set are kept, so the colourer can tell a
/// face no theme sets. Points into an interned table, so it is `'static`
/// and `Copy`; equal when the attributes are.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SyntaxFaces(&'static [(FaceId, FaceAttributes)]);

impl SyntaxFaces {
    /// What the active themes set of syntax face `face`, if anything.
    pub(crate) fn get(self, face: FaceId) -> Option<FaceAttributes> {
        self.0
            .binary_search_by_key(&face.0, |(set, _)| set.0)
            .ok()
            .map(|at| self.0[at].1)
    }
}

/// What colours source syntax: the syntax theme (`None` is the
/// highlighter's built-in one) and the syntax faces over it. A change of
/// either restyles a source's rows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SyntaxColours {
    pub theme: Option<SyntaxTheme>,
    pub faces: SyntaxFaces,
}

impl SyntaxColours {
    /// Only the syntax theme, for a colourer that has no syntax faces.
    pub(crate) fn without_faces(self) -> Self {
        Self {
            theme: self.theme,
            faces: SyntaxFaces::default(),
        }
    }
}

/// Every syntax theme named so far, by name, so each loads once.
static SYNTAX_THEMES: Mutex<Vec<&'static LoadedSyntaxTheme>> = Mutex::new(Vec::new());

/// What theme settings load while one faces file is read. bat's theme set
/// loads for the list of its names on the first syntax theme the process
/// has not seen, and only then: a faces file that names none costs
/// nothing.
#[derive(Default)]
struct SettingsLoader {
    bat: Option<bat::assets::HighlightingAssets>,
}

impl SettingsLoader {
    /// bat's theme `name`, or why not.
    fn syntax_theme(&mut self, name: &str) -> Result<SyntaxTheme, String> {
        let mut loaded = SYNTAX_THEMES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(theme) = loaded.iter().find(|theme| theme.name.eq(name)) {
            return Ok(SyntaxTheme(theme));
        }
        let bat = self
            .bat
            .get_or_insert_with(bat::assets::HighlightingAssets::from_binary);
        if !bat.themes().any(|known| known == name) {
            return Err(format!(
                "no bat syntax theme named {name:?} (bat has {})",
                bat.themes().collect::<Vec<_>>().join(", ")
            ));
        }
        if PALETTE_THEMES.contains(&name) {
            return Err(format!(
                "{name:?} uses the terminal's palette, which the viewer does not draw; \
                 choose a theme with exact colours"
            ));
        }
        let theme: &'static LoadedSyntaxTheme = Box::leak(Box::new(LoadedSyntaxTheme {
            name: name.to_owned(),
            theme: OnceLock::new(),
        }));
        loaded.push(theme);
        Ok(SyntaxTheme(theme))
    }
}

/// Attributes that change nothing, for an inheriting face with no own default.
const SAME: FaceAttributes = FaceAttributes {
    fg: None,
    bg: None,
    attrs_mask: 0,
    attrs: 0,
};

/// Faces that inherit, as Emacs's `:inherit` does: the parent's composited
/// style, then the face's own default attributes, then what each theme sets
/// for the face itself. A parent comes before any face inheriting from it.
/// Each face's entry in `DEFAULTS` is what this yields in the default theme
/// (a test keeps the two in step).
const INHERITS: &[(FaceId, FaceId, FaceAttributes)] = &[
    (
        DIRECTORY_ENTRY_DIRECTORY,
        LINK,
        FaceAttributes {
            attrs_mask: Face::UNDERLINE,
            ..SAME
        },
    ),
    (DIRECTORY_ENTRY_ORG, MODELINE_ICON_ORG, SAME),
    // The mode-line Markdown, Python and TypeScript blues sit next to the
    // directory blue, so their entries default to distinct colours.
    (
        DIRECTORY_ENTRY_MARKDOWN,
        MODELINE_ICON_MARKDOWN,
        FaceAttributes {
            fg: Some(Some([110, 200, 150])),
            ..SAME
        },
    ),
    (DIRECTORY_ENTRY_RUST, MODELINE_ICON_RUST, SAME),
    (
        DIRECTORY_ENTRY_PYTHON,
        MODELINE_ICON_PYTHON,
        FaceAttributes {
            fg: Some(Some([160, 200, 110])),
            ..SAME
        },
    ),
    (DIRECTORY_ENTRY_JAVASCRIPT, MODELINE_ICON_JAVASCRIPT, SAME),
    (
        DIRECTORY_ENTRY_TYPESCRIPT,
        MODELINE_ICON_TYPESCRIPT,
        FaceAttributes {
            fg: Some(Some([220, 120, 130])),
            ..SAME
        },
    ),
    (DIRECTORY_ENTRY_JSON, MODELINE_ICON_JSON, SAME),
    (DIRECTORY_ENTRY_TOML, MODELINE_ICON_TOML, SAME),
    (DIRECTORY_ENTRY_ELISP, MODELINE_ICON_ELISP, SAME),
    (DIRECTORY_ENTRY_OTHER, MODELINE_ICON_OTHER, SAME),
    // A listing has a match on most rows, so its matches only shade the
    // name: no foreground and no bold, which a match patch then leaves to
    // the name's own face. The grey keeps a WCAG contrast of 3 or more with
    // every `directory-entry-*` colour.
    (
        DIRECTORY_SEARCH_MATCH,
        SEARCH_MATCH,
        FaceAttributes {
            fg: Some(None),
            bg: Some(Some([60, 60, 60])),
            attrs_mask: Face::BOLD,
            attrs: 0,
        },
    ),
];

/// The default theme with `overlays` applied in order, later ones winning;
/// unspecified attributes fall through to the layer below, and inheriting
/// faces resolve from their parents (see [`INHERITS`]).
pub(crate) fn composite(overlays: &[&Theme]) -> Vec<FaceStyle> {
    let mut styles: Vec<FaceStyle> = DEFAULTS.iter().map(|(_, style, _)| *style).collect();
    for theme in overlays {
        for (face, attributes) in &theme.faces {
            attributes.apply(&mut styles[face.0 as usize]);
        }
    }
    for &(child, parent, own) in INHERITS {
        let mut style = styles[parent.0 as usize];
        own.apply(&mut style);
        for theme in overlays {
            for (face, attributes) in &theme.faces {
                if *face == child {
                    attributes.apply(&mut style);
                }
            }
        }
        styles[child.0 as usize] = style;
    }
    styles
}

/// The sparse attributes of every syntax face `overlays` set, composited in
/// order, later ones winning, by face.
fn composite_syntax(overlays: &[&Theme]) -> Vec<(FaceId, FaceAttributes)> {
    let mut layers: Vec<(FaceId, FaceAttributes)> = Vec::new();
    for theme in overlays {
        for (face, attributes) in &theme.faces {
            if !face.is_syntax() {
                continue;
            }
            match layers.iter_mut().find(|(set, _)| set == face) {
                Some((_, below)) => *below = attributes.over(*below),
                None => layers.push((*face, *attributes)),
            }
        }
    }
    layers.sort_unstable_by_key(|(face, _)| face.0);
    layers
}

/// The settings of `overlays` composited in order, later ones winning;
/// one no overlay sets keeps its default.
fn composite_settings(overlays: &[&Theme]) -> ThemeSettings {
    overlays
        .iter()
        .fold(ThemeSettings::default(), |below, theme| {
            theme.settings.over(below)
        })
}

/// Makes the default theme with `overlays` the active theme and returns
/// its generation. Off the frame path: a user action or start-up.
pub(crate) fn activate(overlays: &[&Theme]) -> u64 {
    let settings = composite_settings(overlays);
    // The syntax theme loads now, off the frame path, not in a highlighter.
    if let Some(syntax_theme) = settings.syntax_theme {
        syntax_theme.theme();
    }
    let table = intern(composite(overlays), settings, composite_syntax(overlays));
    #[cfg(not(test))]
    CURRENT.store(std::ptr::from_ref(table).cast_mut(), Ordering::Release);
    #[cfg(test)]
    TEST_THEME.with(|theme| theme.set(Some(table)));
    table.generation
}

/// Makes the default theme with emphasis markers shown active on this test
/// thread, as the user's `show-markers` overlay does; returns its generation.
#[cfg(test)]
pub(crate) fn show_emphasis_markers() -> u64 {
    activate(&[&Theme {
        name: "show-markers".to_owned(),
        settings: ThemeSettings {
            hide_emphasis_markers: Some(false),
            ..ThemeSettings::default()
        },
        ..Theme::default()
    }])
}

/// Makes the default theme with `auto-dim-other-buffers` set to `bg` active
/// on this test thread, which turns inactive-window dimming on.
#[cfg(test)]
pub(crate) fn activate_auto_dim(bg: &str) -> u64 {
    let text = format!("[themes.dim]\nauto-dim-other-buffers = {{ bg = \"{bg}\" }}\n");
    let (file, problems) = parse_faces_file(&text);
    assert!(problems.is_empty(), "{problems:?}");
    activate(&[&file.themes["dim"]])
}

/// A faces file: named sparse themes, the stack of them active at
/// start-up, and the user's own faces, always on top.
#[derive(Debug, Default)]
pub(crate) struct FacesFile {
    /// By name.
    pub themes: std::collections::BTreeMap<String, Theme>,
    pub active: Vec<String>,
    pub faces: Theme,
}

/// The active themes by name: a base theme (`None` is the built-in
/// default) and overlays above it, lowest first. `M-x load-theme` replaces
/// the base and keeps the overlays; `enable-theme` and `disable-theme` add
/// and remove overlays. The faces file's own `[faces]` always sit on top.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ThemeStack {
    pub base: Option<String>,
    pub overlays: Vec<String>,
}

impl ThemeStack {
    /// This stack on another base; an overlay of the same theme leaves.
    pub(crate) fn with_base(&self, base: Option<&str>) -> Self {
        Self {
            base: base.map(str::to_owned),
            overlays: self
                .overlays
                .iter()
                .filter(|overlay| Some(overlay.as_str()) != base)
                .cloned()
                .collect(),
        }
    }

    /// This stack with `name` on top of its overlays.
    pub(crate) fn enabled(&self, name: &str) -> Self {
        let mut stack = self.disabled(name);
        stack.overlays.push(name.to_owned());
        stack
    }

    /// This stack without the overlay `name`.
    pub(crate) fn disabled(&self, name: &str) -> Self {
        Self {
            base: self.base.clone(),
            overlays: self
                .overlays
                .iter()
                .filter(|overlay| *overlay != name)
                .cloned()
                .collect(),
        }
    }

    /// Whether `name` is the base or one of the overlays.
    pub(crate) fn contains(&self, name: &str) -> bool {
        self.base.as_deref() == Some(name) || self.overlays.iter().any(|overlay| overlay == name)
    }

    /// The layers to composite: the base, the overlays in order, then the
    /// file's own faces. Names the file does not define are skipped.
    fn layers<'a>(&self, file: &'a FacesFile) -> Vec<&'a Theme> {
        self.base
            .iter()
            .chain(&self.overlays)
            .filter_map(|name| file.themes.get(name))
            .chain(std::iter::once(&file.faces))
            .collect()
    }

    /// The stack as the state file stores it.
    fn to_toml(&self) -> String {
        let mut table = toml::Table::new();
        if let Some(base) = &self.base {
            table.insert("base".to_owned(), toml::Value::String(base.clone()));
        }
        table.insert(
            "overlays".to_owned(),
            toml::Value::Array(
                self.overlays
                    .iter()
                    .map(|name| toml::Value::String(name.clone()))
                    .collect(),
            ),
        );
        format!("{STATE_HEADER}{table}")
    }
}

/// The comment at the top of the state file.
const STATE_HEADER: &str = "\
# The themes org-view last chose with M-x load-theme, enable-theme and
# disable-theme. It replaces `active` in the faces file beside it; delete
# this file to start from `active` again. org-view rewrites it.
";

/// Parses a state file against the faces file's themes. A name the faces
/// file no longer defines is dropped and reported.
pub(crate) fn parse_state(text: &str, file: &FacesFile) -> (ThemeStack, Vec<String>) {
    let mut stack = ThemeStack::default();
    let mut problems = Vec::new();
    let table = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => {
            problems.push(format!("not valid TOML: {}", error.message()));
            return (stack, problems);
        }
    };
    let known = |name: &toml::Value, field: &str, problems: &mut Vec<String>| match name.as_str() {
        Some(name) if file.themes.contains_key(name) => Some(name.to_owned()),
        Some(name) => {
            problems.push(format!("{field}: no theme named {name}"));
            None
        }
        None => {
            problems.push(format!("{field}: {name} is not a theme name"));
            None
        }
    };
    for (key, value) in &table {
        match (key.as_str(), value) {
            ("base", name) => stack.base = known(name, "base", &mut problems),
            ("overlays", toml::Value::Array(names)) => {
                for name in names {
                    if let Some(name) = known(name, "overlays", &mut problems) {
                        stack = stack.enabled(&name);
                    }
                }
            }
            _ => problems.push(format!("{key}: unknown key (expected base or overlays)")),
        }
    }
    (stack.with_base(stack.base.clone().as_deref()), problems)
}

/// Where the chosen stack persists: beside the faces file, named after it
/// (`faces.toml` keeps `faces.state.toml`). A separate file, so the
/// user's faces file (its comments and layout, or a read-only link to it)
/// is never rewritten, and theme names stay with the file defining them.
pub(crate) fn state_path(faces: &Path) -> PathBuf {
    let stem = faces
        .file_stem()
        .map_or_else(|| "faces".into(), |stem| stem.to_string_lossy());
    faces.with_file_name(format!("{stem}.state.toml"))
}

/// Writes `stack` to the state file at `path`, through a temporary file
/// renamed into place.
pub(crate) fn write_state(path: &Path, stack: &ThemeStack) -> std::io::Result<()> {
    let temporary = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&temporary, stack.to_toml())?;
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

#[cfg(not(test))]
static STACK: Mutex<ThemeStack> = Mutex::new(ThemeStack {
    base: None,
    overlays: Vec::new(),
});

#[cfg(test)]
thread_local! {
    /// Each test thread's own stack, as with `TEST_THEME`.
    static TEST_STACK: std::cell::RefCell<ThemeStack> =
        const { std::cell::RefCell::new(ThemeStack { base: None, overlays: Vec::new() }) };
}

/// The active stack.
pub(crate) fn stack() -> ThemeStack {
    #[cfg(not(test))]
    return STACK.lock().unwrap_or_else(PoisonError::into_inner).clone();
    #[cfg(test)]
    TEST_STACK.with(|stack| stack.borrow().clone())
}

/// Makes `stack` over `file` the active theme and returns its generation.
/// A stack activated before reuses its table: no work beyond the lookup.
pub(crate) fn activate_stack(file: &FacesFile, stack: &ThemeStack) -> u64 {
    #[cfg(not(test))]
    {
        *STACK.lock().unwrap_or_else(PoisonError::into_inner) = stack.clone();
    }
    #[cfg(test)]
    TEST_STACK.with(|current| *current.borrow_mut() = stack.clone());
    activate(&stack.layers(file))
}

/// Keeps `stack` for the next start, in the state file beside the faces
/// file. Returns where, or why not.
pub(crate) fn save_stack(stack: &ThemeStack) -> Result<PathBuf, String> {
    let path = LOADED_FROM
        .get()
        .map(|faces| state_path(faces))
        .ok_or("no faces file to keep the themes beside")?;
    write_state(&path, stack).map_err(|error| {
        format!(
            "could not write {}: {error}",
            crate::paths::display_home_path(&path)
        )
    })?;
    Ok(path)
}

/// Parses a faces file. Each problem is one line naming the face and
/// field; the rest of the file still applies.
pub(crate) fn parse_faces_file(text: &str) -> (FacesFile, Vec<String>) {
    let mut file = FacesFile::default();
    let mut problems = Vec::new();
    let table = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(error) => {
            problems.push(format!("not valid TOML: {}", error.message()));
            return (file, problems);
        }
    };
    let mut loader = SettingsLoader::default();
    for (key, value) in &table {
        match (key.as_str(), value) {
            ("active", toml::Value::Array(names)) => {
                for name in names {
                    match name.as_str() {
                        Some(name) => file.active.push(name.to_owned()),
                        None => problems.push(format!("active: {name} is not a theme name")),
                    }
                }
            }
            ("faces", toml::Value::Table(faces)) => {
                file.faces = parse_theme("faces", faces, &mut loader, &mut problems);
            }
            ("themes", toml::Value::Table(themes)) => {
                for (name, theme) in themes {
                    match theme {
                        toml::Value::Table(faces) => {
                            let theme = parse_theme(name, faces, &mut loader, &mut problems);
                            file.themes.insert(name.clone(), theme);
                        }
                        _ => problems.push(format!("themes.{name}: not a table of faces")),
                    }
                }
            }
            _ => problems.push(format!(
                "{key}: unknown key (expected active, [faces] or [themes.NAME])"
            )),
        }
    }
    file.active.retain(|name| {
        let known = file.themes.contains_key(name);
        if !known {
            problems.push(format!("active: no theme named {name}"));
        }
        known
    });
    (file, problems)
}

fn parse_theme(
    name: &str,
    faces: &toml::Table,
    loader: &mut SettingsLoader,
    problems: &mut Vec<String>,
) -> Theme {
    let mut theme = Theme {
        name: name.to_owned(),
        ..Theme::default()
    };
    for (face_name, value) in faces {
        if let Some((_, parse)) = SETTINGS.iter().find(|(key, _)| key == face_name) {
            if let Err(problem) = parse(value, loader, &mut theme.settings) {
                problems.push(format!("{name}: {face_name}: {problem}"));
            }
            continue;
        }
        let Some(face) = FaceId::named(face_name) else {
            problems.push(format!("{name}: unknown face {face_name}"));
            continue;
        };
        let toml::Value::Table(fields) = value else {
            problems.push(format!(
                "{name}: {face_name}: expected a table such as {{ fg = \"#51afef\", bold = true }}"
            ));
            continue;
        };
        let mut attributes = FaceAttributes::default();
        for (field, value) in fields {
            let at = || format!("{name}: {face_name}.{field}");
            match field.as_str() {
                "fg" | "bg" => match value.as_str().map(parse_colour) {
                    Some(Some(colour)) => {
                        if field == "fg" {
                            attributes.fg = Some(colour);
                        } else {
                            attributes.bg = Some(colour);
                        }
                    }
                    _ => problems.push(format!(
                        "{}: bad colour {value} (use \"#rrggbb\", \"#rgb\" or \"default\")",
                        at()
                    )),
                },
                _ => match ATTRIBUTES
                    .iter()
                    .find(|(attribute, _, _)| attribute == field)
                {
                    Some((_, bit, _)) => match value.as_bool() {
                        Some(on) => {
                            attributes.attrs_mask |= bit;
                            if on {
                                attributes.attrs |= bit;
                            }
                        }
                        None => problems.push(format!("{}: expected true or false", at())),
                    },
                    None => problems.push(format!(
                        "{}: unknown attribute (expected fg, bg, {})",
                        at(),
                        ATTRIBUTES
                            .iter()
                            .map(|(attribute, _, _)| *attribute)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                },
            }
        }
        theme.faces.push((face, attributes));
    }
    theme
}

/// `"#rrggbb"`, `"#rgb"`, or `"default"` for the terminal's own colour.
fn parse_colour(text: &str) -> Option<Option<[u8; 3]>> {
    if text == "default" {
        return Some(None);
    }
    let hex = text.strip_prefix('#')?;
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |index: usize, len: usize| {
        let value = u8::from_str_radix(&hex[index * len..(index + 1) * len], 16).ok()?;
        Some(if len == 1 { value * 17 } else { value })
    };
    let len = match hex.len() {
        6 => 2,
        3 => 1,
        _ => return None,
    };
    Some(Some([channel(0, len)?, channel(1, len)?, channel(2, len)?]))
}

/// Where the faces file is: `$OV_FACES`, else `faces.toml` in
/// `$XDG_CONFIG_HOME/org-view` or `~/.config/org-view`.
pub(crate) fn faces_file_path() -> Option<(PathBuf, bool)> {
    super::bootstrap::startup_paths().faces_file.clone()
}

/// The faces file read at start-up, for choosing themes later.
static LOADED: OnceLock<FacesFile> = OnceLock::new();
/// Where it was read from, which places the state file.
static LOADED_FROM: OnceLock<PathBuf> = OnceLock::new();
/// Problems found while loading, until the viewer shows them.
static PROBLEMS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Reads the user's faces file, if there is one, and activates its
/// start-up stack. Runs once, before the first frame; problems wait for
/// [`take_problems`]. A missing file at the default place is no problem;
/// a missing `$OV_FACES` file is.
pub(crate) fn load_user_faces() {
    let Some((path, explicit)) = faces_file_path() else {
        return;
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if !explicit && error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            report(&path, vec![format!("could not read: {error}")]);
            return;
        }
    };
    let (file, problems) = parse_faces_file(&text);
    report(&path, problems);
    let file = LOADED.get_or_init(|| file);
    let _ = LOADED_FROM.set(path.clone());
    // The stack chosen last time, else the file's `active` over the
    // built-in default.
    let state = state_path(&path);
    let stack = match std::fs::read_to_string(&state) {
        Ok(text) => {
            let (stack, problems) = parse_state(&text, file);
            report(&state, problems);
            stack
        }
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                report(&state, vec![format!("could not read: {error}")]);
            }
            ThemeStack {
                base: None,
                overlays: file.active.clone(),
            }
        }
    };
    activate_stack(file, &stack);
}

fn report(path: &Path, problems: Vec<String>) {
    let shown = crate::paths::display_home_path(path);
    PROBLEMS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(
            problems
                .into_iter()
                .map(|problem| format!("{shown}: {problem}")),
        );
}

/// The faces file read at start-up, or an empty one: the themes the theme
/// picker offers besides the built-in default.
pub(crate) fn faces_file() -> &'static FacesFile {
    static EMPTY: FacesFile = FacesFile {
        themes: std::collections::BTreeMap::new(),
        active: Vec::new(),
        faces: Theme {
            name: String::new(),
            faces: Vec::new(),
            settings: ThemeSettings {
                syntax_theme: None,
                hide_emphasis_markers: None,
            },
        },
    };
    LOADED.get().unwrap_or(&EMPTY)
}

/// Takes the faces file's problems, each once.
pub(crate) fn take_problems() -> Vec<String> {
    std::mem::take(&mut *PROBLEMS.lock().unwrap_or_else(PoisonError::into_inner))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_blends_light_dark_and_indexed_backgrounds() {
        for base in [[240, 240, 240], [12, 19, 27]] {
            assert_eq!(damage_background(Some(base), None, false, 0.0), base);
            let red = damage_background(Some(base), None, false, 1.0);
            assert!(red[0] > red[1] && red[0] > red[2]);
            assert!(red.iter().zip(base).all(|(a, b)| a.abs_diff(b) < 45));
            let green = damage_background(Some(base), None, true, 1.0);
            assert!(green[1] > green[0] && green[1] > green[2]);
        }
        assert_eq!(damage_background(None, Some(16), false, 0.0), [0, 0, 0]);
        assert_eq!(
            damage_background(None, Some(231), false, 0.0),
            [255, 255, 255]
        );
        assert_eq!(damage_background(None, Some(196), false, 0.0), [255, 0, 0]);
        assert_eq!(
            damage_background(None, Some(255), false, 0.0),
            [238, 238, 238]
        );
    }

    #[test]
    fn directory_prompt_has_independent_name_and_shared_minibuffer_defaults() {
        assert_ne!(DIRECTORY_SEARCH_PROMPT.name(), SEARCH_PROMPT.name());
        assert_eq!(
            DIRECTORY_SEARCH_PROMPT.default_style(),
            SEARCH_PROMPT.default_style()
        );
    }

    fn theme(name: &str, faces: &[(FaceId, FaceAttributes)]) -> Theme {
        Theme {
            name: name.to_owned(),
            faces: faces.to_vec(),
            settings: ThemeSettings::default(),
        }
    }

    #[test]
    fn default_sgr_strings_are_the_renderers_historic_literals() {
        let theme = default_theme();
        let ansi = |face: FaceId| theme.specs[face.0 as usize].ansi;
        assert_eq!(ansi(ORG_LEVEL_1), "\x1b[1;38;2;81;175;239m");
        assert_eq!(ansi(ORG_LEVEL_2), "\x1b[38;2;197;123;219m");
        assert_eq!(ansi(LINK), "\x1b[1;4;38;2;81;175;239m");
        assert_eq!(theme.link_continuation, "\x1b[4;1;38;2;81;175;239m");
        assert_eq!(ansi(BOLD), "\x1b[1m");
        assert_eq!(ansi(DOCUMENT_HEADER_FILE), "\x1b[2m");
        assert_eq!(ansi(ORG_BLOCK), "\x1b[48;2;26;29;36m");
        assert_eq!(
            ansi(SEARCH_MATCH),
            "\x1b[1;38;2;223;223;223;48;2;56;122;167m"
        );
    }

    #[test]
    fn names_are_unique_kebab_case_and_documented() {
        let mut seen = std::collections::HashSet::new();
        for face in FaceId::all() {
            let name = face.name();
            assert!(seen.insert(name), "{name} twice");
            assert!(
                name.bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
                "{name}"
            );
            assert!(!face.doc().trim().is_empty(), "{name}");
            assert_eq!(FaceId::named(name), Some(face));
        }
        assert_eq!(level(0), ORG_LEVEL_1);
        assert_eq!(level(3), ORG_LEVEL_3);
        assert_eq!(level(12), ORG_LEVEL_8);
    }

    #[test]
    fn later_overlays_win_and_unspecified_attributes_fall_through() {
        let blue = FaceAttributes {
            fg: Some(Some([0, 0, 255])),
            attrs_mask: Face::ITALIC,
            attrs: Face::ITALIC,
            ..FaceAttributes::default()
        };
        let red_not_bold = FaceAttributes {
            fg: Some(Some([255, 0, 0])),
            attrs_mask: Face::BOLD,
            ..FaceAttributes::default()
        };
        let under = theme("under", &[(ORG_LEVEL_1, blue), (ORG_TAG, blue)]);
        let over = theme("over", &[(ORG_LEVEL_1, red_not_bold)]);
        let styles = composite(&[&under, &over]);
        // The top overlay's foreground and bold; the lower one's italic.
        assert_eq!(
            styles[ORG_LEVEL_1.0 as usize],
            FaceStyle {
                fg: Some([255, 0, 0]),
                bg: None,
                attrs: Face::ITALIC,
            }
        );
        // Only the lower overlay names this face: its fg, the default's rest.
        assert_eq!(
            styles[ORG_TAG.0 as usize],
            FaceStyle {
                fg: Some([0, 0, 255]),
                bg: None,
                attrs: Face::ITALIC,
            }
        );
        // No overlay names this one: the default.
        assert_eq!(styles[LINK.0 as usize], LINK.default_style());
        // A default background cleared by an overlay.
        let clear = theme(
            "clear",
            &[(
                ORG_BLOCK,
                FaceAttributes {
                    bg: Some(None),
                    ..FaceAttributes::default()
                },
            )],
        );
        assert_eq!(composite(&[&clear])[ORG_BLOCK.0 as usize].bg, None);
    }

    #[test]
    fn tables_are_interned_by_content_with_their_own_generation() {
        let a = theme(
            "a",
            &[(
                ORG_LEVEL_7,
                FaceAttributes {
                    fg: Some(Some([1, 2, 3])),
                    ..FaceAttributes::default()
                },
            )],
        );
        let first = intern(composite(&[&a]), ThemeSettings::default(), Vec::new());
        let again = intern(composite(&[&a]), ThemeSettings::default(), Vec::new());
        assert!(std::ptr::eq(first, again));
        assert_ne!(first.generation, 0);
        // An empty overlay is the default theme itself.
        assert_eq!(
            intern(
                composite(&[&Theme::default()]),
                ThemeSettings::default(),
                Vec::new()
            )
            .generation,
            0
        );
        // The overlay's colour over the face's own weight.
        let overlaid = FaceStyle {
            fg: Some([1, 2, 3]),
            ..ORG_LEVEL_7.default_style()
        };
        assert_eq!(first.specs[ORG_LEVEL_7.0 as usize].ansi, overlaid.sgr());
    }

    #[test]
    fn a_link_continuation_always_differs_from_the_link() {
        for style in [
            LINK.default_style(),
            fg(1, 2, 3),
            fg(1, 2, 3).bold(),
            attrs(Face::UNDERLINE),
            fg(1, 2, 3).bg(4, 5, 6),
        ] {
            let continuation = link_continuation_sgr(style.sgr_groups());
            assert_ne!(continuation, style.sgr());
            assert!(continuation.starts_with("\x1b["), "{continuation:?}");
        }
    }

    #[test]
    fn a_link_face_that_sets_nothing_still_marks_links() {
        let none = FaceAttributes {
            fg: Some(None),
            attrs_mask: Face::BOLD | Face::UNDERLINE,
            ..FaceAttributes::default()
        };
        let styles = composite(&[&theme("plain", &[(LINK, none)])]);
        let table = ResolvedTheme::build(styles, ThemeSettings::default(), 99);
        assert_eq!(table.specs[LINK.0 as usize].ansi, "\x1b[24m");
        assert_eq!(table.link_continuation, "\x1b[24;24m");
    }

    #[test]
    fn faces_file_overrides_and_reports_each_problem_once() {
        let text = r##"
active = ["pastel", "missing"]

[faces]
link = { fg = "#7aa2f7", underline = true }
org-levl-1 = { fg = "#fff" }
org-tag = { fg = "blue", sparkle = true, bold = "yes" }

[themes.pastel]
org-level-1 = { fg = "#abc", bold = false }
org-level-8 = { bg = "default", italic = true }
"##;
        let (file, problems) = parse_faces_file(text);
        assert_eq!(file.active, ["pastel"]);
        let stack = ThemeStack {
            base: None,
            overlays: file.active.clone(),
        }
        .layers(&file);
        assert_eq!(stack.len(), 2);
        let styles = composite(&stack);
        assert_eq!(
            styles[ORG_LEVEL_1.0 as usize],
            FaceStyle {
                fg: Some([0xaa, 0xbb, 0xcc]),
                bg: None,
                attrs: 0,
            }
        );
        assert_eq!(
            styles[ORG_LEVEL_8.0 as usize].attrs,
            ORG_LEVEL_8.default_style().attrs | Face::ITALIC
        );
        assert_eq!(
            styles[LINK.0 as usize],
            FaceStyle {
                fg: Some([0x7a, 0xa2, 0xf7]),
                bg: None,
                attrs: LINK.default_style().attrs | Face::UNDERLINE,
            }
        );
        // The bad fields are skipped; the face keeps its default.
        assert_eq!(styles[ORG_TAG.0 as usize], ORG_TAG.default_style());
        let joined = problems.join("\n");
        assert_eq!(problems.len(), 5, "{joined}");
        for expected in [
            "active: no theme named missing",
            "faces: unknown face org-levl-1",
            "faces: org-tag.fg: bad colour \"blue\"",
            "faces: org-tag.sparkle: unknown attribute",
            "faces: org-tag.bold: expected true or false",
        ] {
            assert!(joined.contains(expected), "{expected} in {joined}");
        }
        let (_, problems) = parse_faces_file("org-level-1 = ");
        assert!(problems[0].starts_with("not valid TOML"), "{problems:?}");
        let (_, problems) = parse_faces_file("org-level-1 = { fg = \"#fff\" }");
        assert!(problems[0].contains("unknown key"), "{problems:?}");
    }

    #[test]
    fn the_topmost_theme_that_sets_a_syntax_theme_wins() {
        let text = r##"
[themes.cool]
syntax-theme = "Nord"
org-level-1 = { fg = "#88c0d0" }

[themes.warm]
syntax-theme = "gruvbox-dark"

[themes.faces-only]
org-tag = { fg = "#123456" }
"##;
        let (file, problems) = parse_faces_file(text);
        assert!(problems.is_empty(), "{problems:?}");
        let syntax_of = |base: Option<&str>, overlays: &[&str]| {
            let stack = ThemeStack {
                base: base.map(str::to_owned),
                overlays: overlays.iter().map(|name| (*name).to_owned()).collect(),
            };
            activate_stack(&file, &stack);
            settings().syntax_theme.map(SyntaxTheme::name)
        };
        assert_eq!(syntax_of(None, &[]), None, "the default keeps bat's own");
        assert_eq!(syntax_of(Some("cool"), &[]), Some("Nord"));
        let cool = generation();
        // An overlay without a syntax theme leaves the base's.
        assert_eq!(syntax_of(Some("cool"), &["faces-only"]), Some("Nord"));
        // The topmost that names one wins.
        assert_eq!(syntax_of(Some("cool"), &["warm"]), Some("gruvbox-dark"));
        assert_eq!(syntax_of(Some("warm"), &["cool"]), Some("Nord"));
        // Same faces, another syntax theme: its own table and generation.
        let (warm_base, _) = parse_faces_file(
            &text.replace("syntax-theme = \"Nord\"", "syntax-theme = \"gruvbox-dark\""),
        );
        activate_stack(&warm_base, &ThemeStack::default().with_base(Some("cool")));
        assert_ne!(generation(), cool);
        assert_eq!(
            settings().syntax_theme.map(SyntaxTheme::name),
            Some("gruvbox-dark")
        );
        // A theme loads once: both files share the one Nord.
        assert_eq!(
            file.themes["cool"].settings.syntax_theme,
            parse_faces_file(text).0.themes["cool"]
                .settings
                .syntax_theme
        );
    }

    /// The palette themes are rejected by name; loading every bat theme
    /// shows the names are exactly the themes with palette colours.
    #[test]
    fn bats_palette_themes_are_the_ones_named() {
        let bat = bat::assets::HighlightingAssets::from_binary();
        let palette = |colour: Option<syntect::highlighting::Color>| {
            colour.is_some_and(|colour| colour.a == 0)
        };
        let found: Vec<&str> = bat
            .themes()
            .filter(|name| {
                let theme = bat.get_theme(name);
                palette(theme.settings.foreground)
                    || theme.scopes.iter().any(|item| {
                        palette(item.style.foreground) || palette(item.style.background)
                    })
            })
            .collect();
        assert_eq!(found, PALETTE_THEMES);
    }

    #[test]
    fn a_bad_syntax_theme_is_reported_and_leaves_the_layer_below() {
        let text = r##"
[themes.typo]
syntax-theme = "Nordd"
org-level-1 = { fg = "#88c0d0" }

[themes.palette]
syntax-theme = "ansi"

[themes.number]
syntax-theme = 3
"##;
        let (file, problems) = parse_faces_file(text);
        let joined = problems.join("\n");
        assert_eq!(problems.len(), 3, "{joined}");
        for expected in [
            "typo: syntax-theme: no bat syntax theme named \"Nordd\" (bat has ",
            "palette: syntax-theme: \"ansi\" uses the terminal's palette",
            "number: syntax-theme: expected a bat theme name",
        ] {
            assert!(joined.contains(expected), "{expected} in {joined}");
        }
        // The list names the themes there are.
        assert!(joined.contains("Nord, "), "{joined}");
        // The rest of the theme still applies.
        let typo = &file.themes["typo"];
        assert_eq!(typo.settings.syntax_theme, None);
        assert_eq!(typo.faces.len(), 1);
    }

    #[test]
    fn colours_parse_as_hex_or_default() {
        assert_eq!(parse_colour("#51afef"), Some(Some([0x51, 0xaf, 0xef])));
        assert_eq!(parse_colour("#fff"), Some(Some([255, 255, 255])));
        assert_eq!(parse_colour("default"), Some(None));
        for bad in ["51afef", "#51afe", "#ggg", "red", "#+1+2+3", ""] {
            assert_eq!(parse_colour(bad), None, "{bad}");
        }
    }

    /// Every colour is a face: production code outside this table names no
    /// truecolour, 256-colour or basic SGR colour and no RGB triple.
    #[test]
    fn only_the_face_table_names_colours() {
        let colour = regex::Regex::new(concat!(
            r"[34]8;[25];\d",
            r"|\\x1b\[(?:\d+;)*(?:3[0-7]|4[0-7]|9[0-7]|10[0-7])m",
            r"|\[\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}\s*\]",
        ))
        .unwrap();
        let sources = crate::test_fixtures::SOURCES;
        assert!(sources.len() > 10, "found {}", sources.len());
        let skipped = [
            // The table itself.
            "src/tui/faces.rs",
            // bat's syntax colours, which faces do not set.
            "src/tui/source_view/typed_syntax.rs",
        ];
        let mut found = Vec::new();
        for (path, text) in sources {
            if skipped.contains(path)
                || crate::test_fixtures::TEST_ONLY_SOURCES.contains(path)
                || crate::test_fixtures::is_tui_test_suite(path, sources)
            {
                continue;
            }
            let production = crate::test_fixtures::production_part(text);
            for (index, line) in production.lines().enumerate() {
                if colour.is_match(line) {
                    found.push(format!("{path}:{}: {}", index + 1, line.trim()));
                }
            }
        }
        assert!(
            found.is_empty(),
            "colours outside src/tui/faces.rs; add a face instead:\n{}",
            found.join("\n")
        );
    }

    /// Every quarter millisecond from the budget to a 30fps frame.
    fn slow_slots() -> impl Iterator<Item = u64> {
        (8000..=33_000).step_by(250)
    }

    #[test]
    fn latency_gradient_blends_between_its_points() {
        activate(&[]);
        let theme = current();
        let colour = |face: FaceId| theme.specs[face.0 as usize].fg.unwrap();
        // The points keep their own named faces.
        for (us, face) in STATS_TABLE_SLOW.points {
            assert_eq!(stats_table_duration(u64::from(*us)), *face);
        }
        // Below the budget the green ramp is unchanged; at and above a
        // frame, the last point.
        assert_eq!(stats_table_duration(0), STATS_TABLE_FAST_00);
        assert_eq!(stats_table_duration(7999), STATS_TABLE_FAST_15);
        assert_eq!(stats_table_duration(1_000_000), STATS_TABLE_OVER_FRAME);
        assert_ne!(stats_table_duration(32_999), STATS_TABLE_OVER_FRAME);
        // A step's face holds until the next step.
        assert_eq!(stats_table_duration(16_600), stats_table_duration(16_500));
        let mut previous: Option<[u8; 3]> = None;
        for pair in STATS_TABLE_SLOW.points.windows(2) {
            let [(from, below), (to, above)] = [pair[0], pair[1]];
            let (start, end) = (to_oklab(colour(below)), to_oklab(colour(above)));
            let mut last = start;
            for us in (from..=to).step_by(250) {
                let face = stats_table_duration(u64::from(us));
                assert!(STATS_TABLE_SLOW.contains(face) && is_stats_table_duration(face));
                let rgb = colour(face);
                if us != from {
                    assert_ne!(Some(rgb), previous, "{us} µs repeats the colour before");
                }
                previous = Some(rgb);
                // Each Oklab channel moves monotonically from the point
                // below to the one above, never past either (rounding to
                // sRGB allows a hair of slack).
                let here = to_oklab(rgb);
                for channel in 0..3 {
                    let rising = end[channel] >= start[channel];
                    let (low, high) = if rising {
                        (start[channel], end[channel])
                    } else {
                        (end[channel], start[channel])
                    };
                    let value = here[channel];
                    assert!(value > low - 2e-3 && value < high + 2e-3, "{us} µs");
                    let moved = value - last[channel];
                    assert!(if rising { moved > -2e-3 } else { moved < 2e-3 }, "{us} µs");
                }
                last = here;
            }
        }
        let distinct: std::collections::HashSet<_> =
            slow_slots().map(stats_table_duration).collect();
        assert_eq!(distinct.len(), slow_slots().count());
    }

    #[test]
    fn a_theme_moves_the_latency_blend_with_its_point() {
        activate(&[]);
        let fg = |us: u64| stats_table_duration(us).fg.unwrap();
        let before: Vec<_> = slow_slots().map(fg).collect();
        let (file, problems) =
            parse_faces_file("[faces]\nstats-table-slow-17ms = { fg = \"#ff00ff\" }\n");
        assert!(problems.is_empty(), "{problems:?}");
        activate_stack(&file, &ThemeStack::default());
        let after: Vec<_> = slow_slots().map(fg).collect();
        assert_eq!(fg(17_000), [255, 0, 255]);
        for ((us, before), after) in slow_slots().zip(before).zip(after) {
            // The blend changes on both sides of the point; the curve's
            // slopes reach one point further each way, and no further.
            if us > 16_000 && us < 25_000 {
                assert_ne!(before, after, "{us} µs");
            } else if us <= 14_000 || us >= 33_000 {
                assert_eq!(before, after, "{us} µs");
            }
        }
        activate(&[]);
    }

    #[test]
    fn latency_faces_resolve_without_allocating() {
        activate(&[]);
        let (sum, allocations) = crate::alloc_count::count_allocations(|| {
            (0..40_000u64)
                .step_by(7)
                .map(|us| {
                    let face = stats_table_duration(std::hint::black_box(us));
                    u64::from(face.fg.map_or(0, |[r, g, b]| r ^ g ^ b)) + face.ansi.len() as u64
                })
                .sum::<u64>()
        });
        assert!(sum > 0);
        assert_eq!(allocations, 0);
    }

    #[test]
    fn inheriting_faces_declare_their_resolved_defaults() {
        let resolved = composite(&[]);
        for &(child, _, _) in INHERITS {
            assert_eq!(
                child.default_style(),
                resolved[child.0 as usize],
                "{}",
                child.name()
            );
        }
        let directory = resolved[DIRECTORY_ENTRY_DIRECTORY.0 as usize];
        assert_eq!(directory.attrs & Face::UNDERLINE, 0);
        assert_ne!(directory.attrs & Face::BOLD, 0);
    }

    #[test]
    fn a_theme_restyles_listing_faces_through_their_parent_or_alone() {
        let red = FaceAttributes {
            fg: Some(Some([200, 30, 30])),
            ..SAME
        };
        let green = FaceAttributes {
            fg: Some(Some([30, 200, 30])),
            ..SAME
        };
        // A parent's colour reaches an entry that keeps the parent's colour.
        let parent = Theme {
            name: "parent".to_owned(),
            faces: vec![(MODELINE_ICON_RUST, red)],
            settings: ThemeSettings::default(),
        };
        let styles = composite(&[&parent]);
        assert_eq!(
            styles[DIRECTORY_ENTRY_RUST.0 as usize].fg,
            Some([200, 30, 30])
        );
        // The listing face alone changes only the listing.
        let child = Theme {
            name: "child".to_owned(),
            faces: vec![(DIRECTORY_ENTRY_RUST, green)],
            settings: ThemeSettings::default(),
        };
        let styles = composite(&[&parent, &child]);
        assert_eq!(
            styles[DIRECTORY_ENTRY_RUST.0 as usize].fg,
            Some([30, 200, 30])
        );
        assert_eq!(
            styles[MODELINE_ICON_RUST.0 as usize].fg,
            Some([200, 30, 30])
        );
    }

    #[test]
    fn directory_matches_shade_names_and_follow_lazy_highlight() {
        let underline = FaceAttributes {
            attrs_mask: Face::UNDERLINE,
            attrs: Face::UNDERLINE,
            ..SAME
        };
        let theme = Theme {
            name: "underlined matches".to_owned(),
            faces: vec![(SEARCH_MATCH, underline)],
            settings: ThemeSettings::default(),
        };
        for styles in [composite(&[]), composite(&[&theme])] {
            let face = styles[DIRECTORY_SEARCH_MATCH.0 as usize];
            assert_eq!((face.fg, face.bg), (None, Some([60, 60, 60])));
            assert_eq!(face.attrs & Face::BOLD, 0);
        }
        // The parent's other attributes reach the directory face.
        let styles = composite(&[&theme]);
        assert_ne!(
            styles[DIRECTORY_SEARCH_MATCH.0 as usize].attrs & Face::UNDERLINE,
            0
        );
        // Contrast with every listing colour, as WCAG computes it.
        let luminance = |[r, g, b]: [u8; 3]| {
            let channel = |c: u8| {
                let c = f64::from(c) / 255.0;
                if c <= 0.03928 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
        };
        let shade = luminance([60, 60, 60]);
        for face in [
            DIRECTORY_ENTRY_DIRECTORY,
            DIRECTORY_ENTRY_ORG,
            DIRECTORY_ENTRY_MARKDOWN,
            DIRECTORY_ENTRY_RUST,
            DIRECTORY_ENTRY_PYTHON,
            DIRECTORY_ENTRY_JAVASCRIPT,
            DIRECTORY_ENTRY_TYPESCRIPT,
            DIRECTORY_ENTRY_JSON,
            DIRECTORY_ENTRY_TOML,
            DIRECTORY_ENTRY_ELISP,
            DIRECTORY_ENTRY_OTHER,
        ] {
            let ratio = (luminance(styles[face.0 as usize].fg.unwrap()) + 0.05) / (shade + 0.05);
            assert!(ratio >= 3.0, "{} contrast {ratio:.2}", face.name());
        }
    }

    #[test]
    fn listing_entries_stand_apart_from_directories() {
        let resolved = composite(&[]);
        let [r, g, b] = resolved[DIRECTORY_ENTRY_DIRECTORY.0 as usize].fg.unwrap();
        for face in [
            DIRECTORY_ENTRY_MARKDOWN,
            DIRECTORY_ENTRY_PYTHON,
            DIRECTORY_ENTRY_TYPESCRIPT,
        ] {
            let [fr, fg, fb] = resolved[face.0 as usize].fg.unwrap();
            let distance = (i32::from(fr) - i32::from(r)).abs()
                + (i32::from(fg) - i32::from(g)).abs()
                + (i32::from(fb) - i32::from(b)).abs();
            assert!(
                distance >= 90,
                "{} is {distance} from directories",
                face.name()
            );
        }
        let icon = crate::mode::listing_icon(std::path::Path::new("README.md"), false);
        assert_eq!(icon.face, DIRECTORY_ENTRY_MARKDOWN);
        let directory = crate::mode::listing_icon(std::path::Path::new("src"), true);
        assert_eq!(directory.face, DIRECTORY_ENTRY_DIRECTORY);
    }

    #[test]
    fn the_readme_lists_every_face() {
        let (_, readme) = crate::test_fixtures::fixture!("README.md");
        let readme = std::str::from_utf8(readme).unwrap();
        for face in FaceId::all() {
            let (name, doc) = (face.name(), face.doc());
            let row = readme
                .lines()
                .find(|line| line.starts_with(&format!("| `{name}` ")))
                .unwrap_or_else(|| panic!("README has no row for face {name}"));
            assert!(
                row.contains(doc),
                "README row for {name} should say {doc:?}: {row}"
            );
        }
    }
}
