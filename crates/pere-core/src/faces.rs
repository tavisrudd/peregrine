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
//! The core faces are the constants here. Each mode package declares its
//! own faces besides ([`package_faces!`]: its modes' icon and directory
//! listing faces), and a mode descriptor names one with a [`FaceRef`]. When
//! a theme is composed with a catalog's packages ([`FaceLayout::of`]), the
//! layout places each package's faces after the core faces in package
//! order, so a package face is its package's base plus its index, and a
//! faces file names it like any other face. Before that the default theme
//! has the core faces alone.
//!
//! A [`Gradient`] is a family of named faces at points along a scale (the
//! statistics table's latencies). Resolving a theme also generates unnamed
//! faces blended between its points from that theme's colours, with ids
//! after the named faces, so a position on the scale is a face too.
//!
//! [`resolve`] composites a stack into a table and [`install`] makes it
//! active. Each distinct table carries its own generation, and every cache
//! holding styled output records the generation it was drawn with
//! ([`generation`]), so a swap redraws the visible buffer and interface on
//! the next frame. Tables are leaked and interned by content: a table stays
//! valid for the rest of the process, so styled strings keep `'static`
//! lifetimes, and switching back to an earlier stack reuses its table and
//! generation, which keeps the leak bounded by the number of distinct
//! stacks.
//!
//! Besides faces, a theme carries display settings ([`ThemeSettings`]):
//! `syntax-theme`, the colours of source files and source blocks, and
//! `hide-emphasis-markers`, whether Org and Markdown emphasis and code
//! markers show (a layout setting: it changes widths, so the views that
//! restyle for a new generation render and wrap again). Settings are sparse
//! like faces and composite through the same stack: the topmost theme that
//! sets one decides, and with none it keeps its built-in default. They are
//! part of the resolved table, so a change of settings is a new generation
//! like any change of faces. A [`SyntaxTheme`] is a name the viewer loads
//! colours for; the table holds the handle, and the colours ride on it as
//! the viewer's payload ([`SyntaxTheme::colours`]).
//!
//! The viewer reads faces files, keeps the theme stack and loads syntax
//! themes (`tui::theme` in the application).

use std::any::Any;
use std::ops::Deref;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use pere_render::Face;

/// A face's resolved channels and the SGR sequence that selects it in
/// styled text. `None` is the terminal's default colour.
pub struct FaceSpec {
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
pub struct FaceId(u16);

impl FaceId {
    /// Its index in a resolved table's faces.
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// This face in the active theme.
    pub fn get(self) -> &'static FaceSpec {
        current().face(self)
    }

    /// Its name in the active theme's layout.
    #[cfg(any(test, feature = "test-support"))]
    pub fn name(self) -> &'static str {
        current().layout.name(self)
    }

    /// Whether this is a source syntax face (see [`SyntaxFaces`]); every
    /// one is a core face.
    fn is_syntax(self) -> bool {
        DEFAULTS
            .get(self.0 as usize)
            .is_some_and(|(name, _, _)| name.starts_with("syntax-"))
    }

    /// Every named face of the active theme's layout, in table order.
    #[cfg(any(test, feature = "test-support"))]
    pub fn all() -> impl Iterator<Item = Self> {
        (0..current().layout.named).map(Self)
    }

    /// What the face is for, as the README lists it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn doc(self) -> &'static str {
        current().layout.doc(self).trim()
    }

    /// The built-in default of this core face.
    #[cfg(any(test, feature = "test-support"))]
    pub fn default_style(self) -> FaceStyle {
        DEFAULTS[self.0 as usize].1
    }
}

/// The default of a face a mode package declares: a style of its own, or
/// the composited style of the face it inherits with its own attributes
/// over it (see [`INHERITS`] for the core faces' inheritance).
#[derive(Clone, Copy)]
pub enum FaceDefault {
    Style(FaceStyle),
    Inherit(Parent, FaceAttributes),
}

/// The face a package face inherits from: a core face, or an earlier face
/// of the same package by its index there.
#[derive(Clone, Copy)]
pub enum Parent {
    Core(FaceId),
    Local(u16),
}

/// One face a mode package declares.
pub struct FaceDef {
    pub name: &'static str,
    pub default: FaceDefault,
    /// What the face is for, which the README's face table repeats; only
    /// the test that keeps the two in step reads it.
    pub doc: &'static str,
}

/// The faces one mode package declares, in its order ([`package_faces!`]
/// writes them). Always a static, so its address identifies the package's
/// faces in a [`FaceLayout`].
pub struct PackageFaces(pub &'static [FaceDef]);

/// The face table of a package that declares no faces.
pub static NO_FACES: PackageFaces = PackageFaces(&[]);

/// A face as a mode descriptor names it: a core face, or a package's face
/// by its package's table and its index there. The active theme's layout
/// places each package's faces ([`FaceLayout`]), so [`Self::id`] is that
/// package's base plus the index: no name lookup and no allocation.
/// Dereferencing reads the active table, as for a [`FaceId`].
#[derive(Clone, Copy)]
pub enum FaceRef {
    Core(FaceId),
    Package(&'static PackageFaces, u16),
}

impl FaceRef {
    /// This face's identity in the active theme.
    pub fn id(self) -> FaceId {
        match self {
            Self::Core(face) => face,
            Self::Package(faces, index) => current().layout.package_face(faces, index),
        }
    }
}

impl PartialEq for FaceRef {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Core(a), Self::Core(b)) => a == b,
            (Self::Package(a, i), Self::Package(b, j)) => std::ptr::eq(*a, *b) && i == j,
            _ => false,
        }
    }
}

impl Eq for FaceRef {}

impl std::fmt::Debug for FaceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Core(face) => write!(f, "FaceRef::Core({face:?})"),
            Self::Package(faces, index) => {
                let name = faces.0.get(usize::from(*index)).map(|face| face.name);
                write!(f, "FaceRef::Package({name:?})")
            }
        }
    }
}

/// Formats as the face's SGR sequence in the active theme.
impl std::fmt::Display for FaceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.ansi)
    }
}

impl Deref for FaceRef {
    type Target = FaceSpec;

    fn deref(&self) -> &FaceSpec {
        match *self {
            Self::Core(face) => face.get(),
            Self::Package(faces, index) => {
                let theme = current();
                theme.face(theme.layout.package_face(faces, index))
            }
        }
    }
}

/// What a [`package_faces!`] block's defaults are written with.
pub mod package_face_defaults {
    pub use super::{FaceAttributes, FaceDefault, FaceStyle, Parent, SAME, fg};
    pub use pere_render::Face;

    /// A face with a style of its own.
    pub const fn own(style: FaceStyle) -> FaceDefault {
        FaceDefault::Style(style)
    }

    /// A face inheriting core face `parent`, with `own` over it.
    pub const fn inherits_core(parent: super::FaceId, own: FaceAttributes) -> FaceDefault {
        FaceDefault::Inherit(Parent::Core(parent), own)
    }

    /// Attributes that set only the foreground.
    pub const fn fg_only(r: u8, g: u8, b: u8) -> FaceAttributes {
        FaceAttributes {
            fg: Some(Some([r, g, b])),
            ..SAME
        }
    }
}

/// Declares one mode package's faces as a module: its table `FACES` for
/// the package's `faces` field, and a [`FaceRef`] constant per face for its
/// mode descriptors, all with the visibility written before the module's
/// name (`pub(crate) org_faces;`, or `pub` for a mode crate whose faces
/// other crates name). Inside, a default is `own(style)`,
/// `inherits(Index::EARLIER, attributes)` for an earlier face of the same
/// package, or `inherits_core(faces::FACE, attributes)`; the documentation
/// is the face's, which the README's face table repeats.
#[macro_export]
macro_rules! package_faces {
    ($(#[doc = $mdoc:literal])+ $vis:vis $module:ident;
     $($(#[doc = $doc:literal])+ $id:ident $name:literal = $default:expr;)*) => {
        $(#[doc = $mdoc])+
        $vis mod $module {
            // A package's defaults use some of the helpers, not all.
            #[allow(unused_imports)]
            use $crate::faces::package_face_defaults::*;

            // The variants only number the faces, named as their constants,
            // and are constructed only as an inheriting face's parent.
            #[allow(non_camel_case_types, clippy::upper_case_acronyms, dead_code)]
            #[derive(Clone, Copy)]
            #[repr(u16)]
            enum Index {
                $($id),*
            }

            /// A face inheriting the package's earlier face `parent`, with
            /// `own` over it.
            #[allow(dead_code)] // A package may have no inheriting face.
            const fn inherits(parent: Index, own: FaceAttributes) -> FaceDefault {
                FaceDefault::Inherit(Parent::Local(parent as u16), own)
            }

            /// Every face of the package, in its order.
            $vis static FACES: $crate::faces::PackageFaces =
                $crate::faces::PackageFaces(&[$(
                    $crate::faces::FaceDef {
                        name: $name,
                        default: $default,
                        doc: concat!($($doc),+),
                    }
                ),*]);

            $(
                $(#[doc = $doc])+
                $vis const $id: $crate::faces::FaceRef =
                    $crate::faces::FaceRef::Package(&FACES, Index::$id as u16);
            )*
        }
    };
}
pub use package_faces;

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
pub struct FaceStyle {
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub attrs: u16,
}

impl FaceStyle {
    pub const fn plain() -> Self {
        Self {
            fg: None,
            bg: None,
            attrs: 0,
        }
    }
    pub const fn fg(self, r: u8, g: u8, b: u8) -> Self {
        Self {
            fg: Some([r, g, b]),
            ..self
        }
    }
    pub const fn bg(self, r: u8, g: u8, b: u8) -> Self {
        Self {
            bg: Some([r, g, b]),
            ..self
        }
    }
    pub const fn with(self, attr: u16) -> Self {
        Self {
            attrs: self.attrs | attr,
            ..self
        }
    }
    pub const fn bold(self) -> Self {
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
pub const ATTRIBUTES: &[(&str, u16, &str)] = &[
    ("bold", Face::BOLD, "1"),
    ("dim", Face::DIM, "2"),
    ("italic", Face::ITALIC, "3"),
    ("underline", Face::UNDERLINE, "4"),
    ("inverse-video", Face::REVERSE, "7"),
    ("strike-through", Face::STRIKE, "9"),
    ("overline", Face::OVERLINE, "53"),
];

pub const fn fg(r: u8, g: u8, b: u8) -> FaceStyle {
    FaceStyle::plain().fg(r, g, b)
}
pub const fn bg(r: u8, g: u8, b: u8) -> FaceStyle {
    FaceStyle::plain().bg(r, g, b)
}
pub const fn attrs(attrs: u16) -> FaceStyle {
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
            pub const $id: FaceId = FaceId(Index::$id as u16);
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
    ORG_LEVEL_1 "org-level-1" = fg(175, 215, 255).bold();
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
    /// The active region in the selected contents window.
    REGION "region" = bg(66, 54, 92);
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
    // Each mode's icon and directory-mode entry faces belong to its mode
    // package (`PackageFaces`).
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
pub const STATS_TABLE_SLOW: Gradient = Gradient {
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
    offset: 0,
};

/// Every gradient, its generated faces laid out after the named ones in
/// this order (each `offset` follows the one before).
const GRADIENTS: &[&Gradient] = &[&STATS_TABLE_SLOW];

/// How many faces the gradients generate.
const GENERATED: u16 = {
    let mut total = 0;
    let mut index = 0;
    while index < GRADIENTS.len() {
        assert!(
            GRADIENTS[index].offset as usize == total,
            "gradient ids overlap"
        );
        total += GRADIENTS[index].len();
        index += 1;
    }
    total as u16
};

const _: () = assert!(STATS_TABLE_SLOW.is_valid());

/// The face of a latency of `us` microseconds in the statistics table: the
/// green ramp below the frame budget, the blended gradient from it up.
pub fn stats_table_duration(us: u64) -> FaceId {
    if let Some(face) = STATS_TABLE_SLOW.face(us) {
        return face;
    }
    let index = STATS_TABLE_FAST.partition_point(|(floor, _)| *floor <= us);
    STATS_TABLE_FAST[index.saturating_sub(1)].1
}

/// Whether `face` is one [`stats_table_duration`] gives.
#[cfg(any(test, feature = "test-support"))]
pub fn is_stats_table_duration(face: FaceId) -> bool {
    STATS_TABLE_FAST.iter().any(|(_, fast)| *fast == face) || STATS_TABLE_SLOW.contains(face)
}

/// A gradient face family: named faces at points along a scale, such as
/// latencies in microseconds, and unnamed faces between them. When a theme
/// resolves, it generates one face per `step` from the first point to the
/// last, its colour on a smooth curve through the points' colours in Oklab
/// ([`OklabCurve`]), so a theme that sets a point's colour moves the blend
/// around it. The
/// generated faces have [`FaceId`]s of their own after the named ones (the
/// core faces, then each package's: [`FaceLayout`]), so a position maps to a
/// face by arithmetic and drawing stays a table lookup.
pub struct Gradient {
    /// Positions, ascending, each a multiple of `step` from the first.
    points: &'static [(u32, FaceId)],
    step: u32,
    /// The index of the generated face at the first point among the
    /// generated faces, which follow the layout's named faces.
    offset: u16,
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
    pub fn face(&self, position: u64) -> Option<FaceId> {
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
                .map_or_else(
                    || FaceId(current().layout.named + self.offset + slot as u16),
                    |(_, face)| *face,
                ),
        )
    }

    /// Whether `face` is one of this gradient's, named or generated.
    #[cfg(any(test, feature = "test-support"))]
    pub fn contains(&self, face: FaceId) -> bool {
        self.points.iter().any(|(_, point)| *point == face) || {
            let first = current().layout.named + self.offset;
            (first..first + self.len() as u16).contains(&face.0)
        }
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
pub fn level(level: usize) -> FaceId {
    LEVELS[level.clamp(1, LEVELS.len()) - 1]
}

/// Blend a diagnostic tint into a cell's resolved background. Indexed colors
/// use the conventional xterm palette; an unknown terminal default uses the
/// configurable damage-rest face. Light themes can set that underlay too.
pub fn damage_background(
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

/// Where each face of a theme sits in its flat table: the core faces
/// ([`DEFAULTS`]) first, then each mode package's faces in the catalog's
/// package order, then the gradients' generated faces, then one plain face
/// for a package face whose package the layout lacks. The active resolved
/// theme owns it, so every theme composed for one catalog shares it and a
/// [`FaceId`] stays valid across theme changes.
#[derive(Clone)]
pub struct FaceLayout {
    /// Each package's faces and the [`FaceId`] index of its first.
    packages: Box<[(&'static PackageFaces, u16)]>,
    /// How many named faces: the core's and every package's.
    named: u16,
}

impl FaceLayout {
    /// The layout of the core faces and `packages`' faces, in that order.
    pub fn of(packages: impl IntoIterator<Item = &'static PackageFaces>) -> Self {
        let mut next = DEFAULTS.len();
        let packages = packages
            .into_iter()
            .map(|faces| {
                let base = next;
                next += faces.0.len();
                (faces, base as u16)
            })
            .collect();
        assert!(
            next + usize::from(GENERATED) < usize::from(u16::MAX),
            "too many faces"
        );
        Self {
            packages,
            named: next as u16,
        }
    }

    /// The layout a theme has before one is composed with a catalog: the
    /// core faces alone.
    fn initial() -> Self {
        Self::of([])
    }

    /// Package face `index` of `faces`: its package's base plus the index,
    /// or the plain face when the layout lacks the package.
    pub fn package_face(&self, faces: &'static PackageFaces, index: u16) -> FaceId {
        self.packages
            .iter()
            .find(|(placed, _)| std::ptr::eq(*placed, faces))
            .filter(|_| usize::from(index) < faces.0.len())
            .map_or(self.absent(), |(_, base)| FaceId(base + index))
    }

    /// The plain face that stands for a package face of a package the
    /// layout lacks: after the generated faces.
    pub fn absent(&self) -> FaceId {
        FaceId(self.named + GENERATED)
    }

    /// The package face at `face`, if it is one.
    #[cfg(any(test, feature = "test-support"))]
    fn package_def(&self, face: FaceId) -> Option<&'static FaceDef> {
        self.packages
            .iter()
            .rev()
            .find(|(_, base)| *base <= face.0)
            .and_then(|(faces, base)| faces.0.get(usize::from(face.0 - base)))
    }

    /// The face called `name`.
    pub fn named(&self, name: &str) -> Option<FaceId> {
        DEFAULTS
            .iter()
            .map(|(face, _, _)| *face)
            .chain(
                self.packages
                    .iter()
                    .flat_map(|(faces, _)| faces.0.iter().map(|face| face.name)),
            )
            .position(|face| face == name)
            .map(|index| FaceId(index as u16))
    }

    /// How many named faces: the core's and every package's.
    #[cfg(any(test, feature = "test-support"))]
    pub fn named_count(&self) -> u16 {
        self.named
    }

    /// The name of named face `face`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn name(&self, face: FaceId) -> &'static str {
        DEFAULTS.get(face.0 as usize).map_or_else(
            || self.package_def(face).expect("a named face").name,
            |(name, _, _)| name,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    fn doc(&self, face: FaceId) -> &'static str {
        DEFAULTS.get(face.0 as usize).map_or_else(
            || self.package_def(face).expect("a named face").doc,
            |(_, _, doc)| doc,
        )
    }

    /// The package faces' defaults, after the core faces'.
    fn package_styles(&self) -> impl Iterator<Item = FaceStyle> + '_ {
        self.packages.iter().flat_map(|(faces, _)| {
            faces.0.iter().map(|face| match face.default {
                FaceDefault::Style(style) => style,
                FaceDefault::Inherit(..) => FaceStyle::plain(),
            })
        })
    }

    /// Each inheriting package face, its parent and its own attributes, in
    /// layout order, so a parent resolves before its children.
    pub fn package_inherits(&self) -> impl Iterator<Item = (FaceId, FaceId, FaceAttributes)> + '_ {
        self.packages.iter().flat_map(|(faces, base)| {
            faces
                .0
                .iter()
                .enumerate()
                .filter_map(move |(index, face)| match face.default {
                    FaceDefault::Style(_) => None,
                    FaceDefault::Inherit(parent, own) => {
                        let parent = match parent {
                            Parent::Core(parent) => parent,
                            Parent::Local(parent) => {
                                assert!(
                                    usize::from(parent) < index,
                                    "{} inherits a later face",
                                    face.name
                                );
                                FaceId(base + parent)
                            }
                        };
                        Some((FaceId(base + index as u16), parent, own))
                    }
                })
        })
    }

    /// Whether `other` places the same packages at the same places.
    fn same(&self, other: &Self) -> bool {
        self.packages.len() == other.packages.len()
            && self
                .packages
                .iter()
                .zip(&other.packages)
                .all(|((a, _), (b, _))| std::ptr::eq(*a, *b))
    }
}

/// A composited, flat theme: every face resolved, with its SGR string.
pub struct ResolvedTheme {
    generation: u64,
    layout: FaceLayout,
    styles: Box<[FaceStyle]>,
    settings: ThemeSettings,
    specs: Box<[FaceSpec]>,
    link_continuation: &'static str,
    /// The composited sparse attributes of each syntax face a theme sets,
    /// by face (see [`SyntaxFaces`]).
    syntax: Box<[(FaceId, FaceAttributes)]>,
}

impl ResolvedTheme {
    /// Resolve a face in this captured table.
    pub fn face(&self, face: FaceId) -> &FaceSpec {
        &self.specs[face.0 as usize]
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Where each face sits in this table.
    pub fn layout(&self) -> &FaceLayout {
        &self.layout
    }

    pub fn settings(&self) -> ThemeSettings {
        self.settings
    }

    pub fn link_continuation(&self) -> &'static str {
        self.link_continuation
    }

    fn build(
        layout: FaceLayout,
        styles: Vec<FaceStyle>,
        settings: ThemeSettings,
        generation: u64,
    ) -> Self {
        let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        // The named faces, then each gradient's generated ones at its ids,
        // then the plain face a missing package's faces resolve to.
        assert_eq!(
            styles.len(),
            usize::from(layout.named),
            "faces off the layout"
        );
        let mut all = styles.clone();
        for gradient in GRADIENTS {
            all.extend(gradient.generate(&styles));
        }
        all.push(FaceStyle::plain());
        debug_assert_eq!(all.len(), usize::from(layout.absent().0) + 1);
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
            layout,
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
#[cfg(any(test, feature = "test-support"))]
pub fn link_continuation() -> &'static str {
    current().link_continuation()
}

static DEFAULT_THEME: OnceLock<&'static ResolvedTheme> = OnceLock::new();
/// The active table, or null for the default theme.
static CURRENT: AtomicPtr<ResolvedTheme> = AtomicPtr::new(std::ptr::null_mut());
/// Every table built so far, for reuse by content.
static TABLES: Mutex<Vec<&'static ResolvedTheme>> = Mutex::new(Vec::new());

fn default_theme() -> &'static ResolvedTheme {
    DEFAULT_THEME.get_or_init(|| {
        let layout = FaceLayout::initial();
        let styles = composite_in(&layout, &[]);
        let theme: &'static ResolvedTheme = Box::leak(Box::new(ResolvedTheme::build(
            layout,
            styles,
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

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Tests run in parallel threads of one process: a test's theme swap
    /// is its own thread's, so it cannot restyle another test's render.
    static TEST_THEME: std::cell::Cell<Option<&'static ResolvedTheme>> =
        const { std::cell::Cell::new(None) };
}

/// The active theme.
pub fn current() -> &'static ResolvedTheme {
    #[cfg(any(test, feature = "test-support"))]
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
pub fn generation() -> u64 {
    current().generation()
}

/// The active theme's settings; one left unset keeps its built-in default.
pub fn settings() -> ThemeSettings {
    current().settings()
}

/// The active theme's syntax colours: its syntax theme and the syntax faces
/// it sets.
pub fn syntax_colours() -> SyntaxColours {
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
    layout: &FaceLayout,
    styles: Vec<FaceStyle>,
    settings: ThemeSettings,
    syntax: Vec<(FaceId, FaceAttributes)>,
) -> &'static ResolvedTheme {
    default_theme();
    let mut tables = TABLES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(table) = tables.iter().find(|table| {
        table.layout.same(layout)
            && *table.styles == *styles
            && table.settings == settings
            && *table.syntax == *syntax
    }) {
        return table;
    }
    let generation = tables.len() as u64;
    let table: &'static ResolvedTheme = Box::leak(Box::new(
        ResolvedTheme::build(layout.clone(), styles, settings, generation).with_syntax(syntax),
    ));
    tables.push(table);
    table
}

/// A sparse set of face attributes: `None` leaves the layer below.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FaceAttributes {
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
pub struct Theme {
    pub name: String,
    pub faces: Vec<(FaceId, FaceAttributes)>,
    pub settings: ThemeSettings,
}

/// The syntax theme used when no theme layer selects one: bat's own
/// default dark theme.
pub const DEFAULT_SYNTAX_THEME: &str = "Monokai Extended";

/// A theme's display settings besides its faces, each a key beside the
/// faces in the theme's table (see [`SETTINGS`]). In a theme they are
/// sparse, `None` leaving the layer below; composited
/// ([`composite_settings`]) each comes from the topmost theme that sets
/// it, and `None` is the built-in default.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ThemeSettings {
    /// `syntax-theme`: the colours of source files and source blocks. The
    /// default is [`DEFAULT_SYNTAX_THEME`].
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
    pub fn hides_emphasis_markers(self) -> bool {
        self.hide_emphasis_markers.unwrap_or(true)
    }
}
/// A syntax theme, as a faces file names it with `syntax-theme`: one of
/// bat's themes. Each name is interned once for the process, so the handle
/// is a pointer that compares by identity and a highlighter can hold it on
/// any thread. Its colours are the viewer's payload: the viewer loads them
/// the first time it asks ([`Self::colours`]), and they stay with the handle.
#[derive(Clone, Copy)]
pub struct SyntaxTheme(&'static LoadedSyntaxTheme);

struct LoadedSyntaxTheme {
    name: String,
    /// Loaded on first use, which the viewer makes when it activates a
    /// stack: a theme the faces file names but the stack never shows costs
    /// only its name check.
    colours: OnceLock<Box<dyn Any + Send + Sync>>,
}

/// Every syntax theme named so far, by name, so each loads once.
static SYNTAX_THEMES: Mutex<Vec<&'static LoadedSyntaxTheme>> = Mutex::new(Vec::new());

impl SyntaxTheme {
    /// The theme already named `name`, if any.
    pub fn known(name: &str) -> Option<Self> {
        SYNTAX_THEMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|theme| theme.name.eq(name))
            .map(|theme| Self(theme))
    }

    /// The theme named `name`, interned on first use; the caller has
    /// checked that the name is one it can load.
    pub fn named(name: &str) -> Self {
        let mut loaded = SYNTAX_THEMES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(theme) = loaded.iter().find(|theme| theme.name.eq(name)) {
            return Self(theme);
        }
        let theme: &'static LoadedSyntaxTheme = Box::leak(Box::new(LoadedSyntaxTheme {
            name: name.to_owned(),
            colours: OnceLock::new(),
        }));
        loaded.push(theme);
        Self(theme)
    }

    /// Its name, as the faces file spells it.
    pub fn name(self) -> &'static str {
        &self.0.name
    }

    /// Whether [`Self::colours`] has loaded its colours.
    pub fn is_loaded(self) -> bool {
        self.0.colours.get().is_some()
    }

    /// Its colours: what `load` makes of its name the first time, kept for
    /// the process. Every caller loads the same type `T`.
    pub fn colours<T: Any + Send + Sync>(self, load: impl FnOnce(&str) -> T) -> &'static T {
        self.0
            .colours
            .get_or_init(|| Box::new(load(&self.0.name)))
            .downcast_ref()
            .expect("one colour type per syntax theme")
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
pub struct SyntaxFaces(&'static [(FaceId, FaceAttributes)]);

impl SyntaxFaces {
    /// What the active themes set of syntax face `face`, if anything.
    pub fn get(self, face: FaceId) -> Option<FaceAttributes> {
        self.0
            .binary_search_by_key(&face.0, |(set, _)| set.0)
            .ok()
            .map(|at| self.0[at].1)
    }
}

/// What colours source syntax: the syntax theme (`None` selects
/// [`DEFAULT_SYNTAX_THEME`]) and the syntax faces over it. A change of
/// either restyles a source's rows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SyntaxColours {
    pub theme: Option<SyntaxTheme>,
    pub faces: SyntaxFaces,
}

impl SyntaxColours {
    /// Only the syntax theme, for a colourer that has no syntax faces.
    pub fn without_faces(self) -> Self {
        Self {
            theme: self.theme,
            faces: SyntaxFaces::default(),
        }
    }
}
/// Attributes that change nothing, for an inheriting face with no own default.
pub const SAME: FaceAttributes = FaceAttributes {
    fg: None,
    bg: None,
    attrs_mask: 0,
    attrs: 0,
};

/// Core faces that inherit, as Emacs's `:inherit` does: the parent's
/// composited style, then the face's own default attributes, then what each
/// theme sets for the face itself. A parent comes before any face inheriting
/// from it. Each face's entry in `DEFAULTS` is what this yields in the
/// default theme (a test keeps the two in step). Package faces inherit the
/// same way through [`FaceDefault::Inherit`], after these.
const INHERITS: &[(FaceId, FaceId, FaceAttributes)] = &[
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

/// The default theme of the active layout with `overlays` applied (see
/// [`composite_in`]).
#[cfg(any(test, feature = "test-support"))]
pub fn composite(overlays: &[&Theme]) -> Vec<FaceStyle> {
    composite_in(&current().layout, overlays)
}

/// The default theme of `layout` with `overlays` applied in order, later
/// ones winning; unspecified attributes fall through to the layer below,
/// and inheriting faces resolve from their parents (see [`INHERITS`] and
/// [`FaceDefault::Inherit`]).
fn composite_in(layout: &FaceLayout, overlays: &[&Theme]) -> Vec<FaceStyle> {
    let mut styles: Vec<FaceStyle> = DEFAULTS
        .iter()
        .map(|(_, style, _)| *style)
        .chain(layout.package_styles())
        .collect();
    for theme in overlays {
        for (face, attributes) in &theme.faces {
            attributes.apply(&mut styles[face.0 as usize]);
        }
    }
    for (child, parent, own) in INHERITS.iter().copied().chain(layout.package_inherits()) {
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

/// Makes the default theme with `overlays` the active theme on this
/// thread, in the active theme's layout, and returns its generation, as a
/// test's theme swap.
#[cfg(any(test, feature = "test-support"))]
pub fn activate(overlays: &[&Theme]) -> u64 {
    let table = resolve(&current().layout, overlays);
    install_on_this_thread(table);
    table.generation
}

/// The default theme of `layout` with `overlays` applied, as an interned
/// table. Off the frame path: a user action or start-up.
pub fn resolve(layout: &FaceLayout, overlays: &[&Theme]) -> &'static ResolvedTheme {
    intern(
        layout,
        composite_in(layout, overlays),
        composite_settings(overlays),
        composite_syntax(overlays),
    )
}

/// Makes `table` the active theme of every thread.
pub fn install(table: &'static ResolvedTheme) {
    CURRENT.store(std::ptr::from_ref(table).cast_mut(), Ordering::Release);
}

/// Makes `table` the active theme of this thread only: tests run in
/// parallel threads of one process, so a test's theme swap cannot restyle
/// another test's render.
#[cfg(any(test, feature = "test-support"))]
pub fn install_on_this_thread(table: &'static ResolvedTheme) {
    TEST_THEME.with(|theme| theme.set(Some(table)));
}

/// Makes the default theme with emphasis markers shown active on this test
/// thread, as the user's `show-markers` overlay does; returns its generation.
#[cfg(any(test, feature = "test-support"))]
pub fn show_emphasis_markers() -> u64 {
    activate(&[&Theme {
        name: "show-markers".to_owned(),
        settings: ThemeSettings {
            hide_emphasis_markers: Some(false),
            ..ThemeSettings::default()
        },
        ..Theme::default()
    }])
}

#[cfg(test)]
mod tests;
