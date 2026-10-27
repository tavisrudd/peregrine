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
use crate::source_outline::{self, Grammar, Symbol, TagsOutline};
use crate::ts_highlight::TreeSitterColour;
use crate::tui::{faces, faces::FaceId, keymap::Command};
use crate::xref::{
    ctags::Ctags,
    dumb_jump::{rules as definition_rules, rules::DefinitionRules, DumbJump},
    locals::{Locals, LocalsGrammar},
    lsp::{LanguageServer, Lsp, RaMultiplex},
    tags::TagsGrammar,
    XrefBackend,
};
use std::{
    borrow::Cow,
    fmt, io,
    ops::Range,
    path::{Path, PathBuf},
};

/// A key sequence in Emacs notation and the command it runs.
pub(crate) type KeyBinding = (&'static str, Command);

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
    icon: Option<Icon>,
    document: Option<&'static dyn Document>,
    actions: Option<&'static dyn PreparedActionFacts>,
    elements: Option<&'static dyn Elements>,
    symbols: Option<&'static dyn Symbols>,
    outline_presentation: Option<&'static dyn OutlinePresentation>,
    row_projection: Option<&'static dyn RowProjection>,
    comment_links: Option<&'static dyn CommentLinks>,
    highlight: Option<&'static dyn Highlight>,
    definition_rules: Option<&'static DefinitionRules>,
    xref_backends: Option<&'static [&'static dyn XrefBackend]>,
    locals: Option<&'static LocalsGrammar>,
    tags: Option<&'static TagsGrammar>,
    /// Loader modes that share project-search files use one explicit family.
    xref_family: Option<&'static MajorMode>,
    language_server: Option<&'static LanguageServer>,
    /// Characters besides letters, digits and `_` that a symbol of this
    /// mode's text may contain, as in Emacs's syntax table: `-` in Lisp.
    symbol_chars: Option<&'static str>,
    keyword_faces: Option<&'static dyn KeywordFaces>,
    special: Option<&'static dyn Special>,
    preparation: Option<&'static dyn runtime::Preparation>,
    query_blocks: Option<&'static dyn crate::query::QueryBlocks>,
    query_entries: Option<&'static dyn crate::query::QueryEntries>,
    survey: Option<&'static dyn Survey>,
    entries: Option<&'static dyn crate::tui::entry_view::EntrySource>,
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

impl MajorMode {
    /// A mode with no capabilities of its own, for struct update syntax.
    const BASE: Self = Self {
        name: Name::core(""),
        label: "",
        doc: None,
        parent: None,
        close_on_departure: false,
        keys: &[],
        icon: None,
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
    pub(crate) fn create_runtime(&'static self, path: &Path) -> runtime::Runtime {
        let preparation = if self.special().is_some() {
            None
        } else {
            self.lineage().find_map(|mode| mode.preparation)
        };
        runtime::Runtime::new(self, path, preparation)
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
        Some((tags, self.symbols()?.language()?))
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
    /// this mode's text: the mode's locals query and its outline grammar.
    pub(crate) fn locals(&'static self) -> Option<(&'static LocalsGrammar, tree_sitter::Language)> {
        let grammar = self.lineage().find_map(|mode| mode.locals)?;
        Some((grammar, self.symbols()?.language()?))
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

    /// The static `--print` rendering of prepared text: a title header and
    /// the body, in this mode's paragraph layout.
    pub(crate) fn render_preview(
        &'static self,
        source: &crate::document::OutlineDocument,
        path: &Path,
        width: usize,
        color: bool,
        decorations: crate::render::Decorations,
    ) -> String {
        let layout = crate::render::ParagraphLayout::for_mode(self).with_decorations(decorations);
        let literals = source.literals().view(0..source.len());
        crate::render::render_document_named(
            source,
            literals,
            path,
            source.resource().name.as_deref(),
            layout,
            width,
            color,
        )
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
        if crate::render::starts_ascii_ci(opener, "#+begin_") {
            let kind = opener[8..].split_whitespace().next().unwrap_or("");
            fragment.push_str("#+end_");
            fragment.push_str(kind);
            fragment.push('\n');
        }
    }
}

/// The window keys every buffer has: `fundamental-mode`'s map.
static WINDOW_KEYS: &[KeyBinding] = &[
    ("ESC", Command::MenuCancel),
    ("C-g", Command::MenuCancel),
    ("RET", Command::OrgEnter),
    ("t", Command::ToggleTree),
    ("T", Command::HideTree),
    ("r", Command::ShowMarks),
    ("b", Command::PopMark),
    ("[", Command::PreviousBuffer),
    ("]", Command::NextBuffer),
    ("z", Command::NarrowToSubtreeToggle),
    ("w", Command::Widen),
    ("l", Command::NextSibling),
    ("n", Command::NextSibling),
    ("h", Command::PreviousSibling),
    ("p", Command::PreviousSibling),
    ("u", Command::UpHeading),
    ("/", Command::IsearchForward),
    ("C-s", Command::IsearchForward),
    ("C-r", Command::IsearchReverse),
    ("C-l", Command::RecenterOrReload),
    ("SPC", Command::PageDown),
    ("<home>", Command::Start),
    ("<end>", Command::End),
    ("G", Command::End),
    ("<down>", Command::LineDown),
    ("<up>", Command::LineUp),
    ("<next>", Command::HalfPageDown),
    ("<prior>", Command::HalfPageUp),
    ("k", Command::LineDown),
    ("j", Command::LineUp),
    ("M-t", Command::SearchHeadings),
    ("M-<right>", Command::FoldChildren),
    ("M-<left>", Command::UnfoldChildren),
];

/// The outline keys of a document mode: headings, items and folds.
static OUTLINE_KEYS: &[KeyBinding] = &[
    ("M-/", Command::KillBuffer),
    ("TAB", Command::OrgCycle),
    ("<backtab>", Command::OrgShifttab),
    ("S-<backtab>", Command::OrgShifttab),
    ("k", Command::NextItem),
    ("j", Command::PreviousItem),
    ("RET", Command::OrgEnter),
    ("f 0", Command::FoldLevel(0)),
    ("f 1", Command::FoldLevel(1)),
    ("f 2", Command::FoldLevel(2)),
    ("f 3", Command::FoldLevel(3)),
    ("f 4", Command::FoldLevel(4)),
    ("f 5", Command::FoldLevel(5)),
    ("f <right>", Command::FoldMoreLevels),
    ("f <up>", Command::FoldMoreLevels),
    ("f <left>", Command::FoldFewerLevels),
    ("f <down>", Command::FoldFewerLevels),
];

/// Org's outline bindings plus its drawer and link-preview toggles.
const ORG_KEYS: [KeyBinding; OUTLINE_KEYS.len() + 2] = {
    let mut keys = [OUTLINE_KEYS[0]; OUTLINE_KEYS.len() + 2];
    let mut index = 0;
    while index < OUTLINE_KEYS.len() {
        keys[index] = OUTLINE_KEYS[index];
        index += 1;
    }
    keys[OUTLINE_KEYS.len()] = ("d", Command::ToggleDrawers);
    keys[OUTLINE_KEYS.len() + 1] = ("x p", Command::OrgLinkPreviewMode);
    keys
};

/// `*log*` and `*help*` close like a menu, besides `q`.
static CLOSE_KEYS: &[KeyBinding] = &[("ESC", Command::KillBuffer), ("C-g", Command::KillBuffer)];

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
    /// The element at the line starting at byte `line` of `section`, the
    /// prepared text from a heading line (or the start of the buffer) to
    /// the next heading. Org's rules by default, which Markdown's
    /// projection to Org follows too.
    fn element_at(&self, section: &str, line: usize) -> Element {
        crate::org_scan::element_at(section, line)
    }

    /// The plain list item whose first line starts at byte `line` of
    /// `section`, then its sub-items at every depth, in order: what
    /// `org-cycle` folds on an [`Element::Item`]. Org's list rules by
    /// default ([`crate::org_scan::list_items`]), which the renderer's item
    /// folds follow too.
    fn list_items(&self, section: &str, line: usize) -> Vec<crate::org_scan::ListItem> {
        crate::org_scan::list_items(section, line)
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
/// `#+ov_survey: t` keyword.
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

/// A mode whose text has a symbol outline, as imenu's index.
pub(crate) trait Symbols: Sync {
    /// The symbols of `source`, in order, with their nesting depth.
    fn symbols(&self, source: &[u8]) -> Vec<Symbol>;

    /// Whether cold synchronous callers must enter the shared worker envelope.
    fn requires_worker(&self) -> bool {
        false
    }

    /// The tree-sitter grammar the symbols come from, if any.
    fn language(&self) -> Option<tree_sitter::Language> {
        None
    }

    /// Whether a run of whole top-level items parses the same alone as in
    /// its file (see `Grammar::by_piece`).
    fn pieces(&self) -> bool {
        false
    }

    /// The symbols of `source` walked from `root`, a parse of all of it with
    /// [`Self::language`]'s grammar that its owner made anyway (the source
    /// view parses once for outline and colours); None when the outline
    /// does not come from such a tree.
    fn tree_symbols(&self, _root: tree_sitter::Node<'_>, _source: &[u8]) -> Option<Vec<Symbol>> {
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
struct RustHighlight;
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
        Some("Conf")
    }
}

impl Highlight for RustHighlight {
    fn syntax(&self) -> Option<&'static str> {
        Some("Rust")
    }
    fn full_pass(&self) -> bool {
        true
    }

    fn typed_rows(&self) -> bool {
        true
    }

    fn tree_sitter(&self) -> Option<&'static TreeSitterColour> {
        Some(&RUST_COLOUR)
    }
}

/// tree-sitter-rust with the matcher generated from its highlight query and
/// the refinements in `src/ts_highlight/rust.scm`.
pub(crate) static RUST_COLOUR: TreeSitterColour = TreeSitterColour {
    language: || tree_sitter_rust::LANGUAGE.into(),
    visit: crate::ts_highlight::rust::visit,
    capture_names: crate::ts_highlight::rust::CAPTURE_NAMES,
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
    /// The SGR sequence of `keyword`'s face, if the mode gives it one.
    fn face(&self, keyword: &str) -> Option<&'static str>;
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
    pub(crate) interaction_statistics: Option<(u64, &'a crate::document::Projection<'static>)>,
    /// The session's key bindings, which `*help*` lists.
    pub(crate) keymap: &'a crate::tui::keymap::Keymap,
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
            keymap: KEYMAP.get_or_init(crate::tui::keymap::Keymap::document_defaults),
            mode: &FUNDAMENTAL_MODE,
        }
    }
}

/// How the session makes a generated buffer's text from its data.
pub(crate) trait Generator: Sync {
    /// An optional named command for explicitly refreshing this generated buffer.
    fn refresh_command(&self) -> Option<Command> {
        None
    }

    /// Generated content carries filesystem defaults separately from source proof.
    fn content(&self, session: &SessionData) -> GeneratedContent {
        GeneratedContent {
            projection: self.generate(session),
            navigation: session.navigation.cloned(),
        }
    }
    /// A number that changes whenever the data the text is made from
    /// changes: a shown buffer is generated again only when it differs from
    /// the one its text was made at. This runs on every pass of the event
    /// loop, so it must be cheap.
    fn version(&self, session: &SessionData) -> u64;

    /// The buffer's text, as its mode reads it: already the mode's
    /// projection, with the literal spans of its free text.
    fn generate(&self, session: &SessionData) -> crate::document::Projection<'static>;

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
    fn refresh_command(&self) -> Option<Command> {
        Some(Command::RefreshInteractionStats)
    }

    fn version(&self, session: &SessionData) -> u64 {
        session
            .interaction_statistics
            .map_or(0, |(version, _)| version)
    }

    fn generate(&self, session: &SessionData) -> crate::document::Projection<'static> {
        session.interaction_statistics.map_or_else(
            || crate::document::Projection::generated(
                "* Interaction statistics\nNo snapshot captured. Run M-x interaction-stats to capture one.\n".to_owned(),
                Vec::new(),
            ),
            |(_, projection)| projection.clone(),
        )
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

pub(crate) static TEXT_MODE: MajorMode = MajorMode {
    name: Name::core("text-mode"),
    label: "Text",
    doc: Some("Raw text, as prose"),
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
    parent: Some(&FUNDAMENTAL_MODE),
    highlight: Some(&ConfigHighlight),
    comment_links: Some(&CommonCommentLinks),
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
    parent: Some(&TEXT_MODE),
    keys: &ORG_KEYS,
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
        glyph: "",
        face: faces::MODELINE_ICON_MARKDOWN,

        listing: faces::DIRECTORY_ENTRY_MARKDOWN,
    }),
    parent: Some(&TEXT_MODE),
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

pub(crate) static RUST_MODE: MajorMode = MajorMode {
    name: Name::core("rust-mode"),
    label: "Rust",
    doc: Some("Rust source with its symbol outline"),
    definition_rules: Some(&definition_rules::RUST),
    highlight: Some(&RustHighlight),
    symbols: Some(&Grammar {
        language: || tree_sitter_rust::LANGUAGE.into(),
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

pub(crate) static PYTHON_MODE: MajorMode = MajorMode {
    name: Name::core("python-mode"),
    label: "Python",
    highlight: Some(&SyntaxHighlight("Python")),
    doc: Some("Python source with its symbol outline"),
    definition_rules: Some(&definition_rules::PYTHON),
    symbols: Some(&Grammar {
        language: || tree_sitter_python::LANGUAGE.into(),
        outline: source_outline::declarations,
        by_piece: true,
        nesting: None,
    }),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_PYTHON,

        listing: faces::DIRECTORY_ENTRY_PYTHON,
    }),
    locals: Some(&PYTHON_LOCALS),
    tags: Some(&PYTHON_TAGS),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

pub(crate) static JS_MODE: MajorMode = MajorMode {
    name: Name::core("js-mode"),
    label: "JavaScript",
    highlight: Some(&SyntaxHighlight("js")),
    doc: Some("JavaScript source with its symbol outline"),
    definition_rules: Some(&definition_rules::SCRIPT),
    symbols: Some(&Grammar {
        language: || tree_sitter_javascript::LANGUAGE.into(),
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

pub(crate) static TYPESCRIPT_MODE: MajorMode = MajorMode {
    name: Name::core("typescript-mode"),
    label: "TypeScript",
    highlight: Some(&SyntaxHighlight("TypeScript")),
    doc: Some("TypeScript source with its symbol outline"),
    definition_rules: Some(&definition_rules::SCRIPT),
    symbols: Some(&Grammar {
        language: || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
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

pub(crate) static TSX_MODE: MajorMode = MajorMode {
    name: Name::core("tsx-mode"),
    label: "TSX",
    highlight: Some(&SyntaxHighlight("tsx")),
    doc: Some("TypeScript JSX source with its symbol outline"),
    symbols: Some(&Grammar {
        language: || tree_sitter_typescript::LANGUAGE_TSX.into(),
        outline: source_outline::declarations,
        by_piece: true,
        nesting: None,
    }),
    locals: Some(&TSX_LOCALS),
    tags: Some(&TSX_TAGS),
    parent: Some(&TYPESCRIPT_MODE),
    ..MajorMode::BASE
};

pub(crate) static GO_MODE: MajorMode = MajorMode {
    name: Name::core("go-mode"),
    label: "Go",
    highlight: Some(&SyntaxHighlight("Go")),
    doc: Some("Go source with its symbol outline"),
    definition_rules: Some(&definition_rules::GO),
    symbols: Some(&Grammar {
        language: || tree_sitter_go::LANGUAGE.into(),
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
pub(crate) static C_MODE: MajorMode = MajorMode {
    name: Name::core("c-mode"),
    label: "C",
    highlight: Some(&SyntaxHighlight("C")),
    doc: Some("C source with its symbol outline"),
    symbols: Some(&TagsOutline::new(
        || tree_sitter_c::LANGUAGE.into(),
        &C_TAGS,
    )),
    tags: Some(&C_TAGS),
    definition_rules: Some(&definition_rules::C),
    locals: Some(&C_LOCALS),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static BASH_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/bash.scm"));
pub(crate) static BASH_MODE: MajorMode = MajorMode {
    name: Name::core("bash-mode"),
    label: "Bash",
    highlight: Some(&SyntaxHighlight("bash")),
    doc: Some("Bash source with its symbol outline"),
    symbols: Some(&TagsOutline::new(
        || tree_sitter_bash::LANGUAGE.into(),
        &BASH_TAGS,
    )),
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
pub(crate) static SQL_MODE: MajorMode = MajorMode {
    name: Name::core("sql-mode"),
    label: "SQL",
    highlight: Some(&SyntaxHighlight("SQL")),
    doc: Some("SQL source with its symbol outline"),
    symbols: Some(&TagsOutline::new(
        || tree_sitter_sequel::LANGUAGE.into(),
        &SQL_TAGS,
    )),
    tags: Some(&SQL_TAGS),
    definition_rules: Some(&definition_rules::SQL),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static HASKELL_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/haskell.scm"));
pub(crate) static HASKELL_MODE: MajorMode = MajorMode {
    name: Name::core("haskell-mode"),
    label: "Haskell",
    highlight: Some(&SyntaxHighlight("Haskell")),
    doc: Some("Haskell source with its symbol outline"),
    symbols: Some(&TagsOutline::new(
        || tree_sitter_haskell::LANGUAGE.into(),
        &HASKELL_TAGS,
    )),
    tags: Some(&HASKELL_TAGS),
    definition_rules: Some(&definition_rules::HASKELL),
    symbol_chars: Some("'"),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static LEAN_TAGS: TagsGrammar =
    TagsGrammar::with_name_delimiters(include_str!("xref/tags/lean.scm"), &[("«", "»")]);
pub(crate) static LEAN_MODE: MajorMode = MajorMode {
    name: Name::core("lean-mode"),
    label: "Lean",
    highlight: Some(&SyntaxHighlight("Lean")),
    doc: Some("Lean source with its symbol outline"),
    symbols: Some(&TagsOutline::new(
        || tree_sitter_lean4::LANGUAGE.into(),
        &LEAN_TAGS,
    )),
    tags: Some(&LEAN_TAGS),
    definition_rules: Some(&definition_rules::LEAN),
    locals: Some(&LEAN_LOCALS),
    symbol_chars: Some("'"),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static NUSHELL_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/nushell.scm"));
pub(crate) static NUSHELL_MODE: MajorMode = MajorMode {
    name: Name::core("nushell-mode"),
    label: "Nushell",
    // The shipped syntax pack has no Nushell grammar. Select plain explicitly
    // so both the viewer and Bat's CLI adapter ignore misleading filenames.
    highlight: Some(&SyntaxHighlight("Plain Text")),
    doc: Some("Nushell source with its symbol outline"),
    symbols: Some(&TagsOutline::new(
        || tree_sitter_nu::LANGUAGE.into(),
        &NUSHELL_TAGS,
    )),
    tags: Some(&NUSHELL_TAGS),
    definition_rules: Some(&definition_rules::NUSHELL),
    locals: Some(&NUSHELL_LOCALS),
    symbol_chars: Some("-"),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

static LATEX_TAGS: TagsGrammar =
    TagsGrammar::with_name_delimiters(include_str!("xref/tags/latex.scm"), &[("{", "}")]);
pub(crate) static LATEX_MODE: MajorMode = MajorMode {
    name: Name::core("latex-mode"),
    label: "LaTeX",
    highlight: Some(&SyntaxHighlight("LaTeX")),
    doc: Some("LaTeX source with its symbol outline"),
    symbols: Some(&TagsOutline::new(
        || tree_sitter_latex::LANGUAGE.into(),
        &LATEX_TAGS,
    )),
    tags: Some(&LATEX_TAGS),
    definition_rules: Some(&definition_rules::LATEX),
    symbol_chars: Some("\\:-"),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

pub(crate) static JSON_MODE: MajorMode = MajorMode {
    name: Name::core("json-mode"),
    label: "JSON",
    highlight: Some(&SyntaxHighlight("JSON")),
    doc: Some("JSON data with its key outline"),
    symbols: Some(&Grammar {
        language: || tree_sitter_json::LANGUAGE.into(),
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

pub(crate) static TOML_MODE: MajorMode = MajorMode {
    name: Name::core("toml-mode"),
    label: "TOML",
    highlight: Some(&SyntaxHighlight("TOML")),
    doc: Some("TOML data with its table outline"),
    symbols: Some(&Grammar {
        language: || tree_sitter_toml_ng::LANGUAGE.into(),
        outline: source_outline::toml_outline,
        by_piece: false,
        nesting: None,
    }),
    icon: Some(Icon {
        glyph: "",
        face: faces::MODELINE_ICON_TOML,

        listing: faces::DIRECTORY_ENTRY_TOML,
    }),
    parent: Some(&PROG_MODE),
    ..MajorMode::BASE
};

pub(crate) static EMACS_LISP_MODE: MajorMode = MajorMode {
    name: Name::core("emacs-lisp-mode"),
    label: "ELisp",
    doc: Some("Emacs Lisp source with its definition outline"),
    definition_rules: Some(&definition_rules::EMACS_LISP),
    highlight: Some(&ElispHighlight),
    symbols: Some(&Grammar {
        language: || tree_sitter_elisp::LANGUAGE.into(),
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
    keys: &[
        ("m", Command::StartMemorySampling),
        ("M", Command::StopMemorySampling),
        ("RET", Command::InspectAction),
        ("ESC", Command::KillBuffer),
        ("C-g", Command::KillBuffer),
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
        ("RET", Command::InspectAction),
        ("q", Command::KillBuffer),
        ("C-g", Command::KillBuffer),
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
    keys: &[
        ("<directory-row> <down-mouse-1>", Command::EntrySelectRow),
        ("<directory-row> <wheel-up>", Command::MenuPrevious),
        ("<directory-row> <wheel-down>", Command::MenuNext),
        ("C-s", Command::EntryNextMatch),
        ("C-r", Command::EntryPreviousMatch),
        ("ESC", Command::BuryBuffer),
        ("C-g", Command::BuryBuffer),
        ("RET", Command::MenuAccept),
        ("<down>", Command::MenuNext),
        ("<up>", Command::MenuPrevious),
        ("C-l", Command::EntryParent),
        ("M-h", Command::EntryHidden),
        ("M-i", Command::EntryIgnore),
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

    fn generate(&self, session: &SessionData) -> crate::document::Projection<'static> {
        crate::document::Projection::generated(
            format!("* Tally\n{} messages\n", session.log.entry_count()),
            Vec::new(),
        )
    }
}

/// The named directory command and its startup key binding are loader data.
pub(crate) const OPEN_DIRECTORY: Command = Command::SetMajorMode(&DIRECTORY_MODE);
pub(crate) const COMMAND_BINDINGS: &[(&str, Command)] = &[
    ("x f", OPEN_DIRECTORY),
    ("C-x C-f", OPEN_DIRECTORY),
    ("x d", OPEN_DIRECTORY),
    ("<modeline-filename> <down-mouse-1>", OPEN_DIRECTORY),
];

/// Every major mode, as the keymap binds their maps.
pub(crate) static MODES: &[&MajorMode] = &[
    &FUNDAMENTAL_MODE,
    &TEXT_MODE,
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
enum Pattern {
    /// The whole path, for a virtual buffer.
    Path(&'static str),
    /// The file name.
    Name(&'static str),
    /// The extension, ignoring case.
    Extension(&'static str),
    /// A commit's virtual path (see [`git_show_location`]).
    Commit,
}

/// The file type rules, like Emacs's `auto-mode-alist`: the first match
/// picks the mode, and a path no rule matches gets `fundamental-mode`.
static RULES: &[(Pattern, &MajorMode)] = &[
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
    (Pattern::Extension("org"), &ORG_MODE),
    (Pattern::Extension("org_archive"), &ORG_MODE),
    (Pattern::Extension("md"), &MARKDOWN_MODE),
    (Pattern::Extension("markdown"), &MARKDOWN_MODE),
    (Pattern::Extension("txt"), &TEXT_MODE),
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
    (Pattern::Name(".env"), &CONF_MODE),
    (Pattern::Name(".editorconfig"), &CONF_MODE),
    (Pattern::Name(".gitconfig"), &CONF_MODE),
    (Pattern::Name(".gitmodules"), &CONF_MODE),
    (Pattern::Name(".npmrc"), &CONF_MODE),
    (Pattern::Name(".yarnrc"), &CONF_MODE),
    (Pattern::Extension("rs"), &RUST_MODE),
    (Pattern::Extension("py"), &PYTHON_MODE),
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
    (Pattern::Extension("sh"), &BASH_MODE),
    (Pattern::Extension("bash"), &BASH_MODE),
    (Pattern::Extension("sql"), &SQL_MODE),
    (Pattern::Extension("hs"), &HASKELL_MODE),
    (Pattern::Extension("hs-boot"), &HASKELL_MODE),
    (Pattern::Extension("lean"), &LEAN_MODE),
    (Pattern::Extension("nu"), &NUSHELL_MODE),
    (Pattern::Extension("tex"), &LATEX_MODE),
    (Pattern::Extension("sty"), &LATEX_MODE),
    (Pattern::Extension("cls"), &LATEX_MODE),
    (Pattern::Extension("json"), &JSON_MODE),
    (Pattern::Extension("jsonc"), &JSON_MODE),
    (Pattern::Extension("toml"), &TOML_MODE),
    (Pattern::Extension("el"), &EMACS_LISP_MODE),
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

impl Pattern {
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
        }
    }
}

/// The virtual path of a commit's buffer in the repository at `root`.
pub(crate) fn git_show_virtual_path(root: &Path, sha: &str) -> PathBuf {
    root.join(".git").join("org-view-commit").join(sha)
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
        || path.parent()?.file_name()? != "org-view-commit"
        || path.parent()?.parent()?.file_name()? != ".git"
    {
        return None;
    }
    Some((path.parent()?.parent()?.parent()?, sha))
}

/// Globs for the files the loader gives `mode`, by extension, such as
/// `*.rs`, for searches that stay within one file type.
pub(crate) fn file_globs(mode: &'static MajorMode) -> Vec<String> {
    RULES
        .iter()
        .filter_map(|(pattern, rule_mode)| match pattern {
            Pattern::Extension(extension) if rule_mode.xref_family() == mode.xref_family() => {
                Some(format!("*.{extension}"))
            }
            _ => None,
        })
        .collect()
}

/// Globs for the files whose mode's text is Org as written, such as
/// `*.org`, for the Org ID lookup.
pub(crate) fn org_source_globs() -> Vec<String> {
    RULES
        .iter()
        .filter_map(|(pattern, mode)| match pattern {
            Pattern::Extension(extension) if mode.org_source() => Some(format!("*.{extension}")),
            _ => None,
        })
        .collect()
}

/// Listing presentation follows the same mode loader and icon descriptors;
/// the returned icon's `face` is the listing face.
pub(crate) fn listing_icon(path: &Path, directory: bool) -> Icon {
    let icon = if directory {
        DIRECTORY_MODE.icon()
    } else {
        mode_for(path).icon()
    };
    Icon {
        face: icon.listing,
        ..icon
    }
}

/// The major mode a buffer visiting `path` starts in.
pub(crate) fn mode_for(path: &Path) -> &'static MajorMode {
    let facts = PathMatch::new(path);
    RULES
        .iter()
        .find(|(pattern, _)| pattern.matches(&facts))
        .map_or(&FUNDAMENTAL_MODE, |(_, mode)| *mode)
}

/// Content declarations and signatures are interpreted only by the loader.
pub(crate) fn mode_for_content(path: &Path, content: &[u8]) -> &'static MajorMode {
    detection::mode_for_bytes(path, content)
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
    current: &'static MajorMode,
    path: &Path,
    resource: Option<&crate::resource::ResourceData>,
) -> io::Result<&'static MajorMode> {
    if current == &FUNDAMENTAL_MODE {
        resource.map_or_else(
            || Ok(mode_for(path)),
            |resource| mode_for_resource(path, resource),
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

/// The virtual path of the buffer standard input fills, in `directory`, which
/// links and other relative paths resolve against. The file name carries the
/// extension of a file type rule for `mode`, so [`mode_for`] gives the buffer
/// that mode like any file's. The name is never a real file's, so reading a
/// real file of the same directory is never answered from standard input.
pub(crate) fn stdin_path(directory: &Path, mode: &MajorMode) -> PathBuf {
    let extension = RULES.iter().find_map(|(pattern, rule_mode)| match pattern {
        Pattern::Extension(extension) if std::ptr::eq(*rule_mode, mode) => Some(*extension),
        _ => None,
    });
    directory.join(match extension {
        Some(extension) => format!("{STDIN_NAME}.{extension}"),
        None => STDIN_NAME.to_owned(),
    })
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
/// itself would refuse ([`ov_text::looks_binary`]). A file with any other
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
    ov_text::looks_binary(&sample[..read])
}

/// Resource metadata is interpreted by the mode loader, never by a view.
pub(crate) fn mode_for_resource(
    path: &std::path::Path,
    resource: &crate::resource::ResourceData,
) -> std::io::Result<&'static MajorMode> {
    if let Some(mime) = &resource.mime {
        mode_for_type(mime).map_err(std::io::Error::other)
    } else {
        Ok(mode_for_content(path, &resource.bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::is_tui_test_suite;

    #[test]
    fn configuration_names_share_format_detection_and_only_fallback_to_conf() {
        for name in [
            "app.conf",
            "app.CONF",
            "app.ini",
            "app.cfg",
            "app.properties",
            "app.desktop",
            "app.service",
            "app.socket",
            "app.timer",
            "app.target",
            "app.mount",
            "app.automount",
            "app.network",
            "app.netdev",
            ".env",
            ".editorconfig",
            ".gitconfig",
            ".gitmodules",
            ".npmrc",
            ".yarnrc",
        ] {
            let mode = mode_for(Path::new(name));
            assert_eq!(mode, &CONF_MODE, "{name}");
            assert_eq!(mode.highlight().syntax(), None);
            assert_eq!(mode.highlight().fallback_syntax(), Some("Conf"));
            assert!(mode.row_projection().configurable_wrap());
        }
        assert_eq!(mode_for(Path::new("unknown.document")), &FUNDAMENTAL_MODE);
        assert_eq!(mode_for(Path::new("data.toml")), &TOML_MODE);
        assert_eq!(mode_for(Path::new("data.yaml")), &YAML_MODE);
    }

    #[test]
    fn directory_mode_has_entries_without_org_action_capabilities() {
        assert!(DIRECTORY_MODE.entries().is_some());
        assert!(DIRECTORY_MODE.document().is_some());
        assert!(DIRECTORY_MODE.special().is_some());
        assert!(DIRECTORY_MODE.query_blocks().is_none());
        assert!(DIRECTORY_MODE.query_entries().is_none());
        assert!(DIRECTORY_MODE.survey().is_none());
        assert!(!DIRECTORY_MODE
            .lineage_names()
            .any(|name| name == ORG_MODE.name));
    }

    #[test]
    fn outline_presentation_inherits_a_mode_label() {
        struct Preamble;
        impl OutlinePresentation for Preamble {
            fn front_matter_label(&self) -> &'static str {
                "Preamble"
            }
        }
        static PARENT: MajorMode = MajorMode {
            outline_presentation: Some(&Preamble),
            ..MajorMode::BASE
        };
        static CHILD: MajorMode = MajorMode {
            parent: Some(&PARENT),
            ..MajorMode::BASE
        };
        assert_eq!(
            CHILD.outline_presentation().front_matter_label(),
            "Preamble"
        );
        assert_eq!(
            RUST_MODE.outline_presentation().front_matter_label(),
            "Front Matter"
        );
        assert_eq!(
            ORG_MODE.outline_presentation().front_matter_label(),
            "Front Matter"
        );
    }

    #[test]
    fn binary_files_are_hidden_by_extension_or_content() {
        let root = std::env::temp_dir().join(format!("ov-binary-rule-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = root.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        for name in [
            "a.png", "b.PNG", "c.Gz", "d.tar", "e.PdF", "f.wasm", "g.beam", "h.ELC",
        ] {
            assert!(is_binary(&write(name, b"plain text")), "{name}");
        }
        for name in ["k.svg", "l.rs", "i.weird", "j.org", "Makefile"] {
            assert!(!is_binary(&write(name, b"text\n")), "{name}");
        }
        assert!(is_binary(&write("blob", b"ab\0cd")));
        assert!(!is_binary(&write("notes", b"just words\n")));
        assert!(!is_binary(&root.join("missing")));
        // A missing file with a binary extension is still hidden by name alone.
        assert!(is_binary(&root.join("gone.zip")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn loader_picks_modes_from_file_type_rules() {
        for (path, mode) in [
            ("note.org", &ORG_MODE),
            ("NOTE.ORG", &ORG_MODE),
            ("old.org_archive", &ORG_MODE),
            ("README.md", &MARKDOWN_MODE),
            ("notes.markdown", &MARKDOWN_MODE),
            ("notes.txt", &TEXT_MODE),
            ("config.yaml", &YAML_MODE),
            ("config.YML", &YAML_MODE),
            ("src/main.rs", &RUST_MODE),
            ("tool.py", &PYTHON_MODE),
            ("app.js", &JS_MODE),
            ("app.cjs", &JS_MODE),
            ("app.jsx", &JS_MODE),
            ("app.mjs", &JS_MODULE_MODE),
            ("app.ts", &TYPESCRIPT_MODE),
            ("app.mts", &TYPESCRIPT_MODE),
            ("app.cts", &TYPESCRIPT_MODE),
            ("app.tsx", &TSX_MODE),
            ("main.go", &GO_MODE),
            ("Main.hs", &HASKELL_MODE),
            ("Main.hs-boot", &HASKELL_MODE),
            ("Main.lhs", &FUNDAMENTAL_MODE),
            ("Main.hsc", &FUNDAMENTAL_MODE),
            ("data.json", &JSON_MODE),
            ("data.jsonc", &JSON_MODE),
            ("Cargo.toml", &TOML_MODE),
            ("init.el", &EMACS_LISP_MODE),
            ("Makefile", &FUNDAMENTAL_MODE),
            ("flake.nix", &FUNDAMENTAL_MODE),
            (LOG_PATH, &LOG_MODE),
            (HELP_PATH, &HELP_MODE),
            (INTERACTION_STATS_PATH, &INTERACTION_STATS_MODE),
            ("/tmp/dir/*files*.org", &FILES_MODE),
            ("/repo/.git/org-view-commit/abc1234", &GIT_SHOW_MODE),
        ] {
            assert_eq!(mode_for(Path::new(path)), mode, "{path}");
        }
    }

    #[test]
    fn borrowed_path_matching_preserves_ordered_rule_semantics() {
        fn reference(pattern: &Pattern, path: &Path) -> bool {
            match pattern {
                Pattern::Path(expected) => path == Path::new(expected),
                Pattern::Name(expected) => path.file_name().is_some_and(|name| name == *expected),
                Pattern::Extension(expected) => path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(expected)),
                Pattern::Commit => (|| {
                    let sha = path.file_name()?.to_str()?;
                    if !(7..=40).contains(&sha.len())
                        || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
                        || path.parent()?.file_name()? != "org-view-commit"
                        || path.parent()?.parent()?.file_name()? != ".git"
                    {
                        return None;
                    }
                    path.parent()?.parent()?.parent()?;
                    Some(())
                })()
                .is_some(),
            }
        }

        let mut paths: Vec<PathBuf> = [
            "",
            "/",
            ".",
            "..",
            "/a/..",
            "/a/../",
            "a/./",
            "a.rs/..",
            ".rs",
            "a.rs/",
            "a.rs/.",
            "a.Rs",
            "a.rs.",
            "a.tar.rs",
            "a.rs/unknown",
            "a.unknown",
            "*FILES*.org",
            "nested/*directory*.org",
            "nested/*directory*.ORG",
            "nested/*files*.org/",
            "/repo/.git/org-view-commit/abcdef0",
            "/repo/.git/org-view-commit/ABCDEF0",
            "/repo/.git/org-view-commit/abcdef",
            "/repo/.git/org-view-commit/abcdefg",
            "/repo/.git/org-view-commit/abcdef0.rs",
            "/repo/.GIT/org-view-commit/abcdef0",
            "/repo/org-view-commit/abcdef0",
            "/repo/.git/org-view-commit/0123456789012345678901234567890123456789",
            "/repo/.git/org-view-commit/01234567890123456789012345678901234567890",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        for (pattern, _) in RULES {
            match pattern {
                Pattern::Path(path) => paths.push(PathBuf::from(*path)),
                Pattern::Name(name) => paths.push(Path::new("nested").join(*name)),
                Pattern::Extension(extension) => {
                    paths.push(PathBuf::from(format!("nested/file.{extension}")));
                    paths.push(PathBuf::from(format!(
                        "nested/file.{}",
                        extension.to_uppercase()
                    )));
                }
                Pattern::Commit => {}
            }
        }
        #[cfg(unix)]
        {
            use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
            for bytes in [
                b"nested/\xff.rs".as_slice(),
                b"nested/file.\xff",
                b"\xff/.git/org-view-commit/abcdef0",
            ] {
                paths.push(PathBuf::from(OsStr::from_bytes(bytes)));
            }
        }
        for path in &paths {
            let facts = PathMatch::new(path);
            for (pattern, _) in RULES {
                assert_eq!(
                    pattern.matches(&facts),
                    reference(pattern, path),
                    "{path:?}"
                );
            }
            let expected = RULES
                .iter()
                .find(|(pattern, _)| reference(pattern, path))
                .map_or(&FUNDAMENTAL_MODE, |(_, mode)| *mode);
            assert_eq!(mode_for(path), expected, "{path:?}");
        }
    }

    #[test]
    fn borrowed_mode_lookup_allocates_nothing() {
        let paths = [
            Path::new(LOG_PATH),
            Path::new("nested/*directory*.org"),
            Path::new("nested/file.RS"),
            Path::new("nested/file.unknown"),
            Path::new("/repo/.git/org-view-commit/abcdef0"),
        ];
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                for path in paths {
                    std::hint::black_box(mode_for(std::hint::black_box(path)));
                }
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn comment_link_capability_is_inherited_without_fundamental_processing() {
        assert!(FUNDAMENTAL_MODE.comment_links().is_none());
        for mode in [&TEXT_MODE, &PROG_MODE, &RUST_MODE, &PYTHON_MODE, &YAML_MODE] {
            let syntax = mode
                .comment_links()
                .expect("family supplies comment-link syntax");
            assert_eq!(syntax.comment_start("  // link"), Some(2));
            assert_eq!(syntax.comment_start("let url = \"https://host\""), None);
        }
    }

    #[test]
    fn yaml_retains_fundamental_wrapping_and_exposes_literal_regions() {
        assert!(YAML_MODE.derives_from(&FUNDAMENTAL_MODE));
        assert!(YAML_MODE.row_projection().configurable_wrap());
        let regions = YAML_MODE
            .highlight()
            .embedded_regions(b"run: |\n  echo hello\n", &mut || false)
            .unwrap();
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].lines, 1..2);
        assert_eq!(regions[0].syntax, Some("sh"));
    }

    #[test]
    fn mime_types_give_the_mode_a_file_name_would() {
        let dir = Path::new("/work");
        for (mime, mode) in MIME_TYPES {
            let path = stdin_path(dir, mode_for_type(mime).unwrap());
            assert_eq!(path.parent(), Some(dir), "{mime}");
            assert_eq!(mode_for(&path), *mode, "{mime}");
        }
        let mode = mode_for_type("Text/Markdown; charset=utf-8").unwrap();
        assert_eq!(mode_for(&stdin_path(dir, mode)), &MARKDOWN_MODE);
        let error = mode_for_type("image/png").unwrap_err().to_string();
        assert!(error.contains("image/png"), "{error}");
        assert!(error.contains("text/markdown") && error.contains("text/x-org"));
        assert!(error.contains("short names: org, ") && error.contains(" md"));
    }

    #[test]
    fn short_names_come_from_the_mode_table() {
        for (name, mode) in short_names() {
            assert!(std::ptr::eq(mode_for_type(&name).unwrap(), mode), "{name}");
        }
        for (name, mode) in [
            ("org", &ORG_MODE),
            ("markdown", &MARKDOWN_MODE),
            ("MD", &MARKDOWN_MODE),
            ("text", &TEXT_MODE),
            ("rust", &RUST_MODE),
            ("haskell", &HASKELL_MODE),
            ("hs", &HASKELL_MODE),
            ("rs", &RUST_MODE),
            ("emacs-lisp", &EMACS_LISP_MODE),
        ] {
            assert!(std::ptr::eq(mode_for_type(name).unwrap(), mode), "{name}");
        }
        assert!(mode_for_type("log").is_err());
    }

    #[test]
    fn capabilities_are_inherited_along_the_parent_chain() {
        assert!(LOG_MODE.derives_from(&ORG_MODE));
        assert!(LOG_MODE.derives_from(&FUNDAMENTAL_MODE));
        assert!(!ORG_MODE.derives_from(&PROG_MODE));
        assert!(LOG_MODE.document().is_some());
        assert!(FILES_MODE.document().is_some());
        assert!(TEXT_MODE.document().is_none());
        assert!(RUST_MODE.document().is_none());
        assert!(GIT_SHOW_MODE.document().is_none());
        assert!(GIT_SHOW_MODE.symbols().is_some());
        assert_eq!(&*RUST_MODE.prepare("fn main() {}", None), "fn main() {}");
        assert_eq!(TSX_MODE.icon().glyph, TYPESCRIPT_MODE.icon().glyph);
        assert_eq!(JS_MODULE_MODE.icon().glyph, JS_MODE.icon().glyph);
        assert_eq!(FILES_MODE.icon().glyph, FUNDAMENTAL_MODE.icon().glyph);
        assert_eq!(GO_MODE.icon().glyph, FUNDAMENTAL_MODE.icon().glyph);
        assert!(TSX_MODE.symbols().is_some());
        assert!(JS_MODULE_MODE.symbols().is_some());
        assert!(PROG_MODE.symbols().is_none());
        assert!(ORG_MODE.symbols().is_none());
        assert!(RUST_MODE.highlight().typed_rows());
        assert!(EMACS_LISP_MODE.highlight().full_pass());
        assert!(!PYTHON_MODE.highlight().full_pass());
        assert_eq!(JS_MODULE_MODE.highlight().syntax(), Some("TypeScript"));
        assert_eq!(JS_MODE.highlight().syntax(), Some("js"));
        assert!(TSX_MODE.definition_rules().is_some());
        assert!(JSON_MODE.definition_rules().is_none());
        assert_eq!(file_globs(&RUST_MODE), ["*.rs"]);
        assert_eq!(file_globs(&HASKELL_MODE), ["*.hs", "*.hs-boot"]);
        assert_eq!(
            file_globs(&TYPESCRIPT_MODE),
            ["*.ts", "*.mts", "*.cts", "*.tsx"]
        );
        assert_eq!(
            file_globs(&JS_MODULE_MODE),
            ["*.js", "*.jsx", "*.cjs", "*.mjs"]
        );
        assert_eq!(file_globs(&JS_MODE), file_globs(&JS_MODULE_MODE));
        assert_eq!(file_globs(&TSX_MODE), file_globs(&TYPESCRIPT_MODE));
        assert_eq!(file_globs(&ORG_MODE), ["*.org", "*.org_archive"]);
        let anchor = |mode: &'static MajorMode| {
            mode.document()?
                .anchor_line("# Remote Heading\n", "#remote-heading")
        };
        assert_eq!(anchor(&MARKDOWN_MODE), Some(1));
        assert_eq!(anchor(&ORG_MODE), None);
        assert!(LOG_MODE.org_source());
        assert!(!MARKDOWN_MODE.org_source());
        assert!(!TEXT_MODE.org_source());
        assert_eq!(org_source_globs(), ["*.org", "*.org_archive"]);
        assert!(LOG_MODE.is_generated());
        assert!(HELP_MODE.is_generated() && HELP_MODE.derives_from(&ORG_MODE));
        assert!(HELP_MODE.org_source());
        assert!(LOG_MODE.generator().is_some_and(|log| log.opens_at_end()));
        assert!(HELP_MODE
            .generator()
            .is_some_and(|help| !help.opens_at_end()));
        assert!(!ORG_MODE.is_generated());
        assert!(GIT_SHOW_MODE
            .special()
            .is_some_and(|special| special.load(Path::new("x"), 80).is_some()));
        assert!(FILES_MODE.is_transient());
        assert!(!LOG_MODE.is_transient());
        assert!(TALLY_MODE.is_generated());
        assert_eq!(
            GIT_SHOW_MODE
                .buffer_name(Path::new("/repo/.git/org-view-commit/abc1234"))
                .as_deref(),
            Some("commit abc1234")
        );
        assert_eq!(
            FILES_MODE
                .buffer_name(Path::new("/a/*files*.org"))
                .as_deref(),
            Some("*files*")
        );
        assert_eq!(RUST_MODE.buffer_name(Path::new("src/main.rs")), None);
        assert_eq!(
            LOG_MODE
                .lineage_names()
                .map(|name| name.render(NameDisplay::Qualified))
                .collect::<Vec<_>>(),
            [
                "core/log-mode",
                "core/org-mode",
                "core/text-mode",
                "core/fundamental-mode"
            ]
        );
    }

    #[test]
    fn interaction_statistics_generator_uses_only_the_captured_snapshot() {
        use crate::tui::interaction_statistics::{Kind, Outcome, Statistics};
        let log = crate::tui::message_log::MessageLog::default();
        let mut session = SessionData::with_log(&log);
        let generator = INTERACTION_STATS_MODE.generator().unwrap();
        assert_eq!(generator.version(&session), 0);
        assert!(generator
            .generate(&session)
            .contains("No snapshot captured"));
        let mut statistics = Statistics::default();
        statistics.record(
            Kind::Key,
            Outcome::Presented,
            std::time::Duration::from_millis(5),
        );
        let snapshot = statistics.snapshot(54);
        session.interaction_statistics = Some((snapshot.version, &snapshot.projection));
        let frozen = generator.generate(&session);
        assert_eq!(generator.version(&session), 1);
        statistics.record(
            Kind::Wheel,
            Outcome::Cancelled,
            std::time::Duration::from_millis(8),
        );
        assert_eq!(generator.version(&session), 1);
        assert_eq!(&*generator.generate(&session), &*frozen);
        let refreshed = statistics.snapshot(54);
        session.interaction_statistics = Some((refreshed.version, &refreshed.projection));
        assert_eq!(generator.version(&session), 2);
        assert_ne!(&*generator.generate(&session), &*frozen);
        assert_eq!(
            INTERACTION_STATS_MODE
                .buffer_name(Path::new(INTERACTION_STATS_PATH))
                .as_deref(),
            Some("*interaction-stats*")
        );
        assert!(INTERACTION_STATS_MODE.derives_from(&ORG_MODE));
        assert!(!generator.opens_at_end());
    }

    #[test]
    fn every_mode_is_registered_once_with_a_unique_name() {
        for (index, mode) in MODES.iter().enumerate() {
            assert!(
                MODES[index + 1..]
                    .iter()
                    .all(|other| other.name != mode.name),
                "{mode:?}"
            );
            assert!(mode.derives_from(&FUNDAMENTAL_MODE), "{mode:?}");
        }
        for (_, mode) in RULES {
            assert!(MODES.contains(mode), "{mode:?}");
        }
        // Modes reached by file loading or an entry factory are commands.
        for mode in MODES {
            assert!(!mode.label.is_empty(), "{mode:?}");
            // Ordinary file modes and entry factories are interactive mode
            // commands; other generated buffers open through their own command.
            assert_eq!(
                mode.doc.is_some(),
                !mode.is_special() || mode.entries().is_some(),
                "{mode:?}"
            );
        }
        assert!(commands().any(|mode| mode == &ORG_MODE));
        assert!(commands().any(|mode| mode == &DIRECTORY_MODE));
        assert!(!commands().any(|mode| mode == &LOG_MODE));
    }

    /// Only the loader knows file types. Outside `src/mode.rs` and its
    /// `src/mode/detection.rs` rule registry, no
    /// production code reads a path's extension, names a file-type
    /// extension in a comparison, a match arm or a glob, names a particular
    /// mode, or compares mode names or labels; `ViewKind` stays gone. A
    /// mode's behaviour is asked of its capabilities instead. The exceptions
    /// are exact: the file picker's junk-file filter (a file filter, not a
    /// mode) and the language names of code blocks, which are a block's
    /// language rather than the buffer's mode.
    #[test]
    fn only_the_loader_names_file_types_or_modes() {
        let sources = crate::test_fixtures::SOURCES;
        assert!(sources.len() > 10, "found {}", sources.len());
        assert!(sources
            .iter()
            .any(|(path, _)| *path == "crates/ov-render/src/lib.rs"));
        for (path, text) in sources {
            // Test-only modules have no production code, and the loader is
            // the one place that may name file types.
            if *path == "src/mode.rs"
                || *path == "src/mode/detection.rs"
                || crate::test_fixtures::TEST_ONLY_SOURCES.contains(path)
                || is_tui_test_suite(path, sources)
            {
                continue;
            }
            if let Err(violation) = check_production_source(path, text) {
                panic!("{violation}");
            }
        }
    }

    #[test]
    fn workspace_crate_sources_cannot_select_file_types_or_modes() {
        let path = "crates/ov-render/src/lib.rs";
        assert!(check_production_source(path, "let ext = path.extension();").is_err());
        assert!(check_production_source(path, "if mode == &ORG_MODE {").is_err());
    }

    #[test]
    fn the_loader_guard_skips_only_registered_tui_test_suites() {
        let registered = "mod canvas;\n\n#[cfg(test)]\nmod tests;\n";
        let production = "mod canvas;\nmod tests;\n";
        let sources = |root| [("src/tui.rs", root)];
        assert!(is_tui_test_suite(
            "src/tui/tests/frame_focus.rs",
            &sources(registered)
        ));
        assert!(is_tui_test_suite("src/tui/tests.rs", &sources(registered)));
        // A production sibling of the suites is still scanned and caught.
        for sibling in [
            "src/tui/testsuite.rs",
            "src/tui/window.rs",
            "src/tests/x.rs",
        ] {
            assert!(!is_tui_test_suite(sibling, &sources(registered)));
            assert!(check_production_source(sibling, "if mode == &ORG_MODE {").is_err());
        }
        // Without the test-only registration the suites are production.
        assert!(!is_tui_test_suite(
            "src/tui/tests/frame_focus.rs",
            &sources(production)
        ));
        assert!(!is_tui_test_suite("src/tui/tests/frame_focus.rs", &[]));
    }

    /// Extensions a file type rule might name, besides the loader's own.
    const COMMON_EXTENSIONS: &[&str] = &[
        "nix", "yaml", "yml", "sh", "bash", "zsh", "fish", "c", "h", "cc", "cpp", "hpp", "java",
        "kt", "rb", "lua", "html", "htm", "css", "scss", "xml", "tex", "csv", "tsv", "sql", "zig",
        "hs", "ml", "clj", "ex", "exs", "erl", "php", "swift", "scala", "dart", "jl", "ini", "cfg",
        "conf", "lock", "log", "pdf", "png", "svg", "rst", "adoc", "diff", "patch",
    ];

    /// The one violation of the loader rule in `text`, the production part
    /// of the file at `path`, if any.
    fn check_production_source(path: &str, text: &str) -> Result<(), String> {
        let production = crate::test_fixtures::production_part(text);
        let extensions: Vec<_> = RULES
            .iter()
            .filter_map(|(pattern, _)| match pattern {
                Pattern::Extension(extension) => Some(regex::escape(extension)),
                _ => None,
            })
            .chain(COMMON_EXTENSIONS.iter().map(|name| (*name).to_owned()))
            .collect();
        let extension = format!(r"(?:{})", extensions.join("|"));
        // A string that is an extension, with or without its dot: in a
        // comparison, as a match arm or alternative, or as a suffix test.
        let bare = format!(r#""\.?{extension}""#);
        let file_type = regex::Regex::new(&format!(
            r"(?:==|!=)\s*{bare}|{bare}\)*\s*(?:==|!=|=>|\|)|\|\s*{bare}|matches!\(.*{bare}|(?:ends_with|strip_suffix|eq_ignore_ascii_case)\(\s*{bare}"
        ))
        .unwrap();
        // Any dotted suffix in a suffix test, and any extension glob.
        let suffix =
            regex::Regex::new(r#"(?:ends_with|strip_suffix)\(\s*"\.\w+"|"!?\*\.\w+"|--glob=\*\."#)
                .unwrap();
        let reads_extension = regex::Regex::new(r"(?:\.|::)extension\b").unwrap();
        let named_mode = regex::Regex::new(r"\b[A-Z][A-Z_]*_MODE\b").unwrap();
        // `.name` or `.label` on either side of a comparison, or matched.
        let field = r"[\w.&*()]*\.(?:name|label)\b";
        let compares_names = regex::Regex::new(&format!(
            r"\.(?:name|label)\s*(?:==|!=)|(?:==|!=)\s*{field}|matches!\(\s*{field}"
        ))
        .unwrap();
        // Exact exceptions: (file, function, what it may do there).
        let in_function = |name: &str| function_lines(production, name);
        let junk_filter = if path == "src/tui/file_picker.rs" {
            in_function("known_junk")
        } else {
            0..0
        };
        let block_languages = if path == "src/render/code.rs" {
            in_function("syntax_extension")
        } else {
            0..0
        };
        const MARKDOWN_BLOCK: &str =
            r#"markdown: syntax_language.is_some_and(|lang| matches!(lang, "md" | "markdown")),"#;
        for (index, line) in production.lines().enumerate() {
            let line = line.trim();
            if line.starts_with("//") {
                continue;
            }
            let at = |what: &str| format!("{what}: {path}:{}: {line}", index + 1);
            if line.contains("ViewKind") {
                return Err(at("names ViewKind"));
            }
            if named_mode.is_match(line) {
                return Err(at("names a mode"));
            }
            if compares_names.is_match(line) {
                return Err(at("compares mode names"));
            }
            if reads_extension.is_match(line) && !junk_filter.contains(&index) {
                return Err(at("reads an extension"));
            }
            let block_language = block_languages.contains(&index)
                || path == "src/render/code.rs" && line == MARKDOWN_BLOCK;
            // A LaTeX command name can coincide with a filename extension.
            // This exact mathematical symbol mapping does not select a mode.
            let math_symbol = path == "src/latex.rs" && line == "\"nu\" => \"ν\",";
            if (file_type.is_match(line) || suffix.is_match(line))
                && !block_language
                && !math_symbol
            {
                return Err(at("names a file type"));
            }
        }
        Ok(())
    }

    /// The zero-based lines of the function `name` in `source`, from its
    /// signature to the closing brace at the signature's indentation.
    fn function_lines(source: &str, name: &str) -> std::ops::Range<usize> {
        let lines: Vec<_> = source.lines().collect();
        let signature = format!("fn {name}(");
        let Some(start) = lines.iter().position(|line| line.contains(&signature)) else {
            return 0..0;
        };
        let indent = lines[start].len() - lines[start].trim_start().len();
        let end = lines[start..]
            .iter()
            .position(|line| line.len() - line.trim_start().len() == indent && line.trim() == "}")
            .map_or(lines.len(), |offset| start + offset + 1);
        start..end
    }

    #[test]
    fn the_loader_guard_catches_each_kind_of_violation() {
        let check = |path: &str, line: &str| check_production_source(path, line).is_err();
        for line in [
            "let kind = ViewKind::of(path);",
            "if mode == &ORG_MODE {",
            "if mode.name == \"org-mode\" {",
            "if \"org-mode\" == mode.name {",
            "if matches!(mode.name, \"org-mode\") {",
            "if mode.label != \"Org\" {",
            "let found = path.extension();",
            "let found = path.to_str().and_then(Path::extension);",
            "Some(\"nix\") => true,",
            "\"yaml\" | \"yml\" => true,",
            "if extension == \"org\" {",
            "if name.ends_with(\".weird\") {",
            "let glob = \"*.org\";",
        ] {
            assert!(check("src/cli.rs", line), "missed: {line}");
        }
        // The exceptions are exact.
        assert!(check(
            "src/tui/file_picker.rs",
            "let found = path.extension();"
        ));
        assert!(!check(
            "src/tui/file_picker.rs",
            "fn known_junk(path: &Path) -> bool {\n    path.extension().is_some()\n}"
        ));
        assert!(check("src/render/code.rs", "\"md\" => true,"));
        assert!(!check(
            "src/render/code.rs",
            "fn syntax_extension(language: &str) -> &str {\n    match language {\n        \"md\" => \"md\",\n    }\n}"
        ));
        assert!(!check("src/cli.rs", "let label = format!(\"x\");"));
    }
}
