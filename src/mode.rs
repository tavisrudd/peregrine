//! Major modes and the mode loader.
//!
//! Every buffer holds one major mode, a static [`MajorMode`] descriptor like
//! an Emacs mode symbol with its properties: a name, a parent, and optional
//! capability slots. Each slot is a reference to one small trait with
//! default methods, implemented by a stateless type that only answers
//! questions about text it is given; per-buffer state stays in the buffer.
//! Asking a mode for a capability walks its parent chain to the first mode
//! that fills the slot, so a derived mode inherits what it does not
//! override, as with `define-derived-mode`.
//!
//! [`mode_for`] is the mode loader, the equivalent of `auto-mode-alist`,
//! and this module is the only code that names file types. Everything else
//! asks the buffer's mode.

mod detection;
pub(crate) mod runtime;
mod yaml;

/// Tracked Org selection for the explicit link-maintenance command.
pub(crate) const ORG_FILE_GLOB: &str = "*.org";

use crate::command_name::{Name, NameDisplay};
use crate::commit_outline::CommitOutline;
use crate::org_scan::StartupVisibility;
use crate::source_outline::{self, Symbol, TagsOutline, TreeOutline};
use crate::ts_highlight::TreeSitterColour;
use crate::tui::{faces, faces::FaceId};
use crate::xref::{
    XrefBackend,
    ctags::Ctags,
    dumb_jump::{DumbJump, rules as definition_rules, rules::DefinitionRules},
    locals::{Locals, LocalsGrammar},
    lsp::{LanguageServer, Lsp, RaMultiplex},
    tags::TagsGrammar,
};
use std::{
    borrow::Cow,
    fmt, io,
    ops::Range,
    path::{Path, PathBuf},
};

/// A command named as data, as a mode's keys bind it: its qualified name
/// and the numeric argument the key passes (`f 3` runs
/// `core/outline-show-levels` with 3). The viewer's keymap resolves it to
/// the command through the same name index as `M-x` when the mode
/// registers; a name it does not know is a registration error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommandRef {
    pub(crate) name: Name,
    pub(crate) argument: Option<u8>,
}

impl CommandRef {
    pub(crate) const fn new(name: Name) -> Self {
        Self {
            name,
            argument: None,
        }
    }

    /// The same command with the numeric argument a key passes it.
    pub(crate) const fn with_argument(self, argument: u8) -> Self {
        Self {
            argument: Some(argument),
            ..self
        }
    }
}

/// A command in the `core` namespace, for the built-in tables.
const fn core(local: &'static str) -> CommandRef {
    CommandRef::new(Name::core(local))
}

/// A key sequence in Emacs notation and the command it runs.
pub(crate) type KeyBinding = (&'static str, CommandRef);

/// One major mode. Modes are compared by identity.
pub(crate) struct MajorMode {
    /// The mode's name, qualified by its namespace (`core/org-mode`); the
    /// command `M-x` lists is named the same.
    pub(crate) name: Name,
    /// The name the modeline shows, as Emacs's `mode-name`.
    pub(crate) label: &'static str,
    /// What `M-x` says the mode is for. A mode without it is not a command:
    /// special buffers need their session's data.
    pub(crate) doc: Option<&'static str>,
    parent: Option<&'static MajorMode>,
    /// Temporary navigation buffers are retained only while a window shows them.
    close_on_departure: bool,
    /// The keys this mode adds to the keys it inherits; a key bound here
    /// shadows the same key in a parent's map.
    pub(crate) keys: &'static [KeyBinding],
    /// The qualified names of the commands this mode registers besides the
    /// ones it inherits, as `keys` adds keys; the keymap's registry resolves
    /// them (see [`crate::tui::keymap::registry`]).
    pub(crate) commands: &'static [Name],
    pub(crate) icon: Option<Icon>,
    /// Permit weak content signatures to override an ambiguous filename.
    pub(crate) weak_content_detection: bool,
    pub(crate) document: Option<&'static dyn Document>,
    pub(crate) actions: Option<&'static dyn PreparedActionFacts>,
    pub(crate) elements: Option<&'static dyn Elements>,
    /// The tree-sitter grammar the mode's text parses with, apart from
    /// how its outline is made: the tags and locals definition lookups use
    /// it, and `xref-ctags` applies only without it.
    pub(crate) grammar: Option<&'static Grammar>,
    pub(crate) symbols: Option<&'static dyn Symbols>,
    pub(crate) outline_presentation: Option<&'static dyn OutlinePresentation>,
    pub(crate) row_projection: Option<&'static dyn RowProjection>,
    pub(crate) comment_links: Option<&'static dyn CommentLinks>,
    pub(crate) highlight: Option<&'static dyn Highlight>,
    pub(crate) definition_rules: Option<&'static DefinitionRules>,
    pub(crate) xref_backends: Option<&'static [&'static dyn XrefBackend]>,
    pub(crate) locals: Option<&'static LocalsGrammar>,
    pub(crate) tags: Option<&'static TagsGrammar>,
    /// Loader modes that share project-search files use one explicit family.
    pub(crate) xref_family: Option<&'static MajorMode>,
    pub(crate) language_server: Option<&'static LanguageServer>,
    /// Characters besides letters, digits and `_` that a symbol of this
    /// mode's text may contain, as in Emacs's syntax table: `-` in Lisp.
    pub(crate) symbol_chars: Option<&'static str>,
    pub(crate) keyword_faces: Option<&'static dyn KeywordFaces>,
    pub(crate) special: Option<&'static dyn Special>,
    pub(crate) preparation: Option<&'static dyn runtime::Preparation>,
    pub(crate) query_blocks: Option<&'static dyn crate::query::QueryBlocks>,
    pub(crate) query_entries: Option<&'static dyn crate::query::QueryEntries>,
    pub(crate) survey: Option<&'static dyn Survey>,
    pub(crate) entries: Option<&'static dyn crate::tui::entry_view::EntrySource>,
}

/// A mode's icon in the modeline and the file pickers.
#[derive(Clone, Copy)]
pub(crate) struct Icon {
    pub(crate) glyph: &'static str,
    /// The icon's face in the mode line.
    pub(crate) face: FaceId,
    /// Its face, and its entry name's, in a directory-mode listing.
    pub(crate) listing: FaceId,
}
impl Icon {
    pub(crate) fn in_listing(self) -> Self {
        Self {
            face: self.listing,
            ..self
        }
    }
}

impl MajorMode {
    /// A derived descriptor inherits every unfilled capability slot.
    #[allow(dead_code)] // C1115 builds descriptors from extension manifests.
    pub(crate) fn derived(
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
    const BASE: Self = Self {
        name: Name::core(""),
        label: "",
        doc: None,
        parent: None,
        close_on_departure: false,
        keys: &[],
        commands: &[],
        icon: None,
        weak_content_detection: false,
        document: None,
        actions: None,
        elements: None,
        symbols: None,
        outline_presentation: None,
        row_projection: None,
        comment_links: None,
        highlight: None,
        definition_rules: None,
        xref_backends: None,
        locals: None,
        grammar: None,
        tags: None,
        xref_family: None,
        language_server: None,
        symbol_chars: None,
        keyword_faces: None,
        special: None,
        preparation: None,
        query_blocks: None,
        query_entries: None,
        survey: None,
        entries: None,
    };

    pub(crate) fn actions(&'static self) -> Option<&'static dyn PreparedActionFacts> {
        self.lineage().find_map(|mode| mode.actions)
    }

    /// The inherited factory is stateless; each interpretation owns its instance.
    /// A special buffer gets no preparation: its text is generated with its own
    /// face spans, literal rows and actions, which a re-parse of that text
    /// cannot reproduce, so no mode update may ever replace it.
    pub(crate) fn create_runtime(
        &'static self,
        path: &Path,
        catalog: &std::sync::Arc<Catalog>,
    ) -> runtime::Runtime {
        let preparation = if self.special().is_some() {
            None
        } else {
            self.lineage().find_map(|mode| mode.preparation)
        };
        runtime::Runtime::new(self, path, preparation, catalog)
    }

    pub(crate) fn entries(
        &'static self,
    ) -> Option<&'static dyn crate::tui::entry_view::EntrySource> {
        self.lineage().find_map(|mode| mode.entries)
    }

    pub(crate) fn query_blocks(&'static self) -> Option<&'static dyn crate::query::QueryBlocks> {
        self.lineage().find_map(|mode| mode.query_blocks)
    }
    pub(crate) fn query_entries(&'static self) -> Option<&'static dyn crate::query::QueryEntries> {
        self.lineage().find_map(|mode| mode.query_entries)
    }

    /// Source comment syntax whose links may be rendered and activated.
    pub(crate) fn comment_links(&'static self) -> Option<&'static dyn CommentLinks> {
        self.lineage().find_map(|mode| mode.comment_links)
    }

    /// This mode, then its parent, up to `fundamental-mode`.
    fn lineage(&'static self) -> impl Iterator<Item = &'static MajorMode> {
        std::iter::successors(Some(self), |mode| mode.parent)
    }

    /// This mode, then each mode it derives from, as the keymap searches
    /// their maps.
    pub(crate) fn lineage_names(&'static self) -> impl Iterator<Item = Name> {
        self.lineage().map(|mode| mode.name)
    }

    /// The modes a user enters that stand for this one: itself, or for a
    /// base that is no command (`outline-mode`), the commands derived from it.
    pub(crate) fn entered_as<'a>(
        &'static self,
        catalog: &'a Catalog,
    ) -> impl Iterator<Item = Name> + 'a {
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
    pub(crate) fn keymap_names(&'static self) -> impl Iterator<Item = Name> {
        std::iter::once(self.name).chain(
            self.lineage()
                .skip(1)
                .filter(|mode| !mode.keys.is_empty())
                .map(|mode| mode.name),
        )
    }

    pub(crate) fn parent(&self) -> Option<&'static MajorMode> {
        self.parent
    }

    /// Whether this mode is `ancestor` or derives from it.
    #[cfg(test)]
    pub(crate) fn derives_from(&'static self, ancestor: &'static MajorMode) -> bool {
        self.lineage().any(|mode| mode == ancestor)
    }

    /// How the buffer's text becomes an outline document, for modes whose
    /// buffers show as a document. A mode without it shows its raw text in
    /// the source view.
    pub(crate) fn document(&'static self) -> Option<&'static dyn Document> {
        self.lineage().find_map(|mode| mode.document)
    }

    /// The text the outline renderer reads for `source`: the document
    /// capability's projection, or the text itself.
    pub(crate) fn prepare<'a>(
        &'static self,
        source: &'a str,
        path: Option<&Path>,
    ) -> crate::document::Projection<'a> {
        self.prepare_with(source, path, crate::document::Escapes::Dropped)
    }

    /// [`Self::prepare`], with `escapes` deciding what a Markdown backslash
    /// escape leaves in the text.
    pub(crate) fn prepare_with<'a>(
        &'static self,
        source: &'a str,
        path: Option<&Path>,
        escapes: crate::document::Escapes,
    ) -> crate::document::Projection<'a> {
        self.document().map_or_else(
            || crate::document::Projection::plain(Cow::Borrowed(source)),
            |document| document.prepare_with(source, path, escapes),
        )
    }

    pub(crate) fn outline_presentation(&'static self) -> &'static dyn OutlinePresentation {
        self.lineage()
            .find_map(|mode| mode.outline_presentation)
            .unwrap_or(&DefaultOutlinePresentation)
    }

    /// The icon of the nearest mode in the lineage that has one.
    pub(crate) fn icon(&'static self) -> Icon {
        self.lineage()
            .find_map(|mode| mode.icon)
            .expect("fundamental-mode has an icon")
    }

    /// What element is at a line of the buffer's prepared text, for modes
    /// whose documents `org-cycle` works on.
    pub(crate) fn elements(&'static self) -> Option<&'static dyn Elements> {
        self.lineage().find_map(|mode| mode.elements)
    }

    /// The survey questions of the buffer's text, for modes whose list
    /// items can carry checkboxes (`core/survey-mode`).
    pub(crate) fn survey(&'static self) -> Option<&'static dyn Survey> {
        self.lineage().find_map(|mode| mode.survey)
    }

    /// The tree-sitter grammar of the buffer's text, for modes that have
    /// one (see [`Grammar`]).
    pub(crate) fn grammar(&'static self) -> Option<&'static Grammar> {
        self.lineage().find_map(|mode| mode.grammar)
    }

    /// The symbol outline of the buffer's text, for modes that have one.
    pub(crate) fn symbols(&'static self) -> Option<&'static dyn Symbols> {
        self.lineage().find_map(|mode| mode.symbols)
    }

    /// Whether the buffer's text as written is Org (see
    /// [`Document::org_source`]).
    pub(crate) fn org_source(&'static self) -> bool {
        self.document()
            .is_some_and(|document| document.org_source())
    }

    /// How a buffer of `text` first shows (see
    /// [`Document::startup_visibility`]).
    pub(crate) fn startup_visibility(&'static self, text: &str) -> StartupVisibility {
        self.document()
            .map_or_else(StartupVisibility::default, |document| {
                document.startup_visibility(text)
            })
    }

    /// How the source view highlights the buffer's text.
    pub(crate) fn highlight(&'static self) -> &'static dyn Highlight {
        self.lineage()
            .find_map(|mode| mode.highlight)
            .unwrap_or(&DefaultHighlight)
    }

    /// How literal source lines project into window rows.
    pub(crate) fn row_projection(&'static self) -> &'static dyn RowProjection {
        self.lineage()
            .find_map(|mode| mode.row_projection)
            .unwrap_or(&ClippedRows)
    }

    /// Faces for the TODO keywords the mode's text declares beyond Org's.
    pub(crate) fn keyword_faces(&'static self) -> Option<&'static dyn KeywordFaces> {
        self.lineage().find_map(|mode| mode.keyword_faces)
    }

    /// The `xref-dumb-jump` rules for lines that define a name in files of
    /// this mode, and for the text around a use.
    pub(crate) fn definition_rules(&'static self) -> Option<&'static DefinitionRules> {
        self.lineage().find_map(|mode| mode.definition_rules)
    }

    pub(crate) fn tags(&'static self) -> Option<(&'static TagsGrammar, tree_sitter::Language)> {
        let tags = self.lineage().find_map(|mode| mode.tags)?;
        Some((tags, self.grammar()?.language()))
    }

    fn xref_family(&'static self) -> &'static MajorMode {
        self.lineage()
            .find_map(|mode| mode.xref_family)
            .unwrap_or(self)
    }

    /// The xref backends `M-.` asks, in order, as Emacs's
    /// `xref-backend-functions`; see [`crate::xref`].
    pub(crate) fn xref_backends(&'static self) -> &'static [&'static dyn XrefBackend] {
        self.lineage()
            .find_map(|mode| mode.xref_backends)
            .unwrap_or(&[])
    }

    /// What the `xref-locals` backend needs to resolve names by scope in
    /// this mode's text: the mode's locals query and its grammar.
    pub(crate) fn locals(&'static self) -> Option<(&'static LocalsGrammar, tree_sitter::Language)> {
        let grammar = self.lineage().find_map(|mode| mode.locals)?;
        Some((grammar, self.grammar()?.language()))
    }

    /// Whether this mode's text parses a run of top-level items at a time.
    pub(crate) fn parses_in_pieces(&'static self) -> bool {
        self.symbols().is_some_and(|symbols| symbols.pieces())
    }

    /// The language server the `xref-lsp` backend asks for this mode's
    /// buffers.
    pub(crate) fn language_server(&'static self) -> Option<&'static LanguageServer> {
        self.lineage().find_map(|mode| mode.language_server)
    }

    /// Whether `ch` can be part of a symbol in this mode's text.
    pub(crate) fn symbol_char(&'static self, ch: char) -> bool {
        ch == '_'
            || ch.is_alphanumeric()
            || self
                .lineage()
                .find_map(|mode| mode.symbol_chars)
                .is_some_and(|chars| chars.contains(ch))
    }

    /// What makes the buffer special, for a buffer the session makes
    /// rather than a file.
    fn special(&'static self) -> Option<&'static dyn Special> {
        self.lineage().find_map(|mode| mode.special)
    }

    /// The buffer's name when it is not its file's path, such as `*log*`.
    pub(crate) fn buffer_name(&'static self, path: &Path) -> Option<String> {
        self.special()?.buffer_name(path)
    }

    /// How the session generates the buffer's text from its own data, for
    /// a generated buffer such as `*log*`.
    pub(crate) fn generator(&'static self) -> Option<&'static dyn Generator> {
        self.special()?.generator()
    }

    /// Whether the session generates the buffer's text from its own data.
    pub(crate) fn is_generated(&'static self) -> bool {
        self.generator().is_some()
    }

    /// Whether the session makes the buffer rather than it visiting a file.
    pub(crate) fn is_special(&'static self) -> bool {
        self.special().is_some()
    }

    /// Close a departing window rather than retaining its temporary buffer.
    /// This does not restrict splitting or temporarily displaying a picker preview.
    pub(crate) fn closes_on_departure(&'static self) -> bool {
        self.lineage().any(|mode| mode.close_on_departure)
    }

    /// Whether the buffer is dropped when left (see [`Special::transient`]).
    pub(crate) fn is_transient(&'static self) -> bool {
        self.special().is_some_and(|special| special.transient())
    }

    /// The text of the buffer at `path`, `width` columns wide, for a
    /// special buffer that a tool produces rather than a file holds, such
    /// as a commit; `None` for a buffer whose text is its file's.
    pub(crate) fn load_special(
        &'static self,
        path: &Path,
        width: usize,
    ) -> Option<io::Result<LoadedText>> {
        self.special()?.load(path, width)
    }

    /// The static `--print` rendering of prepared text: the rendered
    /// body, in this mode's paragraph layout.
    pub(crate) fn render_preview(
        &'static self,
        source: &crate::document::OutlineDocument,
        width: usize,
        color: bool,
        decorations: crate::render::Decorations,
    ) -> String {
        let layout = crate::render::ParagraphLayout::for_mode(self).with_decorations(decorations);
        let literals = source.literals().view(0..source.len());
        crate::render::render_document_named(source, literals, layout, width, color)
    }
}

impl PartialEq for MajorMode {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for MajorMode {}

impl fmt::Debug for MajorMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.name.render(NameDisplay::Qualified))
    }
}

/// A mode whose buffers show as an outline document: the text is projected
/// into the Org text the shared renderer reads.
pub(crate) trait Document: Sync {
    /// The projected text and its literal spans. `path`, when known,
    /// resolves relative links; `escapes` is for Markdown.
    fn prepare_with<'a>(
        &self,
        source: &'a str,
        _path: Option<&Path>,
        _escapes: crate::document::Escapes,
    ) -> crate::document::Projection<'a> {
        crate::document::Projection::plain(Cow::Borrowed(source))
    }

    /// Whether paragraphs follow Markdown rules (list markers, hard
    /// breaks, prose escapes) rather than Org's.
    fn markdown_dialect(&self) -> bool {
        false
    }

    /// The fill column paragraphs wrap at.
    fn fill_column(&self, columns: crate::render::FillColumns) -> usize {
        columns.org
    }

    /// Whether the text as written is Org, its own projection: Org's
    /// keywords (`#+title`), IDs and property drawers apply to it as is.
    fn org_source(&self) -> bool {
        false
    }

    /// Buffer-local card identity supplied by proven prepared metadata.
    /// Modes without card semantics leave it absent.
    fn card_metadata<'a>(
        &self,
        _document: &'a crate::document::OutlineDocument,
    ) -> Option<crate::document::structure::CardMetadata<'a>> {
        None
    }

    /// Query cold immutable authored context without physical source authority.
    fn link_base(
        &self,
        _document: &crate::document::OutlineDocument,
        _offset: usize,
    ) -> crate::document::structure::LinkBase {
        Ok(None)
    }

    /// Byte ranges of the text's blocks (Org blocks, Markdown fences), end
    /// line included: a line inside one renders with the whole block.
    fn block_ranges(&self, _text: &str) -> Vec<(usize, usize)> {
        Vec::new()
    }

    /// The folds and drawer visibility a buffer of `text` starts with when
    /// it is first shown; nothing folded and drawers closed by default.
    fn startup_visibility(&self, _text: &str) -> StartupVisibility {
        StartupVisibility::default()
    }

    /// The line of the heading `anchor` names in the raw text, for anchors
    /// the mode defines beyond Org's own link searches (Markdown heading
    /// slugs and IDs).
    fn anchor_line(&self, _raw: &str, _anchor: &str) -> Option<usize> {
        None
    }

    /// Parsed document title and the one-based source line that declares it.
    /// Modes without a document-level title leave the default empty.
    fn title_with_line(&self, _raw: &str) -> Option<(usize, String)> {
        None
    }

    /// Close the block that a text fragment starts inside, opened by the
    /// line `opener`, so the fragment renders as that block. An Org block
    /// by default.
    fn close_block(&self, opener: &str, fragment: &mut String) {
        if let Some(rest) =
            crate::render::strip_prefix_ascii_ci(opener, crate::org_scan::BLOCK_BEGIN)
        {
            let kind = rest.split_whitespace().next().unwrap_or("");
            fragment.push_str(crate::org_scan::BLOCK_END);
            fragment.push_str(kind);
            fragment.push('\n');
        }
    }
}

/// The window keys every buffer has: `fundamental-mode`'s map.
static WINDOW_KEYS: &[KeyBinding] = &[
    ("ESC", core("menu-cancel")),
    ("C-g", core("menu-cancel")),
    ("RET", core("org-enter")),
    ("t", core("toggle-tree")),
    ("T", core("tree-hide")),
    ("r", core("consult-mark-ring")),
    ("b", core("pop-to-mark-command")),
    ("[", core("previous-buffer")),
    ("]", core("next-buffer")),
    ("z", core("outline-narrow-to-subtree-toggle")),
    ("w", core("widen")),
    ("l", core("outline-forward-same-level")),
    ("n", core("outline-forward-same-level")),
    ("h", core("outline-backward-same-level")),
    ("p", core("outline-backward-same-level")),
    ("u", core("outline-up-heading")),
    ("/", core("isearch-forward")),
    ("C-s", core("isearch-forward")),
    ("C-r", core("isearch-backward")),
    ("C-l", core("recenter-or-reload")),
    ("SPC", core("scroll-up-command")),
    ("<home>", core("beginning-of-buffer")),
    ("<end>", core("end-of-buffer")),
    ("G", core("end-of-buffer")),
    ("<down>", core("next-line")),
    ("<up>", core("previous-line")),
    ("<next>", core("scroll-up-half-command")),
    ("<prior>", core("scroll-down-half-command")),
    ("k", core("next-line")),
    ("j", core("previous-line")),
    ("M-t", core("consult-outline")),
    ("M-<right>", core("fold-children")),
    ("M-<left>", core("unfold-children")),
];

/// The outline keys of a document mode: headings, items and folds.
static OUTLINE_KEYS: &[KeyBinding] = &[
    ("M-/", core("kill-buffer")),
    ("TAB", core("org-cycle")),
    ("<backtab>", core("org-shifttab")),
    ("S-<backtab>", core("org-shifttab")),
    ("k", core("next-item-or-heading")),
    ("j", core("previous-item-or-heading")),
    ("RET", core("org-enter")),
    ("f 0", core("outline-show-levels").with_argument(0)),
    ("f 1", core("outline-show-levels").with_argument(1)),
    ("f 2", core("outline-show-levels").with_argument(2)),
    ("f 3", core("outline-show-levels").with_argument(3)),
    ("f 4", core("outline-show-levels").with_argument(4)),
    ("f 5", core("outline-show-levels").with_argument(5)),
    ("f <right>", core("outline-show-more-levels")),
    ("f <up>", core("outline-show-more-levels")),
    ("f <left>", core("outline-show-fewer-levels")),
    ("f <down>", core("outline-show-fewer-levels")),
];

/// Org's outline bindings plus its drawer and link-preview toggles.
const ORG_KEYS: [KeyBinding; OUTLINE_KEYS.len() + 2] = {
    let mut keys = [OUTLINE_KEYS[0]; OUTLINE_KEYS.len() + 2];
    let mut index = 0;
    while index < OUTLINE_KEYS.len() {
        keys[index] = OUTLINE_KEYS[index];
        index += 1;
    }
    keys[OUTLINE_KEYS.len()] = ("d", core("toggle-drawers"));
    keys[OUTLINE_KEYS.len() + 1] = ("x p", core("org-link-preview-mode"));
    keys
};

/// `*log*` and `*help*` close like a menu, besides `q`.
static CLOSE_KEYS: &[KeyBinding] = &[("ESC", core("kill-buffer")), ("C-g", core("kill-buffer"))];

/// The kind of element at a line of a document, as far as `org-cycle`
/// (`TAB`) asks Emacs's `org-element-at-point`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Element {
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

/// A mode whose documents say what element a line belongs to, for commands
/// that act on the element at point, as Org's `org-cycle` does.
pub(crate) trait Elements: Sync {
    /// The element at a canonical prepared line start, without source scanning.
    fn element_at(&self, document: &crate::document::OutlineDocument, line: usize) -> Element {
        document.fold_facts().element(line)
    }

    /// Canonical item and descendants, borrowed from the shared preparation.
    /// Depths and offsets retain canonical coordinates; callers rebase them.
    fn list_items<'a>(
        &self,
        document: &'a crate::document::OutlineDocument,
        line: usize,
    ) -> &'a [crate::org_scan::ListItem] {
        document.fold_facts().items(line)
    }

    /// Whether the prepared heading body has text under the drawer policy.
    fn entry_shows_text(
        &self,
        document: &crate::document::OutlineDocument,
        heading: usize,
        show_drawers: bool,
    ) -> bool {
        document.fold_facts().body(heading, show_drawers)
    }
}

/// Org's elements, of Org text and of Markdown's projection to it.
struct OrgElements;

impl Elements for OrgElements {}

/// A mode whose text holds survey questions: list items with a checkbox,
/// grouped under headings with statistics cookies. The mode only says where
/// they are; `core/survey-mode` answers them and writes the file. Markdown
/// task lists use the same item syntax and can implement this later.
pub(crate) trait Survey: Sync {
    /// Whether the file asks for `core/survey-mode` when it opens.
    fn enabled_on_open(&self, source: &str) -> bool;
    /// The questions and heading cookies of `source`, the file as written.
    fn facts(&self, source: &str) -> crate::org_scan::SurveyFacts;
}

/// Org's survey questions: plain list items with a checkbox, and the
/// `#+pere_survey: t` keyword.
struct OrgSurvey;

impl Survey for OrgSurvey {
    fn enabled_on_open(&self, source: &str) -> bool {
        crate::org_scan::survey_keyword(source)
    }

    fn facts(&self, source: &str) -> crate::org_scan::SurveyFacts {
        crate::org_scan::survey_facts(source)
    }
}

/// Presentation questions for a mode's outline entries.
pub(crate) trait OutlinePresentation: Sync {
    fn front_matter_label(&self) -> &'static str {
        "Front Matter"
    }
}
struct DefaultOutlinePresentation;
impl OutlinePresentation for DefaultOutlinePresentation {}

/// A tree-sitter grammar the host bundles, as a mode capability apart from
/// the mode's outline. Its name is its stable identity: an extension mode
/// names a bundled grammar by it, and two grammars with one name are the
/// same grammar. The `Language` answers the grammar's own questions: node
/// kind and field names by id and back (`node_kind_for_id`,
/// `node_kind_is_named`, `field_id_for_name`), and the grammar's version
/// (`metadata`) when its generated parser records one.
pub(crate) struct Grammar {
    /// The grammar's name, as its generated parser records it when it does.
    pub(crate) name: &'static str,
    language: fn() -> tree_sitter::Language,
}

impl Grammar {
    pub(crate) const fn new(name: &'static str, language: fn() -> tree_sitter::Language) -> Self {
        Self { name, language }
    }

    pub(crate) fn language(&self) -> tree_sitter::Language {
        (self.language)()
    }
}

impl PartialEq for Grammar {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for Grammar {}

/// A mode whose text has a symbol outline, as imenu's index.
pub(crate) trait Symbols: Sync {
    /// The symbols of `source`, in order, with their nesting depth.
    fn symbols(&self, source: &[u8]) -> crate::source_outline::Outcome;

    /// Whether cold synchronous callers must enter the shared worker envelope.
    fn requires_worker(&self) -> bool {
        false
    }

    /// The grammar whose whole-file parse [`Self::tree_symbols`] walks;
    /// None when the outline does not walk a tree it is given. The source
    /// view hands its colour parse to the outline only when the two
    /// grammars are the same. This says what the outline accepts, not
    /// what the mode parses with ([`MajorMode::grammar`]).
    fn tree_grammar(&self) -> Option<&'static Grammar> {
        None
    }

    /// Whether a run of whole top-level items parses the same alone as in
    /// its file (see `TreeOutline::by_piece`).
    fn pieces(&self) -> bool {
        false
    }

    /// The symbols of `source` walked from `root`, a parse of all of it with
    /// [`Self::tree_grammar`]'s grammar that its owner made anyway (the source
    /// view parses once for outline and colours); None when the outline
    /// does not come from such a tree. A returned failure stops the job;
    /// it must not fall back to a second parse or an empty publication.
    fn tree_symbols(
        &self,
        _root: tree_sitter::Node<'_>,
        _source: &[u8],
    ) -> Option<crate::source_outline::Outcome> {
        None
    }

    /// The symbols of the parts of `source` that hold any of `words`, with
    /// the depth, extent, labels and enclosing path each has in the whole
    /// outline, in outline order. They include every symbol of the whole
    /// outline whose name, label or alias equals one of the words (ignoring
    /// ASCII case), with its ancestors and descendants; each word is letters, digits
    /// and `_`, optionally `/`-separated, and no symbol answers to a word
    /// with `/`. None when the outline cannot bound them; the caller then
    /// parses the whole source.
    fn bounded_symbols(&self, _source: &[u8], _words: &[&str]) -> Option<Vec<Symbol>> {
        None
    }
}

/// The text boundary after which source links may be interpreted. Absence of
/// this capability preserves literal text and supplies no source-link targets.
pub(crate) trait CommentLinks: Sync {
    fn comment_start(&self, _text: &str) -> Option<usize> {
        None
    }
}

pub(crate) struct CommonCommentLinks;
impl CommentLinks for CommonCommentLinks {
    fn comment_start(&self, text: &str) -> Option<usize> {
        let indent = text.len() - text.trim_start().len();
        let trimmed = &text[indent..];
        if trimmed.starts_with('#') || trimmed.starts_with("/*") || trimmed.starts_with('*') {
            return Some(indent);
        }
        let mut from = 0;
        while let Some(relative) = text[from..].find("//") {
            let start = from + relative;
            if !text[..start].ends_with(':') {
                return Some(start);
            }
            from = start + 2;
        }
        None
    }
}

/// A mode's literal-line layout; movement operates on the resulting rows.
pub(crate) trait RowProjection: Sync {
    /// Whether ordinary buffers may override the session's wrapping default.
    /// Fixed generated layouts keep their own projection policy.
    fn configurable_wrap(&self) -> bool {
        false
    }
}

struct ClippedRows;
struct WrappedRows;
impl RowProjection for ClippedRows {}
impl RowProjection for WrappedRows {
    fn configurable_wrap(&self) -> bool {
        true
    }
}

/// How the source view's highlight worker treats a mode's text. bat picks
/// the syntax from the path unless the mode names one.
pub(crate) trait Highlight: Sync {
    /// Immutable source-line facts prepared on the syntax worker. Returning
    /// None abandons a partial plan when `cancelled()` returns true.
    fn embedded_regions(
        &self,
        _source: &[u8],
        _cancelled: &mut dyn FnMut() -> bool,
    ) -> Option<Vec<EmbeddedRegion>> {
        Some(Vec::new())
    }

    /// Whether a file of at most 512 KiB gets the whole-file syntax pass.
    fn full_pass(&self) -> bool {
        false
    }

    /// Whether highlighted chunks also carry typed syntax rows.
    fn typed_rows(&self) -> bool {
        false
    }

    /// The bat syntax to use instead of the one bat picks from the path.
    fn syntax(&self) -> Option<&'static str> {
        None
    }

    /// A conservative grammar used only when filename and first-line detection
    /// find nothing. Specialized configuration mappings keep precedence.
    fn fallback_syntax(&self) -> Option<&'static str> {
        None
    }

    /// The grammar and generated highlight matcher that colour rows far
    /// below the exact parse from a window parse, instead of the syntax's
    /// approximate rows. None keeps the syntax's own approximate rows.
    fn tree_sitter(&self) -> Option<&'static TreeSitterColour> {
        None
    }
}

#[derive(Clone)]
pub(crate) struct EmbeddedRegion {
    pub(crate) lines: Range<usize>,
    pub(crate) indent: usize,
    pub(crate) syntax: Option<&'static str>,
}

struct DefaultHighlight;
struct TreeHighlight {
    syntax: &'static str,
    full_pass: bool,
    typed_rows: bool,
    colour: &'static TreeSitterColour,
}
struct ElispHighlight;
struct ModuleHighlight;
struct ConfigHighlight;
struct SyntaxHighlight(&'static str);

impl Highlight for SyntaxHighlight {
    fn syntax(&self) -> Option<&'static str> {
        Some(self.0)
    }
}

impl Highlight for DefaultHighlight {}

impl Highlight for ConfigHighlight {
    fn fallback_syntax(&self) -> Option<&'static str> {
        Some("DotENV")
    }
}

impl Highlight for TreeHighlight {
    fn syntax(&self) -> Option<&'static str> {
        Some(self.syntax)
    }
    fn full_pass(&self) -> bool {
        self.full_pass
    }
    fn typed_rows(&self) -> bool {
        self.typed_rows
    }
    fn tree_sitter(&self) -> Option<&'static TreeSitterColour> {
        Some(self.colour)
    }
}

/// tree-sitter-rust with the matcher generated from its highlight query and
/// the refinements in `src/ts_highlight/rust.scm`.
pub(crate) static RUST_COLOUR: TreeSitterColour = TreeSitterColour {
    grammar: &RUST_GRAMMAR,
    visit: crate::ts_highlight::rust::visit,
    capture_names: crate::ts_highlight::rust::CAPTURE_NAMES,
};

/// tree-sitter-python with the generated shipped highlight query.
pub(crate) static PYTHON_COLOUR: TreeSitterColour = TreeSitterColour {
    grammar: &PYTHON_GRAMMAR,
    visit: crate::ts_highlight::python::visit,
    capture_names: crate::ts_highlight::python::CAPTURE_NAMES,
};

/// tree-sitter-go with the generated shipped highlight query.
pub(crate) static GO_COLOUR: TreeSitterColour = TreeSitterColour {
    grammar: &GO_GRAMMAR,
    visit: crate::ts_highlight::go::visit,
    capture_names: crate::ts_highlight::go::CAPTURE_NAMES,
};

impl Highlight for ElispHighlight {
    fn syntax(&self) -> Option<&'static str> {
        Some("Lisp")
    }
    fn full_pass(&self) -> bool {
        true
    }
}

impl Highlight for ModuleHighlight {
    /// bat's JavaScript (Babel) grammar can panic on valid module input
    /// with unsupported regex subroutine calls. TypeScript's grammar
    /// handles JavaScript modules without putting a failing grammar in the
    /// hot path.
    fn syntax(&self) -> Option<&'static str> {
        Some("TypeScript")
    }
}

/// rust-analyzer through `ra-multiplex`, shared with the user's editor.
static RUST_LANGUAGE_SERVER: LanguageServer = LanguageServer {
    language_id: "rust",
    launcher: &RaMultiplex,
};

pub(crate) static RUST_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("xref/locals/rust.scm"),
    &["identifier", "shorthand_field_identifier"],
    &[
        ("tuple_struct_pattern", "type"),
        ("struct_pattern", "type"),
        ("match_pattern", "condition"),
        ("scoped_identifier", "*"),
        ("scoped_type_identifier", "*"),
        ("parameter", "type"),
        ("field_expression", "*"),
        ("call_expression", "*"),
        ("index_expression", "*"),
        ("macro_invocation", "*"),
    ],
    &[
        ("tuple_struct_pattern", "type"),
        ("struct_pattern", "type"),
        ("scoped_identifier", "*"),
        ("scoped_type_identifier", "*"),
        ("macro_invocation", "macro"),
        ("use_declaration", "*"),
        ("use_list", "*"),
        ("use_as_clause", "*"),
    ],
);

pub(crate) static PYTHON_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("xref/locals/python.scm"),
    &["identifier"],
    &[
        ("attribute", "*"),
        ("subscript", "*"),
        ("call", "*"),
        ("default_parameter", "value"),
        ("typed_parameter", "type"),
        ("typed_default_parameter", "type"),
        ("typed_default_parameter", "value"),
    ],
    &[
        ("attribute", "attribute"),
        ("keyword_argument", "name"),
        ("dotted_name", "*"),
        ("aliased_import", "*"),
        ("import_from_statement", "*"),
    ],
);

const SCRIPT_BINDINGS: &[&str] = &["identifier", "shorthand_property_identifier_pattern"];

const SCRIPT_PATTERN_SKIPS: &[(&str, &str)] = &[
    ("assignment_pattern", "right"),
    ("object_assignment_pattern", "right"),
    ("pair_pattern", "key"),
    ("required_parameter", "type"),
    ("required_parameter", "value"),
    ("optional_parameter", "type"),
    ("optional_parameter", "value"),
    ("member_expression", "*"),
    ("subscript_expression", "*"),
];

const SCRIPT_UNSCOPED: &[(&str, &str)] = &[
    ("member_expression", "property"),
    ("import_specifier", "*"),
    ("export_specifier", "*"),
];

pub(crate) static JS_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("xref/locals/javascript.scm"),
    SCRIPT_BINDINGS,
    SCRIPT_PATTERN_SKIPS,
    SCRIPT_UNSCOPED,
);

pub(crate) static TYPESCRIPT_LOCALS: LocalsGrammar = LocalsGrammar::new(
    concat!(
        include_str!("xref/locals/javascript.scm"),
        include_str!("xref/locals/typescript.scm")
    ),
    SCRIPT_BINDINGS,
    SCRIPT_PATTERN_SKIPS,
    SCRIPT_UNSCOPED,
);

/// TypeScript's locals compiled for the TSX grammar.
pub(crate) static TSX_LOCALS: LocalsGrammar = LocalsGrammar::new(
    concat!(
        include_str!("xref/locals/javascript.scm"),
        include_str!("xref/locals/typescript.scm")
    ),
    SCRIPT_BINDINGS,
    SCRIPT_PATTERN_SKIPS,
    SCRIPT_UNSCOPED,
);

pub(crate) static GO_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("xref/locals/go.scm"),
    &["identifier"],
    &[],
    &[("selector_expression", "field")],
);

pub(crate) static ELISP_LOCALS: LocalsGrammar =
    LocalsGrammar::new(include_str!("xref/locals/elisp.scm"), &["symbol"], &[], &[]);

pub(crate) static C_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("xref/locals/c.scm"),
    &["identifier"],
    &[
        ("init_declarator", "value"),
        ("array_declarator", "size"),
        ("function_declarator", "parameters"),
    ],
    &[("field_expression", "field")],
);
pub(crate) static BASH_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("xref/locals/bash.scm"),
    &["variable_name"],
    &[],
    &[],
);
pub(crate) static NUSHELL_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("xref/locals/nushell.scm"),
    &["identifier", "cmd_identifier"],
    &[],
    &[("decl_use", "*")],
);
pub(crate) static LEAN_LOCALS: LocalsGrammar = LocalsGrammar::new(
    include_str!("xref/locals/lean.scm"),
    &["identifier", "escaped_identifier"],
    &[
        ("explicit_binder", "type"),
        ("explicit_binder", "default"),
        ("implicit_binder", "type"),
        ("instance_binder", "type"),
        ("constructor_pattern", "constructor"),
        ("projection", "*"),
    ],
    &[
        ("projection", "name"),
        ("constructor_pattern", "constructor"),
        ("namespace", "name"),
    ],
);

/// Optional facts for producer-defined actions. Activation is a shared named
/// command; this capability never executes input or dispatches callbacks.
pub(crate) trait PreparedActionFacts: Sync {
    fn action(
        &self,
        _document: &crate::document::OutlineDocument,
        _byte: usize,
    ) -> Option<crate::document::actions::ActionId> {
        None
    }
}
struct GeneratedActionFacts;
impl PreparedActionFacts for GeneratedActionFacts {
    fn action(
        &self,
        document: &crate::document::OutlineDocument,
        byte: usize,
    ) -> Option<crate::document::actions::ActionId> {
        document.actions().at(byte)
    }
}

/// Foreground and optional background faces over one plain rendered row.
/// These ranges affect appearance only and grant no source-position authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RowFace {
    pub start: usize,
    pub end: usize,
    pub face: FaceId,
    pub background: Option<FaceId>,
}

/// Immutable appearance in prepared-text UTF-8 byte coordinates.
/// Styling is independent of source correspondence and navigation authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SourceFace {
    pub start: usize,
    pub end: usize,
    pub face: FaceId,
    pub background: Option<FaceId>,
}

/// Faces for TODO keywords a mode's text declares beyond Org's own, such as
/// `*log*`'s levels.
pub(crate) trait KeywordFaces: Sync {
    /// The semantic face for `keyword`, if the mode gives it one.
    fn face(&self, keyword: &str) -> Option<FaceId>;
}

/// A buffer the session makes rather than a file the user visits. Generic
/// code asks this capability how to name, make and keep the buffer, and
/// never names a particular one.
pub(crate) trait Special: Sync {
    /// The buffer's name when it is not its file's path.
    fn buffer_name(&self, _path: &Path) -> Option<String> {
        None
    }

    /// How the session generates the text from its own data, for a
    /// generated buffer: it has no backing file, a preview copies its
    /// text, and it is generated again when shown or when its data changes.
    fn generator(&self) -> Option<&dyn Generator> {
        None
    }

    /// The text of the buffer at `path`, `width` columns wide, when a tool
    /// produces it rather than the buffer's file holding it.
    fn load(&self, _path: &Path, _width: usize) -> Option<io::Result<LoadedText>> {
        None
    }

    /// Whether the buffer is dropped when left: it can be made only once,
    /// so `q` and `[` `]` never return to it and leaving it records no
    /// location.
    fn transient(&self) -> bool {
        false
    }
}

/// A suspended interaction can supply its own generated help context.
pub(crate) type HostedHelpInput = std::sync::Arc<
    dyn Fn(
            &crate::tui::keymap::Keymap,
            &'static MajorMode,
            bool,
        ) -> crate::document::Projection<'static>
        + Send
        + Sync,
>;

pub(crate) trait HostedHelp {
    fn snapshot(&self) -> HostedHelpInput;
}

impl HostedHelp for HostedHelpInput {
    fn snapshot(&self) -> HostedHelpInput {
        self.clone()
    }
}

/// A generator owner's mutable input revision; captures retain only its clock.
#[derive(Clone, Default)]
pub(crate) struct Generation(std::sync::Arc<std::sync::atomic::AtomicU64>);
impl Generation {
    pub(crate) fn get(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
    pub(crate) fn advance(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
    pub(crate) fn capture(&self) -> InputVersion {
        InputVersion {
            authority: self.clone(),
            revision: self.get(),
        }
    }
}
#[derive(Clone)]
pub(crate) struct InputVersion {
    authority: Generation,
    revision: u64,
}
impl InputVersion {
    fn current(&self) -> bool {
        self.authority.get() == self.revision
    }
}

type Generate = dyn Fn(&crate::worker::WorkerPermit) -> Result<crate::document::Projection<'static>, String>
    + Send
    + Sync;

/// Immutable formatting input, shared by ordinary opening and preview workers.
#[derive(Clone)]
pub(crate) struct GeneratedInput {
    format: std::sync::Arc<Generate>,
    version: Option<InputVersion>,
}
impl GeneratedInput {
    pub(crate) fn new(
        version: Option<InputVersion>,
        format: impl Fn(
            &crate::worker::WorkerPermit,
        ) -> Result<crate::document::Projection<'static>, String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            format: std::sync::Arc::new(format),
            version,
        }
    }
}

/// One invocation context stays fixed across input-revision retries.
#[derive(Clone)]
pub(crate) struct GeneratedRequest {
    retries: u8,
    input: GeneratedInput,
    content_version: u64,
    navigation: Option<std::sync::Arc<crate::resource::NavigationContext>>,
    mode: &'static MajorMode,
    hosted: Option<HostedHelpInput>,
    picking: bool,
}
impl GeneratedRequest {
    /// A settled complete update or explicit invocation starts a fresh budget.
    pub(crate) fn fresh_budget(&self) -> Self {
        let mut input = self.clone();
        input.retries = 0;
        input
    }

    pub(crate) fn content_version(&self) -> u64 {
        self.content_version
    }
    pub(crate) fn identity(&self) -> (crate::command_name::Name, u64, u64) {
        (
            self.mode.name,
            self.input
                .version
                .as_ref()
                .map_or_default(|version| version.revision),
            self.picking as u64,
        )
    }
    pub(crate) fn current(&self) -> bool {
        self.input
            .version
            .as_ref()
            .is_none_or(InputVersion::current)
    }
    pub(crate) fn prepare(
        &self,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<GeneratedContent, String> {
        permit.check()?;
        Ok(GeneratedContent {
            projection: (self.input.format)(permit)?,
            navigation: self.navigation.clone(),
        })
    }
    pub(crate) fn recapture(
        &self,
        generator: &dyn Generator,
        session: &SessionData,
    ) -> Option<Self> {
        if self.retries >= 8 {
            return None;
        }
        let fixed = SessionData {
            mode: self.mode,
            hosted_help: self.hosted.as_ref().map(|host| host as &dyn HostedHelp),
            hosted_pick_invocation: self.picking,
            navigation: self.navigation.as_ref(),
            ..*session
        };
        let mut next = generator.request(&fixed);
        next.retries = self.retries + 1;
        Some(next)
    }
    #[cfg(test)]
    pub(crate) fn prepare_for_test(&self) -> GeneratedContent {
        let input = self.clone();
        crate::worker::WorkerJob::spawn("generated fixture", move |permit| input.prepare(permit))
            .wait_result()
            .unwrap()
    }
}
impl From<GeneratedContent> for GeneratedRequest {
    fn from(content: GeneratedContent) -> Self {
        let navigation = content.navigation;
        // Explicit ready input has no live authority and performs no formatting.
        let projection = std::sync::Arc::new(content.projection);
        Self {
            retries: 0,
            input: GeneratedInput::new(None, move |_| Ok((*projection).clone())),
            content_version: 0,
            navigation,
            mode: &FUNDAMENTAL_MODE,
            hosted: None,
            picking: false,
        }
    }
}
impl From<crate::document::Projection<'static>> for GeneratedRequest {
    fn from(projection: crate::document::Projection<'static>) -> Self {
        GeneratedContent::from(projection).into()
    }
}

/// The session's data that generated buffers read, handed to a
/// [`Generator`] where a generated buffer is shown, stepped to, previewed
/// or refreshed. A generated buffer that reads other session data adds it
/// here; the capability stays as it is.
#[derive(Clone, Copy)]
pub(crate) struct SessionData<'a> {
    /// Immutable filesystem defaults captured when the viewer session starts.
    pub(crate) navigation: Option<&'a std::sync::Arc<crate::resource::NavigationContext>>,
    /// The session's messages, which `*log*` shows.
    pub(crate) log: &'a crate::tui::message_log::MessageLog,
    /// An explicitly captured statistics snapshot; live recording never changes it.
    pub(crate) interaction_statistics: Option<(
        u64,
        &'a std::sync::Arc<crate::document::Projection<'static>>,
    )>,
    pub(crate) statistics_generation: Option<&'a Generation>,
    /// The session's key bindings, which `*help*` lists.
    pub(crate) keymap: &'a crate::tui::keymap::Keymap,
    /// Help context for a suspended interaction.
    pub(crate) hosted_help: Option<&'a dyn HostedHelp>,
    pub(crate) hosted_pick_invocation: bool,
    /// The major mode of the buffer on screen when the data is gathered:
    /// the buffer a generated buffer is made from, such as the one `*help*`
    /// was opened from, whose mode's keys it lists.
    pub(crate) mode: &'static MajorMode,
}

#[cfg(test)]
impl<'a> SessionData<'a> {
    /// Session data with `log`, the default key bindings and
    /// `fundamental-mode`, for tests.
    pub(crate) fn with_log(log: &'a crate::tui::message_log::MessageLog) -> Self {
        static KEYMAP: std::sync::OnceLock<crate::tui::keymap::Keymap> = std::sync::OnceLock::new();
        Self {
            navigation: None,
            log,
            interaction_statistics: None,
            statistics_generation: None,
            keymap: KEYMAP.get_or_init(crate::tui::keymap::Keymap::document_defaults),
            hosted_help: None,
            hosted_pick_invocation: false,
            mode: &FUNDAMENTAL_MODE,
        }
    }
}

/// How the session makes a generated buffer's text from its data.
pub(crate) trait Generator: Sync {
    /// An optional named command for explicitly refreshing this generated buffer.
    fn refresh_command(&self) -> Option<Name> {
        None
    }

    /// Capture input without formatting. Both opening owners use this request.
    fn request(&self, session: &SessionData) -> GeneratedRequest {
        let hosted = session.hosted_help.map(HostedHelp::snapshot);
        let captured = SessionData {
            hosted_help: hosted.as_ref().map(|host| host as &dyn HostedHelp),
            ..*session
        };
        GeneratedRequest {
            retries: 0,
            input: self.snapshot(&captured),
            content_version: self.version(session),
            navigation: session.navigation.cloned(),
            mode: session.mode,
            hosted,
            picking: session.hosted_pick_invocation,
        }
    }
    /// A number that changes whenever the data the text is made from
    /// changes: a shown buffer is generated again only when it differs from
    /// the one its text was made at. This runs on every pass of the event
    /// loop, so it must be cheap.
    fn version(&self, session: &SessionData) -> u64;

    /// The buffer's text, as its mode reads it: already the mode's
    /// projection, with the literal spans of its free text.
    fn snapshot(&self, session: &SessionData) -> GeneratedInput;

    /// Whether the buffer opens at its end, where the newest data is (as
    /// `*log*` does), rather than at its start.
    fn opens_at_end(&self) -> bool {
        false
    }
}

/// Immutable generated text and its optional filesystem navigation policy.
#[derive(Clone)]
pub(crate) struct GeneratedContent {
    pub(crate) projection: crate::document::Projection<'static>,
    pub(crate) navigation: Option<std::sync::Arc<crate::resource::NavigationContext>>,
}

impl From<crate::document::Projection<'static>> for GeneratedContent {
    fn from(projection: crate::document::Projection<'static>) -> Self {
        Self {
            projection,
            navigation: None,
        }
    }
}

/// A special buffer's text as a tool produced it: the plain text, and the
/// tool's styled rows of it when it styles them.
pub(crate) struct LoadedText {
    pub(crate) plain: Vec<u8>,
    pub(crate) styled: Option<Vec<String>>,
}

struct SpecialBuffer;
struct LauncherBuffer;
struct CommitBuffer;
struct InteractionStatsBuffer;

impl Special for InteractionStatsBuffer {
    fn buffer_name(&self, _path: &Path) -> Option<String> {
        Some("*interaction-stats*".to_owned())
    }

    fn generator(&self) -> Option<&dyn Generator> {
        Some(self)
    }
}

impl Generator for InteractionStatsBuffer {
    fn refresh_command(&self) -> Option<Name> {
        Some(Name::core("interaction-stats-refresh-or-recenter"))
    }

    fn version(&self, session: &SessionData) -> u64 {
        session
            .interaction_statistics
            .map_or_default(|(version, _)| version)
    }

    fn snapshot(&self, session: &SessionData) -> GeneratedInput {
        let projection = session
            .interaction_statistics
            .map(|(_, value)| value.clone());
        let version = session.statistics_generation.map(Generation::capture);
        GeneratedInput::new(version, move |permit| {
            permit.check()?;
            #[cfg(test)]
            assert!(crate::worker::WorkerPermit::current().is_some());
            Ok(projection.as_ref().map_or_else(
                || crate::document::Projection::generated(
                    "* Interaction statistics\nNo snapshot captured. Run M-x interaction-stats to capture one.\n".to_owned(),
                    Vec::new(),
                ),
                |projection| (**projection).clone(),
            ))
        })
    }
}

impl Special for SpecialBuffer {}

impl Special for LauncherBuffer {
    fn buffer_name(&self, _path: &Path) -> Option<String> {
        Some("*files*".to_owned())
    }

    fn transient(&self) -> bool {
        true
    }
}

impl Special for CommitBuffer {
    fn buffer_name(&self, path: &Path) -> Option<String> {
        git_show_location(path).map(|(_, sha)| format!("commit {sha}"))
    }

    fn load(&self, path: &Path, width: usize) -> Option<io::Result<LoadedText>> {
        Some(
            git_show_location(path)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid commit target"))
                .and_then(|(root, revision)| {
                    let permit = crate::worker::WorkerPermit::current()
                        .ok_or_else(|| io::Error::other("commit loading requires a worker"))?;
                    crate::git_resource::show_commit(
                        &permit,
                        root,
                        revision,
                        width,
                        faces::HUNK_HEADER.fg,
                    )
                })
                .map(|(plain, styled)| LoadedText {
                    plain,
                    styled: Some(styled),
                }),
        )
    }
}

pub(crate) static FUNDAMENTAL_MODE: MajorMode = MajorMode {
    name: Name::core("fundamental-mode"),
    label: "Fundamental",
    doc: Some("Raw text, with optional project tags lookup"),
    weak_content_detection: true,
    xref_backends: Some(&[&Ctags]),
    row_projection: Some(&WrappedRows),
    keys: WINDOW_KEYS,
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_OTHER,

        listing: faces::DIRECTORY_ENTRY_OTHER,
    }),
    ..MajorMode::BASE
};

// Icon-only modes share the same raw-text behavior and content-detection policy.
macro_rules! raw_icon_modes {
    ($( $id:ident, $name:literal, $label:literal, $doc:literal, $glyph:literal, $face:ident, $listing:ident; )*) => {
        $(static $id: MajorMode = MajorMode {
            name: Name::core($name),
            label: $label,
            doc: Some($doc),
            parent: Some(&FUNDAMENTAL_MODE),
            weak_content_detection: true,
            icon: Some(Icon { glyph: $glyph, face: faces::$face, listing: faces::$listing }),
            ..MajorMode::BASE
        };)*
    };
}

raw_icon_modes! {
    NIX_MODE, "nix-mode", "Nix", "Nix file as raw text", "", MODELINE_ICON_NIX, DIRECTORY_ENTRY_NIX;
    MAKEFILE_MODE, "makefile-mode", "Makefile", "Makefile file as raw text", "", MODELINE_ICON_MAKEFILE, DIRECTORY_ENTRY_MAKEFILE;
    LOCK_MODE, "lock-mode", "Lock", "Lock file as raw text", "", MODELINE_ICON_LOCK, DIRECTORY_ENTRY_LOCK;
    LICENSE_MODE, "license-mode", "License", "License file as raw text", "", MODELINE_ICON_LICENSE, DIRECTORY_ENTRY_LICENSE;
    IMAGE_MODE, "image-mode", "Image", "Image file as raw text", "", MODELINE_ICON_IMAGE, DIRECTORY_ENTRY_IMAGE;
    ARCHIVE_MODE, "archive-mode", "Archive", "Archive file as raw text", "", MODELINE_ICON_ARCHIVE, DIRECTORY_ENTRY_ARCHIVE;
    PDF_MODE, "pdf-mode", "PDF", "PDF file as raw text", "", MODELINE_ICON_PDF, DIRECTORY_ENTRY_PDF;
    DOCKERFILE_MODE, "dockerfile-mode", "Dockerfile", "Dockerfile file as raw text", "󰡨", MODELINE_ICON_DOCKERFILE, DIRECTORY_ENTRY_DOCKERFILE;
    CSS_MODE, "css-mode", "CSS", "CSS file as raw text", "", MODELINE_ICON_CSS, DIRECTORY_ENTRY_CSS;
    HTML_MODE, "html-mode", "HTML", "HTML file as raw text", "", MODELINE_ICON_HTML, DIRECTORY_ENTRY_HTML;
    CPP_MODE, "cpp-mode", "C++", "C++ file as raw text", "", MODELINE_ICON_CPP, DIRECTORY_ENTRY_CPP;
    GO_MODULE_MODE, "go-module-mode", "Go module", "Go module file as raw text", "", MODELINE_ICON_GO, DIRECTORY_ENTRY_GO;
}

// Modes highlighted by a bundled bat syntax, with no outline grammar. The
// explicit syntax highlights a file found by its content as well as by name.
macro_rules! syntax_modes {
    ($( $id:ident, $name:literal, $label:literal, $syntax:literal, $parent:ident, $glyph:literal, $face:ident, $listing:ident; )*) => {
        $(pub(crate) static $id: MajorMode = MajorMode {
            name: Name::core($name),
            label: $label,
            doc: Some(concat!($label, " source, highlighted by its bundled syntax")),
            parent: Some(&$parent),
            highlight: Some(&SyntaxHighlight($syntax)),
            icon: Some(Icon { glyph: $glyph, face: faces::$face, listing: faces::$listing }),
            ..MajorMode::BASE
        };)*
    };
}

syntax_modes! {
    XML_MODE, "xml-mode", "XML", "XML", TEXT_MODE, "󰗀", MODELINE_ICON_XML, DIRECTORY_ENTRY_XML;
    PERL_MODE, "perl-mode", "Perl", "Perl", PROG_MODE, "", MODELINE_ICON_PERL, DIRECTORY_ENTRY_PERL;
    RUBY_MODE, "ruby-mode", "Ruby", "Ruby", PROG_MODE, "", MODELINE_ICON_RUBY, DIRECTORY_ENTRY_RUBY;
    LUA_MODE, "lua-mode", "Lua", "Lua", PROG_MODE, "", MODELINE_ICON_LUA, DIRECTORY_ENTRY_LUA;
    PHP_MODE, "php-mode", "PHP", "PHP", PROG_MODE, "", MODELINE_ICON_PHP, DIRECTORY_ENTRY_PHP;
    JAVA_MODE, "java-mode", "Java", "Java", PROG_MODE, "", MODELINE_ICON_JAVA, DIRECTORY_ENTRY_JAVA;
    CSHARP_MODE, "csharp-mode", "C#", "C#", PROG_MODE, "󰌛", MODELINE_ICON_CSHARP, DIRECTORY_ENTRY_CSHARP;
    ELIXIR_MODE, "elixir-mode", "Elixir", "Elixir", PROG_MODE, "", MODELINE_ICON_ELIXIR, DIRECTORY_ENTRY_ELIXIR;
    HEEX_MODE, "heex-mode", "HEEx", "HTML (EEx)", PROG_MODE, "", MODELINE_ICON_ELIXIR, DIRECTORY_ENTRY_ELIXIR;
    TCL_MODE, "tcl-mode", "Tcl", "Tcl", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    AWK_MODE, "awk-mode", "AWK", "AWK", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SCHEME_MODE, "scheme-mode", "Scheme", "Lisp", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    LISP_MODE, "lisp-mode", "Lisp", "Lisp", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    CMAKE_MODE, "cmake-mode", "CMake", "CMake", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    FORTRAN_MODE, "fortran-mode", "Fortran", "Fortran (Fixed Form)", PROG_MODE, "󱈚", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    F90_MODE, "f90-mode", "F90", "Fortran (Modern)", PROG_MODE, "󱈚", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    PASCAL_MODE, "pascal-mode", "Pascal", "Pascal", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    ASM_MODE, "asm-mode", "Assembly", "x86_64 Assembly", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    DIFF_MODE, "diff-mode", "Diff", "Diff", FUNDAMENTAL_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    RST_MODE, "rst-mode", "reST", "reStructuredText", TEXT_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    BAT_MODE, "bat-mode", "Batch", "Batch File", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    BIBTEX_MODE, "bibtex-mode", "BibTeX", "BibTeX", TEXT_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    NROFF_MODE, "nroff-mode", "Nroff", "Groff/troff", TEXT_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    VHDL_MODE, "vhdl-mode", "VHDL", "VHDL", PROG_MODE, "󰘚", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    VERILOG_MODE, "verilog-mode", "Verilog", "Verilog", PROG_MODE, "󰘚", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    ZIG_MODE, "zig-mode", "Zig", "Zig", PROG_MODE, "", MODELINE_ICON_ZIG, DIRECTORY_ENTRY_ZIG;
    KOTLIN_MODE, "kotlin-mode", "Kotlin", "Kotlin", PROG_MODE, "", MODELINE_ICON_KOTLIN, DIRECTORY_ENTRY_KOTLIN;
    SWIFT_MODE, "swift-mode", "Swift", "Swift", PROG_MODE, "", MODELINE_ICON_SWIFT, DIRECTORY_ENTRY_SWIFT;
    SCALA_MODE, "scala-mode", "Scala", "Scala", PROG_MODE, "", MODELINE_ICON_SCALA, DIRECTORY_ENTRY_SCALA;
    DART_MODE, "dart-mode", "Dart", "Dart", PROG_MODE, "", MODELINE_ICON_DART, DIRECTORY_ENTRY_DART;
    JULIA_MODE, "julia-mode", "Julia", "Julia", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    OCAML_MODE, "ocaml-mode", "OCaml", "OCaml", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    FSHARP_MODE, "fsharp-mode", "F#", "F#", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    ERLANG_MODE, "erlang-mode", "Erlang", "Erlang", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    CLOJURE_MODE, "clojure-mode", "Clojure", "Clojure", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    ELM_MODE, "elm-mode", "Elm", "Elm", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    NIM_MODE, "nim-mode", "Nim", "Nim", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    CRYSTAL_MODE, "crystal-mode", "Crystal", "Crystal", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    R_MODE, "r-mode", "R", "R", PROG_MODE, "󰟔", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    GROOVY_MODE, "groovy-mode", "Groovy", "Groovy", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    TERRAFORM_MODE, "terraform-mode", "Terraform", "Terraform", PROG_MODE, "󱁢", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    PROTOBUF_MODE, "protobuf-mode", "Protobuf", "Protocol Buffer", PROG_MODE, "󰿘", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    GRAPHQL_MODE, "graphql-mode", "GraphQL", "GraphQL", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SOLIDITY_MODE, "solidity-mode", "Solidity", "Solidity", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SVELTE_MODE, "svelte-mode", "Svelte", "Svelte", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    VUE_MODE, "vue-mode", "Vue", "Vue Component", PROG_MODE, "󰡄", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    POWERSHELL_MODE, "powershell-mode", "PowerShell", "PowerShell", PROG_MODE, "󰨊", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    FISH_MODE, "fish-mode", "Fish", "Fish", PROG_MODE, "󰈺", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    TYPST_MODE, "typst-mode", "Typst", "Typst", TEXT_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SASS_MODE, "sass-mode", "Sass", "Sass", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    COFFEE_MODE, "coffee-mode", "CoffeeScript", "CoffeeScript", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    D_MODE, "d-mode", "D", "D", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    PUPPET_MODE, "puppet-mode", "Puppet", "Puppet", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    RACKET_MODE, "racket-mode", "Racket", "Racket", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    GLSL_MODE, "glsl-mode", "GLSL", "GLSL", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    WGSL_MODE, "wgsl-mode", "WGSL", "WGSL", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    JSONNET_MODE, "jsonnet-mode", "Jsonnet", "jsonnet", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    CYTHON_MODE, "cython-mode", "Cython", "Python", PROG_MODE, "", MODELINE_ICON_PYTHON, DIRECTORY_ENTRY_PYTHON;
    STARLARK_MODE, "starlark-mode", "Starlark", "Python", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
    SNAKEMAKE_MODE, "snakemake-mode", "Snakemake", "Python", PROG_MODE, "", MODELINE_ICON_PYTHON, DIRECTORY_ENTRY_PYTHON;
    XONSH_MODE, "xonsh-mode", "Xonsh", "Python", PROG_MODE, "", MODELINE_ICON_PYTHON, DIRECTORY_ENTRY_PYTHON;
    ODIN_MODE, "odin-mode", "Odin", "Odin", PROG_MODE, "", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
}

pub(crate) static TEXT_MODE: MajorMode = MajorMode {
    name: Name::core("text-mode"),
    label: "Text",
    doc: Some("Raw text, as prose"),
    weak_content_detection: true,
    parent: Some(&FUNDAMENTAL_MODE),
    comment_links: Some(&CommonCommentLinks),
    ..MajorMode::BASE
};

pub(crate) static YAML_MODE: MajorMode = MajorMode {
    name: Name::core("yaml-mode"),
    label: "YAML",
    doc: Some("YAML source with embedded literal-block highlighting"),
    parent: Some(&FUNDAMENTAL_MODE),
    highlight: Some(&yaml::YamlHighlight),
    comment_links: Some(&CommonCommentLinks),
    ..MajorMode::BASE
};

pub(crate) static CONF_MODE: MajorMode = MajorMode {
    name: Name::core("conf-mode"),
    label: "Config",
    doc: Some("Configuration text with format-specific or generic highlighting"),
    weak_content_detection: true,
    parent: Some(&FUNDAMENTAL_MODE),
    highlight: Some(&ConfigHighlight),
    comment_links: Some(&CommonCommentLinks),
    ..MajorMode::BASE
};

/// The outline and document commands of Org and Markdown.
static OUTLINE_COMMANDS: &[Name] = &[
    Name::core("org-cycle"),
    Name::core("org-shifttab"),
    Name::core("org-link-preview-mode"),
    Name::core("org-toggle-level-numbers"),
    Name::core("set-fill-column"),
    Name::core("fill-column-reset"),
];

/// Org's own commands, inherited by the generated Org buffers.
static ORG_COMMANDS: &[Name] = &[
    Name::core("toggle-drawers"),
    Name::core("org-cycle-keyword-markers"),
    Name::core("outline-toggle-ids"),
    Name::core("survey-mode"),
];

/// The base of the outline document modes, Org and Markdown, as Emacs's
/// `org-mode` derives from `outline-mode`. It owns their shared commands;
/// with no doc it is not a command, and its keys stay with Org and Markdown.
pub(crate) static OUTLINE_MODE: MajorMode = MajorMode {
    name: Name::core("outline-mode"),
    label: "Outline",
    parent: Some(&TEXT_MODE),
    commands: OUTLINE_COMMANDS,
    ..MajorMode::BASE
};

pub(crate) static ORG_MODE: MajorMode = MajorMode {
    name: Name::core("org-mode"),
    label: "Org",
    doc: Some("Org outline: headings, folds, links and rendered markup"),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_ORG,

        listing: faces::DIRECTORY_ENTRY_ORG,
    }),
    parent: Some(&OUTLINE_MODE),
    keys: &ORG_KEYS,
    commands: ORG_COMMANDS,
    document: Some(&crate::document::OrgDocument),
    elements: Some(&OrgElements),
    preparation: Some(&crate::query::Preparation),
    query_blocks: Some(&crate::query::OrgQueries),
    query_entries: Some(&crate::query::OrgQueries),
    survey: Some(&OrgSurvey),
    ..MajorMode::BASE
};

pub(crate) static MARKDOWN_MODE: MajorMode = MajorMode {
    name: Name::core("markdown-mode"),
    label: "Markdown",
    doc: Some("Markdown shown as an outline, like Org"),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_MARKDOWN,

        listing: faces::DIRECTORY_ENTRY_MARKDOWN,
    }),
    parent: Some(&OUTLINE_MODE),
    keys: OUTLINE_KEYS,
    document: Some(&crate::document::MarkdownDocument),
    elements: Some(&OrgElements),
    ..MajorMode::BASE
};

pub(crate) static PROG_MODE: MajorMode = MajorMode {
    name: Name::core("prog-mode"),
    label: "Prog",
    doc: Some("Raw text as a program in no particular language"),
    row_projection: Some(&WrappedRows),
    xref_backends: Some(&[&Locals, &Lsp, &DumbJump, &Ctags]),
    parent: Some(&FUNDAMENTAL_MODE),
    comment_links: Some(&CommonCommentLinks),
    ..MajorMode::BASE
};

static RUST_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/rust.scm"));
static PYTHON_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/python.scm"));
static JS_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/javascript.scm"));
static TYPESCRIPT_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/typescript.scm"));
static TSX_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/typescript.scm"));
static GO_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/go.scm"));
static ELISP_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/elisp.scm"));

static RUST_GRAMMAR: Grammar = Grammar::new("rust", || tree_sitter_rust::LANGUAGE.into());
pub(crate) static RUST_MODE: MajorMode = MajorMode {
    name: Name::core("rust-mode"),
    label: "Rust",
    doc: Some("Rust source with its symbol outline"),
    definition_rules: Some(&definition_rules::RUST),
    highlight: Some(&TreeHighlight {
        syntax: "Rust",
        full_pass: true,
        typed_rows: true,
        colour: &RUST_COLOUR,
    }),
    grammar: Some(&RUST_GRAMMAR),
    symbols: Some(&TreeOutline {
        grammar: &RUST_GRAMMAR,
        outline: source_outline::rust_declarations,
        by_piece: true,
        nesting: Some(source_outline::rust_nesting),
    }),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_RUST,

        listing: faces::DIRECTORY_ENTRY_RUST,
    }),
    locals: Some(&RUST_LOCALS),
    language_server: Some(&RUST_LANGUAGE_SERVER),
    tags: Some(&RUST_TAGS),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static PYTHON_GRAMMAR: Grammar = Grammar::new("python", || tree_sitter_python::LANGUAGE.into());
pub(crate) static PYTHON_MODE: MajorMode = MajorMode {
    name: Name::core("python-mode"),
    label: "Python",
    highlight: Some(&TreeHighlight {
        syntax: "Python",
        full_pass: false,
        typed_rows: false,
        colour: &PYTHON_COLOUR,
    }),
    doc: Some("Python source with its symbol outline"),
    definition_rules: Some(&definition_rules::PYTHON),
    grammar: Some(&PYTHON_GRAMMAR),
    symbols: Some(&TreeOutline {
        grammar: &PYTHON_GRAMMAR,
        outline: source_outline::declarations,
        by_piece: true,
        nesting: None,
    }),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_PYTHON,

        listing: faces::DIRECTORY_ENTRY_PYTHON,
    }),
    locals: Some(&PYTHON_LOCALS),
    tags: Some(&PYTHON_TAGS),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static JS_GRAMMAR: Grammar = Grammar::new("javascript", || tree_sitter_javascript::LANGUAGE.into());
pub(crate) static JS_MODE: MajorMode = MajorMode {
    name: Name::core("js-mode"),
    label: "JavaScript",
    highlight: Some(&SyntaxHighlight("js")),
    doc: Some("JavaScript source with its symbol outline"),
    definition_rules: Some(&definition_rules::SCRIPT),
    grammar: Some(&JS_GRAMMAR),
    symbols: Some(&TreeOutline {
        grammar: &JS_GRAMMAR,
        outline: source_outline::declarations,
        by_piece: true,
        nesting: None,
    }),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_JAVASCRIPT,

        listing: faces::DIRECTORY_ENTRY_JAVASCRIPT,
    }),
    locals: Some(&JS_LOCALS),
    symbol_chars: Some("$"),
    tags: Some(&JS_TAGS),
    xref_family: Some(&JS_MODE),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

/// JavaScript modules, which differ from `js-mode` only in highlighting.
pub(crate) static JS_MODULE_MODE: MajorMode = MajorMode {
    name: Name::core("js-module-mode"),
    label: "JS Module",
    doc: Some("JavaScript module source (.mjs highlighting)"),
    highlight: Some(&ModuleHighlight),
    parent: Some(&JS_MODE),
    ..MajorMode::BASE
};

static TYPESCRIPT_GRAMMAR: Grammar = Grammar::new("typescript", || {
    tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
});
pub(crate) static TYPESCRIPT_MODE: MajorMode = MajorMode {
    name: Name::core("typescript-mode"),
    label: "TypeScript",
    highlight: Some(&SyntaxHighlight("TypeScript")),
    doc: Some("TypeScript source with its symbol outline"),
    definition_rules: Some(&definition_rules::SCRIPT),
    grammar: Some(&TYPESCRIPT_GRAMMAR),
    symbols: Some(&TreeOutline {
        grammar: &TYPESCRIPT_GRAMMAR,
        outline: source_outline::declarations,
        by_piece: true,
        nesting: None,
    }),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_TYPESCRIPT,

        listing: faces::DIRECTORY_ENTRY_TYPESCRIPT,
    }),
    locals: Some(&TYPESCRIPT_LOCALS),
    symbol_chars: Some("$"),
    tags: Some(&TYPESCRIPT_TAGS),
    xref_family: Some(&TYPESCRIPT_MODE),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static TSX_GRAMMAR: Grammar = Grammar::new("tsx", || tree_sitter_typescript::LANGUAGE_TSX.into());
pub(crate) static TSX_MODE: MajorMode = MajorMode {
    name: Name::core("tsx-mode"),
    label: "TSX",
    highlight: Some(&SyntaxHighlight("tsx")),
    doc: Some("TypeScript JSX source with its symbol outline"),
    grammar: Some(&TSX_GRAMMAR),
    symbols: Some(&TreeOutline {
        grammar: &TSX_GRAMMAR,
        outline: source_outline::declarations,
        by_piece: true,
        nesting: None,
    }),
    locals: Some(&TSX_LOCALS),
    tags: Some(&TSX_TAGS),
    parent: Some(&TYPESCRIPT_MODE),
    ..MajorMode::BASE
};

static GO_GRAMMAR: Grammar = Grammar::new("go", || tree_sitter_go::LANGUAGE.into());
pub(crate) static GO_MODE: MajorMode = MajorMode {
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_GO,
        listing: faces::DIRECTORY_ENTRY_GO,
    }),
    name: Name::core("go-mode"),
    label: "Go",
    highlight: Some(&TreeHighlight {
        syntax: "Go",
        full_pass: false,
        typed_rows: false,
        colour: &GO_COLOUR,
    }),
    doc: Some("Go source with its symbol outline"),
    definition_rules: Some(&definition_rules::GO),
    grammar: Some(&GO_GRAMMAR),
    symbols: Some(&TreeOutline {
        grammar: &GO_GRAMMAR,
        outline: source_outline::declarations,
        by_piece: true,
        nesting: None,
    }),
    locals: Some(&GO_LOCALS),
    tags: Some(&GO_TAGS),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static C_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/c.scm"));
static C_GRAMMAR: Grammar = Grammar::new("c", || tree_sitter_c::LANGUAGE.into());
pub(crate) static C_MODE: MajorMode = MajorMode {
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_C,
        listing: faces::DIRECTORY_ENTRY_C,
    }),
    name: Name::core("c-mode"),
    label: "C",
    highlight: Some(&SyntaxHighlight("C")),
    doc: Some("C source with its symbol outline"),
    grammar: Some(&C_GRAMMAR),
    symbols: Some(&TagsOutline::new(&C_GRAMMAR, &C_TAGS)),
    tags: Some(&C_TAGS),
    definition_rules: Some(&definition_rules::C),
    locals: Some(&C_LOCALS),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static BASH_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/bash.scm"));
static BASH_GRAMMAR: Grammar = Grammar::new("bash", || tree_sitter_bash::LANGUAGE.into());
pub(crate) static BASH_MODE: MajorMode = MajorMode {
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_BASH,
        listing: faces::DIRECTORY_ENTRY_BASH,
    }),
    name: Name::core("bash-mode"),
    label: "Bash",
    highlight: Some(&SyntaxHighlight("bash")),
    doc: Some("Bash source with its symbol outline"),
    grammar: Some(&BASH_GRAMMAR),
    symbols: Some(&TagsOutline::new(&BASH_GRAMMAR, &BASH_TAGS)),
    tags: Some(&BASH_TAGS),
    definition_rules: Some(&definition_rules::BASH),
    locals: Some(&BASH_LOCALS),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static SQL_TAGS: TagsGrammar = TagsGrammar::with_name_delimiters(
    include_str!("xref/tags/sql.scm"),
    &[("\"", "\""), ("`", "`"), ("[", "]")],
);
static SQL_GRAMMAR: Grammar = Grammar::new("sql", || tree_sitter_sequel::LANGUAGE.into());
pub(crate) static SQL_MODE: MajorMode = MajorMode {
    name: Name::core("sql-mode"),
    label: "SQL",
    highlight: Some(&SyntaxHighlight("SQL")),
    doc: Some("SQL source with its symbol outline"),
    grammar: Some(&SQL_GRAMMAR),
    symbols: Some(&TagsOutline::new(&SQL_GRAMMAR, &SQL_TAGS)),
    tags: Some(&SQL_TAGS),
    definition_rules: Some(&definition_rules::SQL),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static HASKELL_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/haskell.scm"));
static HASKELL_GRAMMAR: Grammar = Grammar::new("haskell", || tree_sitter_haskell::LANGUAGE.into());
pub(crate) static HASKELL_MODE: MajorMode = MajorMode {
    name: Name::core("haskell-mode"),
    label: "Haskell",
    highlight: Some(&SyntaxHighlight("Haskell")),
    doc: Some("Haskell source with its symbol outline"),
    grammar: Some(&HASKELL_GRAMMAR),
    symbols: Some(&TagsOutline::new(&HASKELL_GRAMMAR, &HASKELL_TAGS)),
    tags: Some(&HASKELL_TAGS),
    definition_rules: Some(&definition_rules::HASKELL),
    symbol_chars: Some("'"),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static LEAN_TAGS: TagsGrammar =
    TagsGrammar::with_name_delimiters(include_str!("xref/tags/lean.scm"), &[("«", "»")]);
static LEAN_GRAMMAR: Grammar = Grammar::new("lean", || tree_sitter_lean4::LANGUAGE.into());
pub(crate) static LEAN_MODE: MajorMode = MajorMode {
    name: Name::core("lean-mode"),
    label: "Lean",
    highlight: Some(&SyntaxHighlight("Lean")),
    doc: Some("Lean source with its symbol outline"),
    grammar: Some(&LEAN_GRAMMAR),
    symbols: Some(&TagsOutline::new(&LEAN_GRAMMAR, &LEAN_TAGS)),
    tags: Some(&LEAN_TAGS),
    definition_rules: Some(&definition_rules::LEAN),
    locals: Some(&LEAN_LOCALS),
    symbol_chars: Some("'"),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static NUSHELL_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/nushell.scm"));
static NUSHELL_GRAMMAR: Grammar = Grammar::new("nu", || tree_sitter_nu::LANGUAGE.into());
pub(crate) static NUSHELL_MODE: MajorMode = MajorMode {
    name: Name::core("nushell-mode"),
    label: "Nushell",
    // The shipped syntax pack has no Nushell grammar. Select plain explicitly
    // so both the viewer and Bat's CLI adapter ignore misleading filenames.
    highlight: Some(&SyntaxHighlight("Plain Text")),
    doc: Some("Nushell source with its symbol outline"),
    grammar: Some(&NUSHELL_GRAMMAR),
    symbols: Some(&TagsOutline::new(&NUSHELL_GRAMMAR, &NUSHELL_TAGS)),
    tags: Some(&NUSHELL_TAGS),
    definition_rules: Some(&definition_rules::NUSHELL),
    locals: Some(&NUSHELL_LOCALS),
    symbol_chars: Some("-"),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static LATEX_TAGS: TagsGrammar =
    TagsGrammar::with_name_delimiters(include_str!("xref/tags/latex.scm"), &[("{", "}")]);
static LATEX_GRAMMAR: Grammar = Grammar::new("latex", || tree_sitter_latex::LANGUAGE.into());
pub(crate) static LATEX_MODE: MajorMode = MajorMode {
    name: Name::core("latex-mode"),
    label: "LaTeX",
    highlight: Some(&SyntaxHighlight("LaTeX")),
    doc: Some("LaTeX source with its symbol outline"),
    grammar: Some(&LATEX_GRAMMAR),
    symbols: Some(&TagsOutline::new(&LATEX_GRAMMAR, &LATEX_TAGS)),
    tags: Some(&LATEX_TAGS),
    definition_rules: Some(&definition_rules::LATEX),
    symbol_chars: Some("\\:-"),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static JSON_GRAMMAR: Grammar = Grammar::new("json", || tree_sitter_json::LANGUAGE.into());
pub(crate) static JSON_MODE: MajorMode = MajorMode {
    name: Name::core("json-mode"),
    label: "JSON",
    highlight: Some(&SyntaxHighlight("JSON")),
    doc: Some("JSON data with its key outline"),
    grammar: Some(&JSON_GRAMMAR),
    symbols: Some(&TreeOutline {
        grammar: &JSON_GRAMMAR,
        outline: source_outline::json_outline,
        by_piece: false,
        nesting: None,
    }),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_JSON,

        listing: faces::DIRECTORY_ENTRY_JSON,
    }),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static TOML_GRAMMAR: Grammar = Grammar::new("toml", || tree_sitter_toml_ng::LANGUAGE.into());
pub(crate) static TOML_MODE: MajorMode = MajorMode {
    name: Name::core("toml-mode"),
    label: "TOML",
    highlight: Some(&SyntaxHighlight("TOML")),
    doc: Some("TOML data with its table outline"),
    grammar: Some(&TOML_GRAMMAR),
    symbols: Some(&TreeOutline {
        grammar: &TOML_GRAMMAR,
        outline: source_outline::toml_outline,
        by_piece: false,
        nesting: None,
    }),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_TOML,

        listing: faces::DIRECTORY_ENTRY_TOML,
    }),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static EMACS_LISP_GRAMMAR: Grammar = Grammar::new("elisp", || tree_sitter_elisp::LANGUAGE.into());
pub(crate) static EMACS_LISP_MODE: MajorMode = MajorMode {
    name: Name::core("emacs-lisp-mode"),
    label: "ELisp",
    doc: Some("Emacs Lisp source with its definition outline"),
    definition_rules: Some(&definition_rules::EMACS_LISP),
    highlight: Some(&ElispHighlight),
    grammar: Some(&EMACS_LISP_GRAMMAR),
    symbols: Some(&TreeOutline {
        grammar: &EMACS_LISP_GRAMMAR,
        outline: source_outline::elisp_outline,
        by_piece: false,
        nesting: None,
    }),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_ELISP,

        listing: faces::DIRECTORY_ENTRY_ELISP,
    }),
    locals: Some(&ELISP_LOCALS),
    symbol_chars: Some("-+*/<>=!?$%&:^~"),
    tags: Some(&ELISP_TAGS),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

/// Buffers the session makes rather than files the user edits.
pub(crate) static SPECIAL_MODE: MajorMode = MajorMode {
    name: Name::core("special-mode"),
    label: "Special",
    row_projection: Some(&ClippedRows),
    parent: Some(&FUNDAMENTAL_MODE),
    special: Some(&SpecialBuffer),
    ..MajorMode::BASE
};

/// `*log*`: the session's messages as Org text.
pub(crate) static LOG_MODE: MajorMode = MajorMode {
    name: Name::core("log-mode"),
    label: "Log",
    icon: Some(Icon {
        glyph: "󰍩",
        face: faces::MODELINE_ICON_OTHER,

        listing: faces::DIRECTORY_ENTRY_OTHER,
    }),
    parent: Some(&ORG_MODE),
    keys: CLOSE_KEYS,
    keyword_faces: Some(&crate::render::LogLevelFaces),
    special: Some(&crate::tui::message_log::LogBuffer),
    ..MajorMode::BASE
};

/// `*help*`: every key binding, as Org text.
pub(crate) static HELP_MODE: MajorMode = MajorMode {
    name: Name::core("help-mode"),
    label: "Help",
    icon: Some(Icon {
        glyph: "󰋖",
        face: faces::MODELINE_ICON_OTHER,

        listing: faces::DIRECTORY_ENTRY_OTHER,
    }),
    parent: Some(&ORG_MODE),
    keys: CLOSE_KEYS,
    special: Some(&crate::tui::help::HelpBuffer),
    ..MajorMode::BASE
};

/// Explicitly refreshed, frozen interaction statistics rendered as ordinary Org.
pub(crate) static INTERACTION_STATS_MODE: MajorMode = MajorMode {
    name: Name::core("interaction-stats-mode"),
    label: "Interaction statistics",
    parent: Some(&ORG_MODE),
    commands: &[Name::core("interaction-stats-refresh-or-recenter")],
    keys: &[
        ("m", core("interaction-stats-memory-sampling-start")),
        ("M", core("interaction-stats-memory-sampling-stop")),
        ("RET", core("inspect-action")),
        ("ESC", core("kill-buffer")),
        ("C-g", core("kill-buffer")),
    ],
    actions: Some(&GeneratedActionFacts),
    special: Some(&InteractionStatsBuffer),
    ..MajorMode::BASE
};

/// Generated inspection content uses the same action facts and ordinary Org UI.
pub(crate) fn inspection_document(
    projection: crate::document::Projection<'static>,
) -> Result<crate::document::OutlineDocument, String> {
    crate::document::OutlineDocument::from_projection(&INSPECTION_MODE, projection)
}

pub(crate) static INSPECTION_MODE: MajorMode = MajorMode {
    name: Name::core("inspection-mode"),
    label: "Inspection",
    special: Some(&SpecialBuffer),
    parent: Some(&ORG_MODE),
    actions: Some(&GeneratedActionFacts),
    keys: &[
        ("RET", core("inspect-action")),
        ("q", core("kill-buffer")),
        ("C-g", core("kill-buffer")),
    ],
    ..MajorMode::BASE
};

/// `*files*`: the inert CLI shell replaced by the directory entry launcher.
pub(crate) static FILES_MODE: MajorMode = MajorMode {
    name: Name::core("files-mode"),
    label: "Files",
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_OTHER,

        listing: faces::DIRECTORY_ENTRY_OTHER,
    }),
    parent: Some(&ORG_MODE),
    special: Some(&LauncherBuffer),
    ..MajorMode::BASE
};

/// A retained directory overview with Orderless search and auxiliary preview.
pub(crate) static DIRECTORY_MODE: MajorMode = MajorMode {
    name: Name::core("directory-mode"),
    label: "Directory",
    close_on_departure: true,
    icon: Some(Icon {
        glyph: "󰉋",
        face: faces::LINK,

        listing: faces::DIRECTORY_ENTRY_DIRECTORY,
    }),
    doc: Some("Browse a directory tree with Orderless search and file or directory preview."),
    parent: Some(&SPECIAL_MODE),
    // The generic document facade supplies the retained provider; directory
    // entries own the visible rows without inheriting Org commands or queries.
    document: Some(&crate::document::OrgDocument),
    entries: Some(&crate::directory::DirectorySource),
    // The listing's commands, selection mode, and a `pere pick`
    // invocation's acceptance (a single pick has no selection).
    commands: &[
        Name::core("directory-search"),
        Name::core("directory-next-match"),
        Name::core("directory-previous-match"),
        Name::core("directory-parent"),
        Name::core("directory-refresh"),
        Name::core("directory-toggle-hidden"),
        Name::core("directory-toggle-ignore"),
        Name::core("directory-search-select-or-accept-row"),
        Name::core("picker-mode"),
        Name::core("picker-accept"),
        Name::core("picker-cancel"),
    ],
    keys: &[
        (
            "<directory-row> <down-mouse-1>",
            core("directory-search-select-or-accept-row"),
        ),
        ("<directory-row> <wheel-up>", core("menu-previous")),
        ("<directory-row> <wheel-down>", core("menu-next")),
        ("C-s", core("directory-next-match")),
        ("C-r", core("directory-previous-match")),
        ("ESC", core("bury-buffer")),
        ("C-g", core("bury-buffer")),
        ("RET", core("menu-accept")),
        ("<down>", core("menu-next")),
        ("<up>", core("menu-previous")),
        ("C-l", core("directory-parent")),
        ("M-h", core("directory-toggle-hidden")),
        ("M-i", core("directory-toggle-ignore")),
    ],
    ..MajorMode::BASE
};

/// A commit shown through `git show`.
pub(crate) static GIT_SHOW_MODE: MajorMode = MajorMode {
    name: Name::core("git-show-mode"),
    label: "Commit",
    parent: Some(&SPECIAL_MODE),
    special: Some(&CommitBuffer),
    symbols: Some(&CommitOutline),
    ..MajorMode::BASE
};

/// A second generated buffer, for tests of the generic generated-buffer
/// code: its text tallies the session's messages.
#[cfg(test)]
static TALLY_MODE: MajorMode = MajorMode {
    name: Name::core("tally-mode"),
    label: "Tally",
    parent: Some(&ORG_MODE),
    special: Some(&TallyBuffer),
    ..MajorMode::BASE
};

/// The virtual path of the test-only tally buffer.
#[cfg(test)]
pub(crate) const TALLY_PATH: &str = "*tally*.org";

#[cfg(test)]
struct TallyBuffer;

#[cfg(test)]
impl Special for TallyBuffer {
    fn buffer_name(&self, _path: &Path) -> Option<String> {
        Some("*tally*".to_owned())
    }

    fn generator(&self) -> Option<&dyn Generator> {
        Some(self)
    }
}

#[cfg(test)]
impl Generator for TallyBuffer {
    fn version(&self, session: &SessionData) -> u64 {
        session.log.generation()
    }

    fn snapshot(&self, session: &SessionData) -> GeneratedInput {
        let count = session.log.entry_count();
        GeneratedInput::new(Some(session.log.input_version()), move |_| {
            assert!(crate::worker::WorkerPermit::current().is_some());
            Ok(crate::document::Projection::generated(
                format!("* Tally\n{count} messages\n"),
                Vec::new(),
            ))
        })
    }
}

/// The mode the directory keys below enter, for `*help*`'s listing of them.
pub(crate) const DIRECTORY_LISTING: &MajorMode = &DIRECTORY_MODE;

/// The global keys that enter a major mode, as loader data: each binds the
/// command named as the mode is.
pub(crate) const COMMAND_BINDINGS: &[KeyBinding] = &[
    ("x f", core("directory-mode")),
    ("C-x C-f", core("directory-mode")),
    ("x d", core("directory-mode")),
];

/// Every major mode, as the keymap binds their maps.
pub(crate) static MODES: &[&MajorMode] = &[
    &FUNDAMENTAL_MODE,
    &NIX_MODE,
    &MAKEFILE_MODE,
    &LOCK_MODE,
    &LICENSE_MODE,
    &IMAGE_MODE,
    &ARCHIVE_MODE,
    &PDF_MODE,
    &DOCKERFILE_MODE,
    &CSS_MODE,
    &HTML_MODE,
    &CPP_MODE,
    &GO_MODULE_MODE,
    &TEXT_MODE,
    &OUTLINE_MODE,
    &YAML_MODE,
    &CONF_MODE,
    &ORG_MODE,
    &MARKDOWN_MODE,
    &PROG_MODE,
    &RUST_MODE,
    &PYTHON_MODE,
    &JS_MODE,
    &JS_MODULE_MODE,
    &TYPESCRIPT_MODE,
    &TSX_MODE,
    &GO_MODE,
    &C_MODE,
    &BASH_MODE,
    &SQL_MODE,
    &HASKELL_MODE,
    &LEAN_MODE,
    &NUSHELL_MODE,
    &LATEX_MODE,
    &JSON_MODE,
    &TOML_MODE,
    &EMACS_LISP_MODE,
    &SPECIAL_MODE,
    &LOG_MODE,
    &HELP_MODE,
    &INTERACTION_STATS_MODE,
    &INSPECTION_MODE,
    &FILES_MODE,
    &DIRECTORY_MODE,
    &GIT_SHOW_MODE,
    &XML_MODE,
    &PERL_MODE,
    &RUBY_MODE,
    &LUA_MODE,
    &PHP_MODE,
    &JAVA_MODE,
    &CSHARP_MODE,
    &ELIXIR_MODE,
    &HEEX_MODE,
    &TCL_MODE,
    &AWK_MODE,
    &SCHEME_MODE,
    &LISP_MODE,
    &CMAKE_MODE,
    &FORTRAN_MODE,
    &F90_MODE,
    &PASCAL_MODE,
    &ASM_MODE,
    &DIFF_MODE,
    &RST_MODE,
    &BAT_MODE,
    &BIBTEX_MODE,
    &NROFF_MODE,
    &VHDL_MODE,
    &VERILOG_MODE,
    &ZIG_MODE,
    &KOTLIN_MODE,
    &SWIFT_MODE,
    &SCALA_MODE,
    &DART_MODE,
    &JULIA_MODE,
    &OCAML_MODE,
    &FSHARP_MODE,
    &ERLANG_MODE,
    &CLOJURE_MODE,
    &ELM_MODE,
    &NIM_MODE,
    &CRYSTAL_MODE,
    &R_MODE,
    &GROOVY_MODE,
    &TERRAFORM_MODE,
    &PROTOBUF_MODE,
    &GRAPHQL_MODE,
    &SOLIDITY_MODE,
    &SVELTE_MODE,
    &VUE_MODE,
    &POWERSHELL_MODE,
    &FISH_MODE,
    &TYPST_MODE,
    &SASS_MODE,
    &COFFEE_MODE,
    &D_MODE,
    &PUPPET_MODE,
    &RACKET_MODE,
    &GLSL_MODE,
    &WGSL_MODE,
    &JSONNET_MODE,
    &ODIN_MODE,
    &CYTHON_MODE,
    &STARLARK_MODE,
    &SNAKEMAKE_MODE,
    &XONSH_MODE,
    #[cfg(test)]
    &TALLY_MODE,
];

/// The modes `M-x` offers as commands, each setting the buffer's mode.
pub(crate) fn commands() -> impl Iterator<Item = &'static MajorMode> {
    MODES.iter().copied().filter(|mode| mode.doc.is_some())
}

/// The virtual path of the `*log*` buffer.
pub(crate) const LOG_PATH: &str = "*log*.org";

/// The virtual path of the `*help*` buffer.
pub(crate) const HELP_PATH: &str = "*help*.org";

/// The virtual path of the frozen interaction statistics buffer.
pub(crate) const INTERACTION_STATS_PATH: &str = "*interaction-stats*.org";

/// The file name of the directory launcher's buffer, in the directory it
/// lists.
pub(crate) const LAUNCHER_NAME: &str = "*files*.org";

/// What a file type rule matches.
#[derive(Clone, Copy)]
pub(crate) enum Pattern<'a> {
    /// The whole path, for a virtual buffer.
    Path(&'a str),
    /// The file name.
    Name(&'a str),
    /// The extension, ignoring case.
    Extension(&'a str),
    /// A commit's virtual path (see [`git_show_location`]).
    Commit,
    /// The file name against a glob whose `*` matches any run of
    /// characters, like an Emacs `auto-mode-alist` regexp on the name.
    NameGlob(&'a str),
    /// The whole path against a glob whose `*` matches any run within one
    /// path component, for system files such as `/etc/fstab`.
    PathGlob(&'a str),
}

/// The file type rules, like Emacs's `auto-mode-alist`: the first match
/// picks the mode, and a path no rule matches gets `fundamental-mode`.
static RULES: &[(Pattern<'static>, &MajorMode)] = &[
    (Pattern::Path(LOG_PATH), &LOG_MODE),
    (Pattern::Path(HELP_PATH), &HELP_MODE),
    (
        Pattern::Path(INTERACTION_STATS_PATH),
        &INTERACTION_STATS_MODE,
    ),
    #[cfg(test)]
    (Pattern::Path(TALLY_PATH), &TALLY_MODE),
    (Pattern::Name(LAUNCHER_NAME), &FILES_MODE),
    (Pattern::Name("*directory*.org"), &DIRECTORY_MODE),
    (Pattern::Commit, &GIT_SHOW_MODE),
    (Pattern::NameGlob("*Makefile"), &MAKEFILE_MODE),
    (Pattern::NameGlob("*makefile"), &MAKEFILE_MODE),
    (Pattern::Name("LICENSE"), &LICENSE_MODE),
    (Pattern::Name("Dockerfile"), &DOCKERFILE_MODE),
    (Pattern::Name("go.mod"), &GO_MODULE_MODE),
    (Pattern::Name("go.sum"), &GO_MODULE_MODE),
    (Pattern::Name("go.work"), &GO_MODULE_MODE),
    (Pattern::Name("wscript"), &PYTHON_MODE),
    (Pattern::Name("BUILD"), &STARLARK_MODE),
    (Pattern::Name("WORKSPACE"), &STARLARK_MODE),
    (Pattern::Name("Tiltfile"), &STARLARK_MODE),
    (Pattern::Name("Snakefile"), &SNAKEMAKE_MODE),
    (Pattern::Name(".xonshrc"), &XONSH_MODE),
    (Pattern::Name("Gemfile"), &RUBY_MODE),
    (Pattern::Name("Rakefile"), &RUBY_MODE),
    (Pattern::Name("Capfile"), &RUBY_MODE),
    (Pattern::Name("Thorfile"), &RUBY_MODE),
    (Pattern::Name("Puppetfile"), &RUBY_MODE),
    (Pattern::Name("Berksfile"), &RUBY_MODE),
    (Pattern::Name("Brewfile"), &RUBY_MODE),
    (Pattern::Name("Fastfile"), &RUBY_MODE),
    (Pattern::Name("Vagrantfile"), &RUBY_MODE),
    (Pattern::Name("Guardfile"), &RUBY_MODE),
    (Pattern::Name("Podfile"), &RUBY_MODE),
    (Pattern::Name(".php_cs"), &PHP_MODE),
    (Pattern::Name(".php_cs.dist"), &PHP_MODE),
    (Pattern::Name("mix.lock"), &ELIXIR_MODE),
    (Pattern::Name(".guile"), &SCHEME_MODE),
    (Pattern::Name("CMakeLists.txt"), &CMAKE_MODE),
    (Pattern::Name("Jenkinsfile"), &GROOVY_MODE),
    (Pattern::Name("Containerfile"), &DOCKERFILE_MODE),
    (Pattern::Name("SConstruct"), &PYTHON_MODE),
    (Pattern::Name("SConscript"), &PYTHON_MODE),
    (Pattern::Name(".profile"), &BASH_MODE),
    (Pattern::Name(".zprofile"), &BASH_MODE),
    (Pattern::Name(".bash_profile"), &BASH_MODE),
    (Pattern::Name(".bash_history"), &BASH_MODE),
    (Pattern::Name(".bash_login"), &BASH_MODE),
    (Pattern::Name(".bash_logout"), &BASH_MODE),
    (Pattern::Name(".login"), &BASH_MODE),
    (Pattern::Name(".zlogin"), &BASH_MODE),
    (Pattern::Name(".logout"), &BASH_MODE),
    (Pattern::Name(".zlogout"), &BASH_MODE),
    (Pattern::Name(".shrc"), &BASH_MODE),
    (Pattern::Name(".zshrc"), &BASH_MODE),
    (Pattern::Name(".kshrc"), &BASH_MODE),
    (Pattern::Name(".mkshrc"), &BASH_MODE),
    (Pattern::Name(".bashrc"), &BASH_MODE),
    (Pattern::Name(".cshrc"), &BASH_MODE),
    (Pattern::Name(".tcshrc"), &BASH_MODE),
    (Pattern::Name(".esrc"), &BASH_MODE),
    (Pattern::Name("PKGBUILD"), &BASH_MODE),
    (Pattern::Name(".emacs"), &EMACS_LISP_MODE),
    (Pattern::Name("_emacs"), &EMACS_LISP_MODE),
    (Pattern::Name(".gnus"), &EMACS_LISP_MODE),
    (Pattern::Name(".viper"), &EMACS_LISP_MODE),
    (Pattern::Name("Project.ede"), &EMACS_LISP_MODE),
    (Pattern::Name(".lock"), &LOCK_MODE),
    (Pattern::Extension("org"), &ORG_MODE),
    (Pattern::Extension("org_archive"), &ORG_MODE),
    (Pattern::Extension("md"), &MARKDOWN_MODE),
    (Pattern::Extension("markdown"), &MARKDOWN_MODE),
    (Pattern::Extension("txt"), &TEXT_MODE),
    (Pattern::Extension("article"), &TEXT_MODE),
    (Pattern::Extension("letter"), &TEXT_MODE),
    (Pattern::Extension("yaml"), &YAML_MODE),
    (Pattern::Extension("yml"), &YAML_MODE),
    (Pattern::Extension("conf"), &CONF_MODE),
    (Pattern::Extension("ini"), &CONF_MODE),
    (Pattern::Extension("cfg"), &CONF_MODE),
    (Pattern::Extension("properties"), &CONF_MODE),
    (Pattern::Extension("desktop"), &CONF_MODE),
    (Pattern::Extension("service"), &CONF_MODE),
    (Pattern::Extension("socket"), &CONF_MODE),
    (Pattern::Extension("timer"), &CONF_MODE),
    (Pattern::Extension("target"), &CONF_MODE),
    (Pattern::Extension("mount"), &CONF_MODE),
    (Pattern::Extension("automount"), &CONF_MODE),
    (Pattern::Extension("network"), &CONF_MODE),
    (Pattern::Extension("netdev"), &CONF_MODE),
    (Pattern::Extension("dockerfile"), &DOCKERFILE_MODE),
    (Pattern::Extension("lst"), &CONF_MODE),
    (Pattern::Extension("reg"), &CONF_MODE),
    (Pattern::Extension("la"), &CONF_MODE),
    (Pattern::Extension("ppd"), &CONF_MODE),
    (Pattern::Extension("mk"), &MAKEFILE_MODE),
    (Pattern::Extension("make"), &MAKEFILE_MODE),
    (Pattern::Extension("am"), &MAKEFILE_MODE),
    (Pattern::Name(".env"), &CONF_MODE),
    (Pattern::Name(".editorconfig"), &CONF_MODE),
    (Pattern::Name(".gitconfig"), &CONF_MODE),
    (Pattern::Name(".gitmodules"), &CONF_MODE),
    (Pattern::NameGlob("*npmrc"), &CONF_MODE),
    (Pattern::NameGlob("kde*rc"), &CONF_MODE),
    (Pattern::PathGlob("/etc/profile"), &BASH_MODE),
    (Pattern::PathGlob("/etc/DIR_COLORS"), &CONF_MODE),
    (Pattern::PathGlob("/etc/ethers"), &CONF_MODE),
    (Pattern::PathGlob("/etc/fstab"), &CONF_MODE),
    (Pattern::PathGlob("/etc/*hosts"), &CONF_MODE),
    (Pattern::PathGlob("/etc/hosts.*"), &CONF_MODE),
    (Pattern::PathGlob("/etc/lesskey"), &CONF_MODE),
    (Pattern::PathGlob("/etc/login.defs"), &CONF_MODE),
    (Pattern::PathGlob("/etc/logindevperm"), &CONF_MODE),
    (Pattern::PathGlob("/etc/magic"), &CONF_MODE),
    (Pattern::PathGlob("/etc/mtab"), &CONF_MODE),
    (Pattern::PathGlob("/etc/pam.d/*"), &CONF_MODE),
    (Pattern::PathGlob("/etc/permissions"), &CONF_MODE),
    (Pattern::PathGlob("/etc/permissions.d/*"), &CONF_MODE),
    (Pattern::PathGlob("/etc/protocols"), &CONF_MODE),
    (Pattern::PathGlob("/etc/rpc"), &CONF_MODE),
    (Pattern::PathGlob("/etc/services"), &CONF_MODE),
    (Pattern::PathGlob("/etc/acpi/*"), &CONF_MODE),
    (Pattern::PathGlob("/etc/acpid/*"), &CONF_MODE),
    (Pattern::PathGlob("/etc/aliases"), &CONF_MODE),
    (Pattern::PathGlob("/etc/aliases.d/*"), &CONF_MODE),
    (Pattern::PathGlob("/etc/default/*"), &CONF_MODE),
    (Pattern::PathGlob("/etc/group"), &CONF_MODE),
    (Pattern::PathGlob("/etc/group-"), &CONF_MODE),
    (Pattern::PathGlob("/etc/inittab"), &CONF_MODE),
    (Pattern::PathGlob("/etc/passwd"), &CONF_MODE),
    (Pattern::PathGlob("/etc/passwd-"), &CONF_MODE),
    (Pattern::PathGlob("/etc/shadow"), &CONF_MODE),
    (Pattern::PathGlob("/etc/shadow-"), &CONF_MODE),
    (Pattern::PathGlob("/etc/sysconfig/*"), &CONF_MODE),
    (Pattern::Name(".yarnrc"), &CONF_MODE),
    (Pattern::Name("config"), &CONF_MODE),
    (Pattern::Name("Pipfile"), &CONF_MODE),
    (Pattern::Name("flake8"), &CONF_MODE),
    (Pattern::Name(".flake8"), &CONF_MODE),
    (Pattern::Name("hgrc"), &CONF_MODE),
    (Pattern::Name(".hgrc"), &CONF_MODE),
    (Pattern::Name("wgetrc"), &CONF_MODE),
    (Pattern::Name(".wgetrc"), &CONF_MODE),
    (Pattern::Name(".gnokiirc"), &CONF_MODE),
    (Pattern::Name("mime.types"), &CONF_MODE),
    (Pattern::Name(".mime.types"), &CONF_MODE),
    (Pattern::Name(".mailmap"), &CONF_MODE),
    (Pattern::Name("Xdefaults"), &CONF_MODE),
    (Pattern::Name(".Xdefaults"), &CONF_MODE),
    (Pattern::Name("Xresources"), &CONF_MODE),
    (Pattern::Name(".Xresources"), &CONF_MODE),
    (Pattern::Name("Xres"), &CONF_MODE),
    (Pattern::Name(".Xres"), &CONF_MODE),
    (Pattern::Extension("rs"), &RUST_MODE),
    (Pattern::Extension("py"), &PYTHON_MODE),
    (Pattern::Extension("pyi"), &PYTHON_MODE),
    (Pattern::Extension("pyw"), &PYTHON_MODE),
    (Pattern::Extension("pth"), &PYTHON_MODE),
    (Pattern::Extension("js"), &JS_MODE),
    (Pattern::Extension("jsx"), &JS_MODE),
    (Pattern::Extension("cjs"), &JS_MODE),
    (Pattern::Extension("mjs"), &JS_MODULE_MODE),
    (Pattern::Extension("ts"), &TYPESCRIPT_MODE),
    (Pattern::Extension("mts"), &TYPESCRIPT_MODE),
    (Pattern::Extension("cts"), &TYPESCRIPT_MODE),
    (Pattern::Extension("tsx"), &TSX_MODE),
    (Pattern::Extension("go"), &GO_MODE),
    (Pattern::Extension("c"), &C_MODE),
    (Pattern::Extension("h"), &C_MODE),
    (Pattern::Extension("i"), &C_MODE),
    (Pattern::Extension("xs"), &C_MODE),
    (Pattern::Extension("sh"), &BASH_MODE),
    (Pattern::Extension("bash"), &BASH_MODE),
    (Pattern::Extension("zsh"), &BASH_MODE),
    (Pattern::Extension("ksh"), &BASH_MODE),
    (Pattern::Extension("csh"), &BASH_MODE),
    (Pattern::Extension("shar"), &BASH_MODE),
    (Pattern::Extension("spec"), &BASH_MODE),
    (Pattern::Extension("mspec"), &BASH_MODE),
    (Pattern::Extension("sql"), &SQL_MODE),
    (Pattern::Extension("hs"), &HASKELL_MODE),
    (Pattern::Extension("hs-boot"), &HASKELL_MODE),
    (Pattern::Extension("lean"), &LEAN_MODE),
    (Pattern::Extension("nu"), &NUSHELL_MODE),
    (Pattern::Extension("tex"), &LATEX_MODE),
    (Pattern::Extension("sty"), &LATEX_MODE),
    (Pattern::Extension("cls"), &LATEX_MODE),
    (Pattern::Extension("ltx"), &LATEX_MODE),
    (Pattern::Extension("ins"), &LATEX_MODE),
    (Pattern::Extension("dtx"), &LATEX_MODE),
    (Pattern::Extension("clo"), &LATEX_MODE),
    (Pattern::Extension("bbl"), &LATEX_MODE),
    (Pattern::Extension("json"), &JSON_MODE),
    (Pattern::Extension("jsonc"), &JSON_MODE),
    (Pattern::Extension("toml"), &TOML_MODE),
    (Pattern::Extension("el"), &EMACS_LISP_MODE),
    (Pattern::Extension("eld"), &EMACS_LISP_MODE),
    (Pattern::Extension("nix"), &NIX_MODE),
    (Pattern::Extension("lock"), &LOCK_MODE),
    (Pattern::Extension("png"), &IMAGE_MODE),
    (Pattern::Extension("jpg"), &IMAGE_MODE),
    (Pattern::Extension("jpeg"), &IMAGE_MODE),
    (Pattern::Extension("gif"), &IMAGE_MODE),
    (Pattern::Extension("webp"), &IMAGE_MODE),
    (Pattern::Extension("svg"), &IMAGE_MODE),
    (Pattern::Extension("svgz"), &IMAGE_MODE),
    (Pattern::Extension("tif"), &IMAGE_MODE),
    (Pattern::Extension("tiff"), &IMAGE_MODE),
    (Pattern::Extension("bmp"), &IMAGE_MODE),
    (Pattern::Extension("ico"), &IMAGE_MODE),
    (Pattern::Extension("avif"), &IMAGE_MODE),
    (Pattern::Extension("heic"), &IMAGE_MODE),
    (Pattern::Extension("pbm"), &IMAGE_MODE),
    (Pattern::Extension("pgm"), &IMAGE_MODE),
    (Pattern::Extension("ppm"), &IMAGE_MODE),
    (Pattern::Extension("pnm"), &IMAGE_MODE),
    (Pattern::Extension("xpm"), &IMAGE_MODE),
    (Pattern::Extension("xbm"), &IMAGE_MODE),
    (Pattern::Extension("zip"), &ARCHIVE_MODE),
    (Pattern::Extension("gz"), &ARCHIVE_MODE),
    (Pattern::Extension("xz"), &ARCHIVE_MODE),
    (Pattern::Extension("bz2"), &ARCHIVE_MODE),
    (Pattern::Extension("tar"), &ARCHIVE_MODE),
    (Pattern::Extension("7z"), &ARCHIVE_MODE),
    (Pattern::Extension("jar"), &ARCHIVE_MODE),
    (Pattern::Extension("war"), &ARCHIVE_MODE),
    (Pattern::Extension("ear"), &ARCHIVE_MODE),
    (Pattern::Extension("xpi"), &ARCHIVE_MODE),
    (Pattern::Extension("oxt"), &ARCHIVE_MODE),
    (Pattern::Extension("rar"), &ARCHIVE_MODE),
    (Pattern::Extension("cbr"), &ARCHIVE_MODE),
    (Pattern::Extension("lzh"), &ARCHIVE_MODE),
    (Pattern::Extension("lha"), &ARCHIVE_MODE),
    (Pattern::Extension("deb"), &ARCHIVE_MODE),
    (Pattern::Extension("ipk"), &ARCHIVE_MODE),
    (Pattern::Extension("opk"), &ARCHIVE_MODE),
    (Pattern::Extension("pdf"), &PDF_MODE),
    (Pattern::Extension("css"), &CSS_MODE),
    (Pattern::Extension("scss"), &CSS_MODE),
    (Pattern::Extension("less"), &CSS_MODE),
    (Pattern::Extension("html"), &HTML_MODE),
    (Pattern::Extension("htm"), &HTML_MODE),
    (Pattern::Extension("shtml"), &HTML_MODE),
    (Pattern::Extension("xhtml"), &HTML_MODE),
    (Pattern::Extension("cpp"), &CPP_MODE),
    (Pattern::Extension("cc"), &CPP_MODE),
    (Pattern::Extension("cxx"), &CPP_MODE),
    (Pattern::Extension("hpp"), &CPP_MODE),
    (Pattern::Extension("gyp"), &PYTHON_MODE),
    (Pattern::Extension("gypi"), &PYTHON_MODE),
    (Pattern::Extension("vpy"), &PYTHON_MODE),
    (Pattern::Extension("pyx"), &CYTHON_MODE),
    (Pattern::Extension("pxd"), &CYTHON_MODE),
    (Pattern::Extension("pxi"), &CYTHON_MODE),
    (Pattern::Extension("bzl"), &STARLARK_MODE),
    (Pattern::Extension("bazel"), &STARLARK_MODE),
    (Pattern::NameGlob("*.star"), &STARLARK_MODE),
    (Pattern::Extension("smk"), &SNAKEMAKE_MODE),
    (Pattern::Extension("xsh"), &XONSH_MODE),
    (Pattern::Extension("ipynb"), &JSON_MODE),
    (Pattern::Extension("xml"), &XML_MODE),
    (Pattern::Extension("xsl"), &XML_MODE),
    (Pattern::Extension("xslt"), &XML_MODE),
    (Pattern::Extension("xsd"), &XML_MODE),
    (Pattern::Extension("rng"), &XML_MODE),
    (Pattern::Extension("rss"), &XML_MODE),
    (Pattern::Extension("atom"), &XML_MODE),
    (Pattern::Extension("plist"), &XML_MODE),
    (Pattern::Extension("slnx"), &XML_MODE),
    (Pattern::Extension("dbk"), &XML_MODE),
    (Pattern::Extension("wsdl"), &XML_MODE),
    (Pattern::Extension("pl"), &PERL_MODE),
    (Pattern::NameGlob("*.pm"), &PERL_MODE),
    (Pattern::Extension("perl"), &PERL_MODE),
    (Pattern::Extension("pod"), &PERL_MODE),
    (Pattern::Extension("al"), &PERL_MODE),
    (Pattern::Extension("rb"), &RUBY_MODE),
    (Pattern::Extension("rbw"), &RUBY_MODE),
    (Pattern::Extension("ru"), &RUBY_MODE),
    (Pattern::Extension("rake"), &RUBY_MODE),
    (Pattern::Extension("thor"), &RUBY_MODE),
    (Pattern::Extension("gemspec"), &RUBY_MODE),
    (Pattern::Extension("podspec"), &RUBY_MODE),
    (Pattern::Extension("jbuilder"), &RUBY_MODE),
    (Pattern::Extension("rabl"), &RUBY_MODE),
    (Pattern::Extension("axlsx"), &RUBY_MODE),
    (Pattern::Extension("lua"), &LUA_MODE),
    (Pattern::Extension("php"), &PHP_MODE),
    (Pattern::Extension("php3"), &PHP_MODE),
    (Pattern::Extension("php4"), &PHP_MODE),
    (Pattern::Extension("php5"), &PHP_MODE),
    (Pattern::Extension("phps"), &PHP_MODE),
    (Pattern::Extension("phtml"), &PHP_MODE),
    (Pattern::Extension("java"), &JAVA_MODE),
    (Pattern::Extension("cs"), &CSHARP_MODE),
    (Pattern::Extension("ex"), &ELIXIR_MODE),
    (Pattern::Extension("exs"), &ELIXIR_MODE),
    (Pattern::Extension("elixir"), &ELIXIR_MODE),
    (Pattern::Extension("heex"), &HEEX_MODE),
    (Pattern::Extension("leex"), &HEEX_MODE),
    (Pattern::Extension("eex"), &HEEX_MODE),
    (Pattern::Extension("tcl"), &TCL_MODE),
    (Pattern::Extension("itcl"), &TCL_MODE),
    (Pattern::Extension("exp"), &TCL_MODE),
    (Pattern::Extension("itk"), &TCL_MODE),
    (Pattern::Extension("awk"), &AWK_MODE),
    (Pattern::Extension("scm"), &SCHEME_MODE),
    (Pattern::Extension("sls"), &SCHEME_MODE),
    (Pattern::Extension("sld"), &SCHEME_MODE),
    (Pattern::Extension("stk"), &SCHEME_MODE),
    (Pattern::Extension("ss"), &SCHEME_MODE),
    (Pattern::Extension("sch"), &SCHEME_MODE),
    (Pattern::Extension("oak"), &SCHEME_MODE),
    (Pattern::Extension("l"), &LISP_MODE),
    (Pattern::Extension("lisp"), &LISP_MODE),
    (Pattern::Extension("lsp"), &LISP_MODE),
    (Pattern::Extension("asd"), &LISP_MODE),
    (Pattern::Extension("cmake"), &CMAKE_MODE),
    (Pattern::Extension("f"), &FORTRAN_MODE),
    (Pattern::Extension("f90"), &F90_MODE),
    (Pattern::Extension("f95"), &F90_MODE),
    (Pattern::Extension("f03"), &F90_MODE),
    (Pattern::Extension("f08"), &F90_MODE),
    (Pattern::Extension("p"), &PASCAL_MODE),
    (Pattern::Extension("pas"), &PASCAL_MODE),
    (Pattern::Extension("dpr"), &PASCAL_MODE),
    (Pattern::NameGlob("*.s"), &ASM_MODE),
    (Pattern::NameGlob("*.S"), &ASM_MODE),
    (Pattern::Extension("asm"), &ASM_MODE),
    (Pattern::Extension("diff"), &DIFF_MODE),
    (Pattern::Extension("diffs"), &DIFF_MODE),
    (Pattern::Extension("patch"), &DIFF_MODE),
    (Pattern::Extension("rej"), &DIFF_MODE),
    (Pattern::Extension("dif"), &DIFF_MODE),
    (Pattern::Extension("pat"), &DIFF_MODE),
    (Pattern::Extension("rst"), &RST_MODE),
    (Pattern::Extension("bat"), &BAT_MODE),
    (Pattern::Extension("cmd"), &BAT_MODE),
    (Pattern::Extension("bib"), &BIBTEX_MODE),
    (Pattern::Extension("bst"), &BIBTEX_MODE),
    (Pattern::Extension("man"), &NROFF_MODE),
    (Pattern::Extension("me"), &NROFF_MODE),
    (Pattern::Extension("mm"), &NROFF_MODE),
    (Pattern::Extension("vhd"), &VHDL_MODE),
    (Pattern::Extension("vhdl"), &VHDL_MODE),
    (Pattern::Extension("v"), &VERILOG_MODE),
    (Pattern::Extension("vh"), &VERILOG_MODE),
    (Pattern::Extension("sv"), &VERILOG_MODE),
    (Pattern::Extension("svh"), &VERILOG_MODE),
    (Pattern::Extension("zig"), &ZIG_MODE),
    (Pattern::Extension("zon"), &ZIG_MODE),
    (Pattern::Extension("kt"), &KOTLIN_MODE),
    (Pattern::Extension("kts"), &KOTLIN_MODE),
    (Pattern::Extension("swift"), &SWIFT_MODE),
    (Pattern::Extension("scala"), &SCALA_MODE),
    (Pattern::Extension("sc"), &SCALA_MODE),
    (Pattern::Extension("sbt"), &SCALA_MODE),
    (Pattern::Extension("dart"), &DART_MODE),
    (Pattern::Extension("jl"), &JULIA_MODE),
    (Pattern::Extension("ml"), &OCAML_MODE),
    (Pattern::Extension("mli"), &OCAML_MODE),
    (Pattern::Extension("fs"), &FSHARP_MODE),
    (Pattern::Extension("fsi"), &FSHARP_MODE),
    (Pattern::Extension("fsx"), &FSHARP_MODE),
    (Pattern::Extension("erl"), &ERLANG_MODE),
    (Pattern::Extension("hrl"), &ERLANG_MODE),
    (Pattern::Extension("clj"), &CLOJURE_MODE),
    (Pattern::Extension("cljs"), &CLOJURE_MODE),
    (Pattern::Extension("cljc"), &CLOJURE_MODE),
    (Pattern::Extension("edn"), &CLOJURE_MODE),
    (Pattern::Extension("elm"), &ELM_MODE),
    (Pattern::Extension("nim"), &NIM_MODE),
    (Pattern::Extension("nims"), &NIM_MODE),
    (Pattern::Extension("nimble"), &NIM_MODE),
    (Pattern::NameGlob("*.cr"), &CRYSTAL_MODE),
    (Pattern::NameGlob("*.r"), &R_MODE),
    (Pattern::NameGlob("*.R"), &R_MODE),
    (Pattern::Extension("groovy"), &GROOVY_MODE),
    (Pattern::Extension("gradle"), &GROOVY_MODE),
    (Pattern::Extension("gvy"), &GROOVY_MODE),
    (Pattern::Extension("tf"), &TERRAFORM_MODE),
    (Pattern::Extension("tfvars"), &TERRAFORM_MODE),
    (Pattern::Extension("hcl"), &TERRAFORM_MODE),
    (Pattern::Extension("proto"), &PROTOBUF_MODE),
    (Pattern::Extension("graphql"), &GRAPHQL_MODE),
    (Pattern::Extension("gql"), &GRAPHQL_MODE),
    (Pattern::Extension("sol"), &SOLIDITY_MODE),
    (Pattern::Extension("svelte"), &SVELTE_MODE),
    (Pattern::Extension("vue"), &VUE_MODE),
    (Pattern::Extension("ps1"), &POWERSHELL_MODE),
    (Pattern::Extension("psm1"), &POWERSHELL_MODE),
    (Pattern::Extension("psd1"), &POWERSHELL_MODE),
    (Pattern::Extension("fish"), &FISH_MODE),
    (Pattern::Extension("typ"), &TYPST_MODE),
    (Pattern::Extension("sass"), &SASS_MODE),
    (Pattern::Extension("coffee"), &COFFEE_MODE),
    (Pattern::Extension("d"), &D_MODE),
    (Pattern::Extension("di"), &D_MODE),
    (Pattern::Extension("pp"), &PUPPET_MODE),
    (Pattern::Extension("rkt"), &RACKET_MODE),
    (Pattern::Extension("glsl"), &GLSL_MODE),
    (Pattern::Extension("vert"), &GLSL_MODE),
    (Pattern::Extension("frag"), &GLSL_MODE),
    (Pattern::Extension("geom"), &GLSL_MODE),
    (Pattern::Extension("comp"), &GLSL_MODE),
    (Pattern::Extension("tesc"), &GLSL_MODE),
    (Pattern::Extension("tese"), &GLSL_MODE),
    (Pattern::Extension("wgsl"), &WGSL_MODE),
    (Pattern::Extension("jsonnet"), &JSONNET_MODE),
    (Pattern::Extension("libsonnet"), &JSONNET_MODE),
    (Pattern::Extension("odin"), &ODIN_MODE),
    (Pattern::Extension("hh"), &CPP_MODE),
    (Pattern::Extension("hxx"), &CPP_MODE),
    (Pattern::Extension("h++"), &CPP_MODE),
    (Pattern::Extension("c++"), &CPP_MODE),
    (Pattern::Extension("ii"), &CPP_MODE),
];

/// The generic rules Emacs tries only after a backup or version suffix has
/// been stripped (see [`without_version_suffix`]), so a specific rule for
/// the stripped name wins: `config.h.in` is C, `app.conf.local` is
/// configuration. Extension rules stay in [`RULES`].
static LATE_RULES: &[(Pattern<'static>, &MajorMode)] = &[
    (Pattern::NameGlob("conf"), &CONF_MODE),
    (Pattern::NameGlob("conf.*"), &CONF_MODE),
    (Pattern::NameGlob("*.conf.*"), &CONF_MODE),
    (Pattern::NameGlob("cfg"), &CONF_MODE),
    (Pattern::NameGlob("cfg.*"), &CONF_MODE),
    (Pattern::NameGlob("*.cfg.*"), &CONF_MODE),
    (Pattern::NameGlob("config.*"), &CONF_MODE),
    (Pattern::NameGlob("*.config"), &CONF_MODE),
    (Pattern::NameGlob("*.config.*"), &CONF_MODE),
    (Pattern::NameGlob("cf"), &CONF_MODE),
    (Pattern::NameGlob("cf.*"), &CONF_MODE),
    (Pattern::NameGlob("*.cf"), &CONF_MODE),
    (Pattern::NameGlob("*.cf.*"), &CONF_MODE),
    (Pattern::NameGlob("Dockerfile.*"), &DOCKERFILE_MODE),
    (Pattern::NameGlob("Containerfile.*"), &DOCKERFILE_MODE),
    (Pattern::NameGlob("*.html.*"), &HTML_MODE),
    (Pattern::NameGlob("*.htm.*"), &HTML_MODE),
    (Pattern::NameGlob("*.shtml.*"), &HTML_MODE),
    (Pattern::NameGlob("*.xhtml.*"), &HTML_MODE),
    (Pattern::NameGlob("*.1"), &NROFF_MODE),
    (Pattern::NameGlob("*.2"), &NROFF_MODE),
    (Pattern::NameGlob("*.3"), &NROFF_MODE),
    (Pattern::NameGlob("*.4"), &NROFF_MODE),
    (Pattern::NameGlob("*.5"), &NROFF_MODE),
    (Pattern::NameGlob("*.6"), &NROFF_MODE),
    (Pattern::NameGlob("*.7"), &NROFF_MODE),
    (Pattern::NameGlob("*.8"), &NROFF_MODE),
    (Pattern::NameGlob("*.9"), &NROFF_MODE),
];

/// Borrowed path decomposition shared by every ordered file-type rule.
struct PathMatch<'a> {
    path: &'a Path,
    name: Option<&'a std::ffi::OsStr>,
    extension: Option<&'a str>,
}

impl<'a> PathMatch<'a> {
    fn new(path: &'a Path) -> Self {
        let name = path.file_name();
        Self {
            path,
            name,
            extension: name
                .and_then(|name| Path::new(name).extension())
                .and_then(|extension| extension.to_str()),
        }
    }
}

impl Pattern<'_> {
    fn matches(&self, facts: &PathMatch<'_>) -> bool {
        match self {
            Self::Path(virtual_path) => facts.path == Path::new(virtual_path),
            Self::Name(name) => facts.name.is_some_and(|file| file == *name),
            Self::Extension(extension) => facts
                .extension
                .is_some_and(|found| found.eq_ignore_ascii_case(extension)),
            Self::Commit => facts
                .name
                .and_then(|name| git_show_location_with_name(facts.path, name))
                .is_some(),
            Self::NameGlob(glob) => facts
                .name
                .and_then(|name| name.to_str())
                .is_some_and(|name| glob_matches(glob.as_bytes(), name.as_bytes(), None)),
            Self::PathGlob(glob) => facts
                .path
                .to_str()
                .is_some_and(|path| glob_matches(glob.as_bytes(), path.as_bytes(), Some(b'/'))),
        }
    }
}

/// Whether `text` matches `glob`, whose only wildcard `*` matches any run of
/// bytes other than `stop`. Allocation-free backtracking over the last `*`.
fn glob_matches(glob: &[u8], text: &[u8], stop: Option<u8>) -> bool {
    let (mut g, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if glob.get(g) == Some(&b'*') {
            star = Some((g, t));
            g += 1;
        } else if glob.get(g) == Some(&text[t]) {
            g += 1;
            t += 1;
        } else if let Some((star_glob, star_text)) = star
            && Some(text[star_text]) != stop
        {
            g = star_glob + 1;
            t = star_text + 1;
            star = Some((star_glob, t));
        } else {
            return false;
        }
    }
    glob[g..].iter().all(|&byte| byte == b'*')
}

/// `name` without one backup or version suffix, which Emacs strips before
/// retrying its file type rules: a trailing `~` or `.~TAG~`, `.orig`, `.in`,
/// `.bak` in any case, or a numeric version such as `.1.2`.
fn without_version_suffix(name: &str) -> Option<&str> {
    if let Some(body) = name.strip_suffix('~') {
        if let Some(dot) = body.rfind(".~")
            && dot > 0
        {
            return Some(&name[..dot]);
        }
        return (!body.is_empty()).then_some(body);
    }
    for suffix in [".orig", ".in"] {
        if let Some(body) = name.strip_suffix(suffix)
            && !body.is_empty()
        {
            return Some(body);
        }
    }
    let cut = name.len().saturating_sub(4);
    if cut > 0 && name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(".bak") {
        return Some(&name[..cut]);
    }
    // Emacs's `\.~?[0-9]+\.[0-9][-.0-9]*~?\'`, leftmost match; the `~`
    // forms were handled above.
    let bytes = name.as_bytes();
    let tail = bytes
        .iter()
        .rposition(|byte| !(byte.is_ascii_digit() || matches!(byte, b'.' | b'-')))
        .map_or_default(|last| last + 1);
    (tail.max(1)..bytes.len())
        .filter(|&dot| bytes[dot] == b'.')
        .find(|&dot| {
            let digits = bytes[dot + 1..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            digits > 0
                && bytes.get(dot + 1 + digits) == Some(&b'.')
                && bytes.get(dot + 2 + digits).is_some_and(u8::is_ascii_digit)
        })
        .map(|dot| &name[..dot])
}

/// The virtual path of a commit's buffer in the repository at `root`.
pub(crate) fn git_show_virtual_path(root: &Path, sha: &str) -> PathBuf {
    root.join(".git").join("peregrine-commit").join(sha)
}

/// The repository and commit a commit buffer's virtual path names.
pub(crate) fn git_show_location(path: &Path) -> Option<(&Path, &str)> {
    git_show_location_with_name(path, path.file_name()?)
}

fn git_show_location_with_name<'a>(
    path: &'a Path,
    name: &'a std::ffi::OsStr,
) -> Option<(&'a Path, &'a str)> {
    let sha = name.to_str()?;
    if !(7..=40).contains(&sha.len())
        || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        || path.parent()?.file_name()? != "peregrine-commit"
        || path.parent()?.parent()?.file_name()? != ".git"
    {
        return None;
    }
    Some((path.parent()?.parent()?.parent()?, sha))
}

/// `text` as a ripgrep glob that matches it literally: each glob
/// metacharacter, and a leading `!` that would negate the glob, is escaped.
fn glob_literal(text: &str) -> String {
    let mut glob = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '{' | '}' | '\\' | '!') {
            glob.push('\\');
        }
        glob.push(character);
    }
    glob
}

/// [`Catalog::file_globs`] over the built-in rules, for tests.
#[cfg(test)]
pub(crate) fn file_globs(mode: &'static MajorMode) -> Vec<String> {
    Catalog::BUILTIN.file_globs(mode)
}

/// [`Catalog::org_source_globs`] over the built-in rules, for tests.
#[cfg(test)]
pub(crate) fn org_source_globs() -> Vec<String> {
    Catalog::BUILTIN.org_source_globs()
}

/// Listing presentation follows the same mode loader and icon descriptors;
/// the returned icon's `face` is the listing face.
/// Reads only the built-in catalog, for tests.
#[cfg(test)]
pub(crate) fn builtin_listing_icon(path: &Path, directory: bool) -> Icon {
    Catalog::BUILTIN.listing_icon(path, directory)
}

/// The major mode a buffer visiting `path` starts in.
/// Reads only the built-in catalog, for tests.
#[cfg(test)]
pub(crate) fn builtin_mode_for(path: &Path) -> &'static MajorMode {
    Catalog::BUILTIN.mode_for(path)
}

/// Content declarations and signatures are interpreted only by the loader.
/// Reads only the built-in catalog, for tests.
#[cfg(test)]
pub(crate) fn builtin_mode_for_content(path: &Path, content: &[u8]) -> &'static MajorMode {
    Catalog::BUILTIN.mode_for_content(path, content)
}

/// Immutable after registration; the mode owner supplies every loader query.
#[derive(Clone, Default)]
pub(crate) struct Catalog {
    modes: Vec<&'static MajorMode>,
    rules: Vec<(Pattern<'static>, &'static MajorMode)>,
}

impl Catalog {
    /// The built-in modes and rules alone. Production code always selects
    /// through a session's catalog; only tests name this one.
    #[cfg(test)]
    pub(crate) const BUILTIN: Self = Self {
        modes: Vec::new(),
        rules: Vec::new(),
    };

    pub(crate) fn listing_icon(&self, path: &Path, directory: bool) -> Icon {
        let icon = if directory {
            DIRECTORY_MODE.icon()
        } else {
            self.mode_for(path).icon()
        };
        icon.in_listing()
    }

    pub(crate) fn modes(&self) -> impl Iterator<Item = &'static MajorMode> + Clone + '_ {
        MODES.iter().copied().chain(self.modes.iter().copied())
    }

    pub(crate) fn contains(&self, mode: &'static MajorMode) -> bool {
        self.modes().any(|known| known == mode)
    }

    /// The registry validates names and parent ownership before publishing.
    pub(crate) fn install(
        &mut self,
        mode: &'static MajorMode,
        rules: &[Pattern<'_>],
        names: &mut crate::command_name::Interner,
    ) {
        self.modes.push(mode);
        self.rules.extend(rules.iter().map(|rule| {
            (
                match rule {
                    Pattern::Path(text) => Pattern::Path(names.text(text)),
                    Pattern::Name(text) => Pattern::Name(names.text(text)),
                    Pattern::Extension(text) => Pattern::Extension(names.text(text)),
                    Pattern::Commit => Pattern::Commit,
                    Pattern::NameGlob(text) => Pattern::NameGlob(names.text(text)),
                    Pattern::PathGlob(text) => Pattern::PathGlob(names.text(text)),
                },
                mode,
            )
        }));
    }

    /// Every rule a discovery filter may name: registered rules newest
    /// first, then the built-in ones.
    fn all_rules(&self) -> impl Iterator<Item = &(Pattern<'static>, &'static MajorMode)> {
        self.rules
            .iter()
            .rev()
            .chain(RULES.iter())
            .chain(LATE_RULES.iter())
    }

    /// Conservative discovery globs for files whose mode `accepts`: each
    /// extension, file-name and file-name glob rule naming an accepted
    /// mode. A name found only after stripping a backup suffix is not
    /// searched. A glob only
    /// narrows a search; callers keep a found file only when
    /// [`Self::mode_for`] selects an accepted mode for it, so a rule another
    /// one overrides cannot admit the wrong file type. Whole-path rules name
    /// virtual buffers or system files and get no glob.
    /// A file-name rule whose extension already has a glob adds none.
    fn discovery_globs(&self, accepts: impl Fn(&'static MajorMode) -> bool) -> Vec<String> {
        let accepted = || self.all_rules().filter(|(_, mode)| accepts(mode));
        let mut extensions: Vec<&str> = Vec::new();
        for (pattern, _) in accepted() {
            if let Pattern::Extension(extension) = pattern
                && !extensions.contains(extension)
            {
                extensions.push(extension);
            }
        }
        // Extension and name rule text matches literally; only the `*` of
        // `*.EXT` and of a name glob is a wildcard.
        let mut globs: Vec<String> = extensions
            .iter()
            .map(|extension| format!("*.{}", glob_literal(extension)))
            .collect();
        for (pattern, _) in accepted() {
            if let Pattern::NameGlob(glob) = pattern
                && !globs.iter().any(|known| known == glob)
            {
                globs.push((*glob).to_owned());
            }
            if let Pattern::Name(name) = pattern {
                let covered = Path::new(name).extension().is_some_and(|extension| {
                    extensions
                        .iter()
                        .any(|known| extension.eq_ignore_ascii_case(known))
                });
                let glob = glob_literal(name);
                if !covered && !globs.contains(&glob) {
                    globs.push(glob);
                }
            }
        }
        globs
    }

    /// Globs for the files of `mode`'s search family, such as `*.rs`, for
    /// searches that stay within one file type; see [`Self::discovery_globs`].
    pub(crate) fn file_globs(&self, mode: &'static MajorMode) -> Vec<String> {
        self.discovery_globs(|rule| rule.xref_family() == mode.xref_family())
    }

    /// The mode this catalog selects for `path` when it is in `mode`'s search
    /// family: the final authority behind [`Self::file_globs`].
    pub(crate) fn in_search_family(
        &self,
        path: &Path,
        mode: &'static MajorMode,
    ) -> Option<&'static MajorMode> {
        let selected = self.mode_for(path);
        (selected.xref_family() == mode.xref_family()).then_some(selected)
    }

    /// Globs for the files whose text is Org as written, such as `*.org`,
    /// for the Org ID lookup; see [`Self::discovery_globs`].
    pub(crate) fn org_source_globs(&self) -> Vec<String> {
        self.discovery_globs(MajorMode::org_source)
    }

    /// The virtual path of the buffer standard input fills, in `directory`,
    /// which links and other relative paths resolve against. The file name
    /// carries the extension of a file type rule for `mode`, registered rules
    /// first, kept only when this catalog then selects `mode` for it, so the
    /// buffer gets that mode like any file's. The name is never a real
    /// file's, so reading a real file of the same directory is never
    /// answered from standard input.
    pub(crate) fn stdin_path(&self, directory: &Path, mode: &'static MajorMode) -> PathBuf {
        self.all_rules()
            .filter_map(|(pattern, rule_mode)| match pattern {
                Pattern::Extension(extension) if *rule_mode == mode => {
                    Some(directory.join(format!("{STDIN_NAME}.{extension}")))
                }
                _ => None,
            })
            .find(|path| self.mode_for(path) == mode)
            .unwrap_or_else(|| directory.join(STDIN_NAME))
    }

    pub(crate) fn mode_for(&self, path: &Path) -> &'static MajorMode {
        let facts = PathMatch::new(path);
        let builtin = RULES
            .iter()
            .find(|(pattern, _)| pattern.matches(&facts))
            .map(|(_, mode)| *mode)
            .or_else(|| {
                // Retry on a borrowed prefix of the path, so lookup never
                // allocates.
                let name = facts.name?.to_str()?;
                let text = path.to_str()?.strip_suffix(name)?;
                let stripped = without_version_suffix(name)?;
                Some(self.mode_for(Path::new(&path.to_str()?[..text.len() + stripped.len()])))
            })
            .or_else(|| {
                LATE_RULES
                    .iter()
                    .find(|(pattern, _)| pattern.matches(&facts))
                    .map(|(_, mode)| *mode)
            })
            .unwrap_or(&FUNDAMENTAL_MODE);
        if builtin.is_special() || builtin.is_generated() {
            return builtin;
        }
        self.rules
            .iter()
            .rev()
            .find(|(pattern, _)| pattern.matches(&facts))
            .map_or(builtin, |(_, mode)| *mode)
    }

    pub(crate) fn mode_for_content(&self, path: &Path, content: &[u8]) -> &'static MajorMode {
        detection::mode_for_bytes(self, path, content)
    }

    pub(crate) fn mode_for_resource(
        &self,
        path: &Path,
        resource: &crate::resource::ResourceData,
    ) -> io::Result<&'static MajorMode> {
        if let Some(mime) = &resource.mime {
            mode_for_type(mime).map_err(io::Error::other)
        } else {
            Ok(self.mode_for_content(path, &resource.bytes))
        }
    }
}

/// Inert empty storage used while a real buffer provider is moved. It never
/// participates in mode loading or invokes a feature preparation capability.
pub(crate) fn placeholder_mode() -> &'static MajorMode {
    &FUNDAMENTAL_MODE
}

/// The entry mode used for launches without an initial file.
pub(crate) fn launcher_mode() -> &'static MajorMode {
    &DIRECTORY_MODE
}

/// Restore the loader's interpretation of the accepted bytes and metadata.
/// No filesystem read is needed when toggling a retained resource.
pub(crate) fn toggled_mode_for_resource(
    catalog: &Catalog,
    current: &'static MajorMode,
    path: &Path,
    resource: Option<&crate::resource::ResourceData>,
) -> io::Result<&'static MajorMode> {
    if current == &FUNDAMENTAL_MODE {
        resource.map_or_else(
            || Ok(catalog.mode_for(path)),
            |resource| catalog.mode_for_resource(path, resource),
        )
    } else {
        Ok(&FUNDAMENTAL_MODE)
    }
}

/// The display name of the buffer standard input fills.
pub(crate) const STDIN_NAME: &str = "*stdin*";

/// MIME types the loader knows, each with the major mode a document of that
/// type starts in. The stem of a file name is never consulted: a type picks
/// the mode, and [`stdin_path`] names the buffer so that the file type rules
/// give that same mode back.
static MIME_TYPES: &[(&str, &MajorMode)] = &[
    ("text/x-org", &ORG_MODE),
    ("text/org", &ORG_MODE),
    ("application/x-org", &ORG_MODE),
    ("text/markdown", &MARKDOWN_MODE),
    ("text/x-markdown", &MARKDOWN_MODE),
    ("text/plain", &TEXT_MODE),
    ("application/yaml", &YAML_MODE),
    ("application/x-yaml", &YAML_MODE),
    ("text/yaml", &YAML_MODE),
    ("text/x-yaml", &YAML_MODE),
    ("text/x-rust", &RUST_MODE),
    ("text/rust", &RUST_MODE),
    ("text/x-python", &PYTHON_MODE),
    ("text/python", &PYTHON_MODE),
    ("application/x-python", &PYTHON_MODE),
    ("text/javascript", &JS_MODE),
    ("application/javascript", &JS_MODE),
    ("text/x-javascript", &JS_MODE),
    ("text/typescript", &TYPESCRIPT_MODE),
    ("application/typescript", &TYPESCRIPT_MODE),
    ("text/x-typescript", &TYPESCRIPT_MODE),
    ("text/x-go", &GO_MODE),
    ("text/go", &GO_MODE),
    ("application/json", &JSON_MODE),
    ("text/json", &JSON_MODE),
    ("application/toml", &TOML_MODE),
    ("text/x-toml", &TOML_MODE),
    ("text/x-emacs-lisp", &EMACS_LISP_MODE),
    ("text/x-elisp", &EMACS_LISP_MODE),
    ("application/x-elisp", &EMACS_LISP_MODE),
];

/// A document type name the loader has no mode for.
#[derive(Debug)]
pub(crate) struct UnknownMime(String);

impl std::fmt::Display for UnknownMime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown type {:?}; MIME types: ", self.0)?;
        for (index, (mime, _)) in MIME_TYPES.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            f.write_str(mime)?;
        }
        f.write_str("; short names: ")?;
        let mut first = true;
        for (name, _) in short_names() {
            if !first {
                f.write_str(", ")?;
            }
            first = false;
            f.write_str(&name)?;
        }
        Ok(())
    }
}

impl std::error::Error for UnknownMime {}

/// The short names a document type can be given, each with its mode: the
/// mode's own name without its namespace and `-mode` (`org`, `markdown`,
/// `rust`, `emacs-lisp`), and every file extension a file type rule maps to
/// it (`md`, `rs`, `py`). They come from the rules, so a mode the loader
/// learns to open is named here with no second list.
fn short_names() -> Vec<(String, &'static MajorMode)> {
    let mut names: Vec<(String, &'static MajorMode)> = Vec::new();
    for (pattern, mode) in RULES {
        let Pattern::Extension(extension) = pattern else {
            continue;
        };
        let local = mode.name.local;
        let stem = local.strip_suffix("-mode").unwrap_or(local);
        for name in [stem, extension] {
            if !names.iter().any(|(known, _)| known == name) {
                names.push((name.to_owned(), *mode));
            }
        }
    }
    names
}

/// The major mode a document type names: a MIME type (parameters such as
/// `; charset=utf-8` and case are ignored) or a short name (see
/// [`short_names`]).
pub(crate) fn mode_for_type(name: &str) -> Result<&'static MajorMode, UnknownMime> {
    let essence = name.split(';').next().unwrap_or("").trim();
    MIME_TYPES
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(essence))
        .map(|(_, mode)| *mode)
        .or_else(|| {
            RULES.iter().find_map(|(pattern, mode)| {
                let Pattern::Extension(extension) = pattern else {
                    return None;
                };
                let local = mode.name.local;
                let stem = local.strip_suffix("-mode").unwrap_or(local);
                (stem.eq_ignore_ascii_case(essence) || extension.eq_ignore_ascii_case(essence))
                    .then_some(*mode)
            })
        })
        .ok_or_else(|| UnknownMime(name.to_owned()))
}

/// [`Catalog::stdin_path`] over the built-in rules, for tests.
#[cfg(test)]
pub(crate) fn stdin_path(directory: &Path, mode: &'static MajorMode) -> PathBuf {
    Catalog::BUILTIN.stdin_path(directory, mode)
}

/// The one list of extensions a file listing hides, matched
/// case-insensitively: files the viewer cannot show (images, media,
/// archives, fonts, office files, objects) and compiled or cache artefacts
/// (`pyc`, `elc`, `beam`). `svg` is text and stays. The `rg` globs of
/// [`crate::paths::file_listing_command`], the picker's junk check and
/// [`is_binary`] all read it.
pub(crate) const HIDDEN_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "psd", "heic", "avif", "mp3",
    "wav", "flac", "ogg", "m4a", "mp4", "mkv", "mov", "avi", "webm", "gz", "tgz", "bz2", "xz",
    "zst", "lz4", "zip", "7z", "rar", "tar", "jar", "war", "ttf", "otf", "woff", "woff2", "eot",
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "exe", "dll", "so", "dylib", "a",
    "o", "obj", "class", "pyc", "pyo", "elc", "beam", "wasm", "bin", "dat", "db", "sqlite",
    "sqlite3", "iso", "dmg",
];

/// Name-only exclusion for discovery; content sniffing belongs to file loading.
pub(crate) fn excluded_listing_path(path: &Path) -> bool {
    path.extension().is_some_and(is_hidden_extension)
}

/// Whether `extension` is in [`HIDDEN_EXTENSIONS`].
pub(crate) fn is_hidden_extension(extension: &std::ffi::OsStr) -> bool {
    HIDDEN_EXTENSIONS
        .iter()
        .any(|hidden| extension.eq_ignore_ascii_case(hidden))
}

/// The one rule every file listing uses to hide binary files: a hidden
/// extension ([`HIDDEN_EXTENSIONS`]), or, for a file with no extension, a
/// leading sample the viewer
/// itself would refuse ([`pere_text::looks_binary`]). A file with any other
/// extension counts as text: sniffing those too cost about 1.5 s warm and
/// 27 s cold over 130 000 files, against 30 ms for the extensionless ones.
/// It reads files, so it runs in the scan's background job only.
pub(crate) fn is_binary(path: &Path) -> bool {
    match path.extension() {
        None => sniffed_binary(path),
        Some(extension) => is_hidden_extension(extension),
    }
}

/// Whether the first bytes of the file at `path` are binary; an unreadable
/// file is not.
fn sniffed_binary(path: &Path) -> bool {
    use std::io::Read;
    let mut sample = [0_u8; 8192];
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(read) = file.read(&mut sample) else {
        return false;
    };
    pere_text::looks_binary(&sample[..read])
}

/// Resource metadata is interpreted by the mode loader, never by a view.
/// Reads only the built-in catalog, for tests.
#[cfg(test)]
pub(crate) fn builtin_mode_for_resource(
    path: &std::path::Path,
    resource: &crate::resource::ResourceData,
) -> std::io::Result<&'static MajorMode> {
    Catalog::BUILTIN.mode_for_resource(path, resource)
}

#[cfg(test)]
pub(crate) use builtin_mode_for_resource as mode_for_resource;

#[cfg(test)]
pub(crate) use builtin_mode_for_content as mode_for_content;

#[cfg(test)]
pub(crate) use builtin_mode_for as mode_for;

#[cfg(test)]
pub(crate) use builtin_listing_icon as listing_icon;

#[cfg(test)]
mod tests;
