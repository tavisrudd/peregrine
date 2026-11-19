//! Major modes and the mode loader.
//!
//! Every buffer holds one major mode, a static [`MajorMode`] descriptor like
//! an Emacs mode symbol with its properties. Mode packages
//! ([`ModePackage`]) bring modes, minor modes ([`MinorMode`]), file type
//! rules and detection tables; a [`Catalog`] of packages is the loader (the
//! equivalent of `auto-mode-alist`), the only code that turns a path or
//! content into a mode. This module also holds the interfaces that need nothing above the
//! leaves: the element kinds a document's lines have, a bundled grammar's
//! descriptor, and the small capability traits whose answers are plain
//! values. A mode fills them with stateless implementations; the viewer
//! asks them. It names no mode, grammar or package.

mod catalog;
mod detection;
pub mod file_locals;
mod minor;
pub mod package;

pub use catalog::{Catalog, STDIN_NAME, UnknownMime};
pub use file_locals::PROBE_BYTES;
pub use minor::MinorMode;
pub use package::ModePackage;

use crate::capability::{Capability, Entry};
use crate::command_name::{KeyBinding, Name, NameDisplay};
use crate::faces::FaceRef;

/// The kind of element at a line of a document, as far as `org-cycle`
/// (`TAB`) asks Emacs's `org-element-at-point`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Element {
    /// A heading line.
    Heading,
    /// The first line of a plain list item.
    Item,
    /// The `#+begin_` line of a closed block (`#+begin_src` to
    /// `#+end_src`); its other lines are text, as `org-cycle` folds a
    /// block only from its first line.
    Block,
    /// The opening line of a drawer (`:PROPERTIES:`, `:LOGBOOK:`).
    Drawer,
    /// Anything else: paragraphs, tables, keywords, the rest of an item
    /// or a drawer.
    Text,
}

/// A tree-sitter grammar the host bundles, as a mode capability apart from
/// the mode's outline. An extension mode looks up a bundled grammar by name;
/// equality also requires the same `Language`. The `Language` answers the
/// grammar's own questions: node kind and field names by id and back (`node_kind_for_id`,
/// `node_kind_is_named`, `field_id_for_name`), and the grammar's version
/// (`metadata`) when its generated parser records one.
pub struct Grammar {
    /// The grammar's name, as its generated parser records it when it does.
    pub name: &'static str,
    language: fn() -> tree_sitter::Language,
}

impl Grammar {
    pub const fn new(name: &'static str, language: fn() -> tree_sitter::Language) -> Self {
        Self { name, language }
    }

    pub fn language(&self) -> tree_sitter::Language {
        (self.language)()
    }
}

impl PartialEq for Grammar {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.language() == other.language()
    }
}

impl Eq for Grammar {}

/// Presentation questions for a mode's outline entries.
pub trait OutlinePresentation: Sync {
    fn front_matter_label(&self) -> &'static str {
        "Front Matter"
    }
}
/// The text boundary after which source links may be interpreted. Absence of
/// this capability preserves literal text and supplies no source-link targets.
pub trait CommentLinks: Sync {
    fn comment_start(&self, _text: &str) -> Option<usize> {
        None
    }
}

/// Which buffer lines separate paragraphs, as Emacs's `paragraph-separate`
/// does. The default, and the answer of a mode without the capability, is a
/// blank line; Org and Markdown also count a heading line.
pub trait ParagraphLines: Sync {
    /// Whether `line` (without its newline) separates paragraphs.
    fn separates(&self, line: &str) -> bool {
        line.trim().is_empty()
    }
}

impl Capability for dyn ParagraphLines {
    type Value = Self;
}

/// The default rule: blank lines separate paragraphs.
pub struct BlankLines;
impl ParagraphLines for BlankLines {}

/// A mode's literal-line layout; movement operates on the resulting rows.
pub trait RowProjection: Sync {
    /// Whether ordinary buffers may override the session's wrapping default.
    /// Fixed generated layouts keep their own projection policy.
    fn configurable_wrap(&self) -> bool {
        false
    }
}

/// The outline presentation of a mode that sets none.
struct DefaultOutlinePresentation;
impl OutlinePresentation for DefaultOutlinePresentation {}

/// The row projection of a mode that sets none: a literal line clipped to
/// the window.
pub struct ClippedRows;
impl RowProjection for ClippedRows {}

/// One major mode: like an Emacs mode symbol with its properties, a name, a
/// parent, plain data and typed capabilities ([`crate::capability`]).
/// Asking a mode for anything walks its parent chain to the first mode that
/// sets it, so a derived mode inherits what it does not override, as with
/// `define-derived-mode`. Modes are compared by identity.
pub struct MajorMode {
    /// The mode's name, qualified by its namespace (`core/org-mode`); the
    /// command `M-x` lists is named the same.
    pub name: Name,
    /// The name the modeline shows, as Emacs's `mode-name`.
    pub label: &'static str,
    /// What `M-x` says the mode is for. A mode without it is not a command:
    /// special buffers need their session's data.
    pub doc: Option<&'static str>,
    pub parent: Option<&'static MajorMode>,
    /// Temporary navigation buffers are retained only while a window shows them.
    pub close_on_departure: bool,
    /// The session makes the mode's buffers rather than a file holding
    /// them, as Emacs's `mode-class special`: the loader never remaps such a
    /// mode, and a registered rule never overrides a native rule naming it.
    /// A mode sets it exactly when it supplies the viewer's special-buffer
    /// capability (a test over the application's catalog keeps the two
    /// equal).
    pub session_buffer: bool,
    /// The keys this mode adds to the keys it inherits; a key bound here
    /// shadows the same key in a parent's map.
    pub keys: &'static [KeyBinding],
    /// The qualified names of the commands this mode registers besides the
    /// ones it inherits, as `keys` adds keys; the viewer's command registry
    /// resolves them.
    pub commands: &'static [Name],
    /// The buffer-local minor modes this mode's buffers offer besides the
    /// ones it inherits ([`MinorMode::buffer_local`]): each can be switched
    /// on and off in such a buffer, and only there.
    pub minor_modes: &'static [&'static MinorMode],
    pub icon: Option<Icon>,
    /// Permit weak content signatures to override an ambiguous filename.
    pub weak_content_detection: bool,
    /// The tree-sitter grammar the mode's text parses with, apart from
    /// how its outline is made: the tags and locals definition lookups use
    /// it, and `xref-ctags` applies only without it.
    pub grammar: Option<&'static Grammar>,
    pub outline_presentation: Option<&'static dyn OutlinePresentation>,
    pub row_projection: Option<&'static dyn RowProjection>,
    pub comment_links: Option<&'static dyn CommentLinks>,
    /// Loader modes that share project-search files use one explicit family.
    pub xref_family: Option<&'static MajorMode>,
    /// Characters besides letters, digits and `_` that a symbol of this
    /// mode's text may contain, as in Emacs's syntax table: `-` in Lisp.
    pub symbol_chars: Option<&'static str>,
    /// What the mode can do beyond its plain data, each capability keyed by
    /// the type its owner declares beside the capability's trait; looked
    /// up along the parent chain ([`Self::get`]).
    pub capabilities: &'static [Entry],
}

/// A mode's icon in the modeline and the file pickers. Its faces are
/// usually its package's ([`crate::package_faces!`]), which the active
/// theme places, so reading one is an index into the active table.
#[derive(Clone, Copy)]
pub struct Icon {
    pub glyph: &'static str,
    /// The icon's face in the mode line.
    pub face: FaceRef,
    /// Its face, and its entry name's, in a directory-mode listing.
    pub listing: FaceRef,
}

impl Icon {
    pub fn in_listing(self) -> Self {
        Self {
            face: self.listing,
            ..self
        }
    }
}

impl MajorMode {
    /// A derived descriptor inherits every unfilled slot and capability.
    pub fn derived(
        parent: &'static MajorMode,
        label: &'static str,
        doc: Option<&'static str>,
    ) -> Self {
        Self {
            parent: Some(parent),
            label,
            doc,
            ..Self::BASE
        }
    }

    /// A mode with no capabilities of its own, for struct update syntax.
    pub const BASE: Self = Self {
        name: Name::core(""),
        label: "",
        doc: None,
        parent: None,
        close_on_departure: false,
        session_buffer: false,
        keys: &[],
        commands: &[],
        minor_modes: &[],
        icon: None,
        weak_content_detection: false,
        outline_presentation: None,
        row_projection: None,
        comment_links: None,
        grammar: None,
        xref_family: None,
        symbol_chars: None,
        capabilities: &[],
    };

    /// The capability of key `K` of the nearest mode in the lineage that
    /// lists one.
    pub fn get<K: Capability + ?Sized>(&'static self) -> Option<&'static K::Value> {
        self.lineage()
            .find_map(|mode| crate::capability::find::<K>(mode.capabilities))
    }

    /// Adds capability `value` of key `K` to a descriptor built at run time;
    /// the list is leaked, as session-lifetime descriptors are.
    pub fn add_capability<K: Capability + ?Sized>(&mut self, value: &'static K::Value) {
        let mut capabilities = self.capabilities.to_vec();
        capabilities.push(Entry::leaked::<K>(value));
        self.capabilities = Box::leak(capabilities.into_boxed_slice());
    }

    /// This mode, then its parent, up to the root mode.
    pub fn lineage(&'static self) -> impl Iterator<Item = &'static MajorMode> {
        std::iter::successors(Some(self), |mode| mode.parent)
    }

    /// This mode, then each mode it derives from, as the keymap searches
    /// their maps.
    pub fn lineage_names(&'static self) -> impl Iterator<Item = Name> {
        self.lineage().map(|mode| mode.name)
    }

    /// The buffer-local minor modes this mode's buffers offer: its own,
    /// then each parent's.
    pub fn offered_minor_modes(&'static self) -> impl Iterator<Item = &'static MinorMode> {
        self.lineage()
            .flat_map(|mode| mode.minor_modes.iter().copied())
    }

    /// The modes a user enters that stand for this one: itself, or for a
    /// base that is no command (`outline-mode`), the commands derived from it.
    pub fn entered_as<'a>(&'static self, catalog: &'a Catalog) -> impl Iterator<Item = Name> + 'a {
        let children = catalog.modes().filter(move |mode| {
            self.doc.is_none() && mode.doc.is_some() && mode.parent.is_some_and(|p| p == self)
        });
        let own = (self.doc.is_some() || children.clone().next().is_none()).then_some(self.name);
        own.into_iter().chain(children.map(|mode| mode.name))
    }

    /// The major maps the keymap searches for this mode: its own, then each
    /// parent's that binds keys. A parent without keys (`outline-mode`,
    /// `text-mode`) has no map, so leaving it out saves a lookup per key;
    /// keys bound into such a parent's map would therefore be ignored.
    pub fn keymap_names(&'static self) -> impl Iterator<Item = Name> {
        std::iter::once(self.name).chain(
            self.lineage()
                .skip(1)
                .filter(|mode| !mode.keys.is_empty())
                .map(|mode| mode.name),
        )
    }

    pub fn parent(&self) -> Option<&'static MajorMode> {
        self.parent
    }

    /// Whether this mode is `ancestor` or derives from it.
    pub fn derives_from(&'static self, ancestor: &'static MajorMode) -> bool {
        self.lineage().any(|mode| mode == ancestor)
    }

    /// Whether the session makes the mode's buffers (see
    /// [`Self::session_buffer`]).
    pub fn is_session_buffer(&'static self) -> bool {
        self.lineage().any(|mode| mode.session_buffer)
    }

    /// Source comment syntax whose links may be rendered and activated.
    pub fn comment_links(&'static self) -> Option<&'static dyn CommentLinks> {
        self.lineage().find_map(|mode| mode.comment_links)
    }

    pub fn outline_presentation(&'static self) -> &'static dyn OutlinePresentation {
        self.lineage()
            .find_map(|mode| mode.outline_presentation)
            .unwrap_or(&DefaultOutlinePresentation)
    }

    /// The icon of the nearest mode in the lineage that has one.
    pub fn icon(&'static self) -> Icon {
        self.lineage()
            .find_map(|mode| mode.icon)
            .expect("the root mode has an icon")
    }

    /// The tree-sitter grammar of the buffer's text, for modes that have
    /// one (see [`Grammar`]).
    pub fn grammar(&'static self) -> Option<&'static Grammar> {
        self.lineage().find_map(|mode| mode.grammar)
    }

    /// How literal source lines project into window rows.
    pub fn row_projection(&'static self) -> &'static dyn RowProjection {
        self.lineage()
            .find_map(|mode| mode.row_projection)
            .unwrap_or(&ClippedRows)
    }

    /// The mode whose project-search files this mode shares: the nearest
    /// family in the lineage, else itself.
    pub fn xref_family(&'static self) -> &'static MajorMode {
        self.lineage()
            .find_map(|mode| mode.xref_family)
            .unwrap_or(self)
    }

    /// Whether `ch` can be part of a symbol in this mode's text.
    pub fn symbol_char(&'static self, ch: char) -> bool {
        ch == '_'
            || ch.is_alphanumeric()
            || self
                .lineage()
                .find_map(|mode| mode.symbol_chars)
                .is_some_and(|chars| chars.contains(ch))
    }

    /// Close a departing window rather than retaining its temporary buffer.
    /// This does not restrict splitting or temporarily displaying a picker preview.
    pub fn closes_on_departure(&'static self) -> bool {
        self.lineage().any(|mode| mode.close_on_departure)
    }
}

impl PartialEq for MajorMode {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for MajorMode {}

impl std::fmt::Debug for MajorMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.name.render(NameDisplay::Qualified))
    }
}
