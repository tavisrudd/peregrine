//! The application's major modes: the mode descriptors and packages, and
//! the capability traits whose answers name viewer, renderer or xref types.
//!
//! [`MajorMode`], [`pere_core::mode::ModePackage`] and the loader
//! ([`Catalog`]) live in `pere-core`, which names no mode. Each trait here
//! declares its capability key beside it (`dyn Document`, `dyn Special`),
//! and [`ModeCapabilities`] asks a mode for them. The packages in
//! [`packages`] are the only code here that names file types.

pub mod packages;
pub(crate) mod runtime;
mod yaml;

#[cfg(test)]
pub(crate) use packages::TEST_TALLY;
#[cfg(test)]
use packages::VIEWER;
#[cfg(test)]
pub(crate) use packages::{base_faces, directory_faces, lang_faces, org_faces};
use packages::{base_faces::*, directory_faces::*, lang_faces::*, org_faces::*};

use crate::command_name::{CommandRef, KeyBinding, Name};
use crate::commit_outline::CommitOutline;
use crate::faces::{self, FaceId, FaceRef};
use crate::org_scan::StartupVisibility;
use crate::query::{QueryBlocks, QueryEntries};
use crate::source_outline::{self, Symbol, TagsOutline, TreeOutline};
use crate::ts_highlight::TreeSitterColour;
use crate::tui::entry_view::EntrySource;
use crate::xref::{
    XrefBackend, XrefBackendsSlot,
    ctags::Ctags,
    dumb_jump::{DumbJump, rules as definition_rules, rules::DefinitionRules},
    locals::{Locals, LocalsGrammar},
    lsp::{LanguageServer, Lsp, RaMultiplex},
    tags::TagsGrammar,
};
use pere_core::mode::{
    Catalog, ClippedRows, CommentLinks, Element, Grammar, Icon, MajorMode, RowProjection,
};
use pere_core::rules::{Pattern, git_show_location};
use runtime::Preparation;
use std::{borrow::Cow, io, ops::Range, path::Path};

/// A command in the `core` namespace, for the built-in tables.
const fn core(local: &'static str) -> CommandRef {
    CommandRef::new(Name::core(local))
}

/// What the viewer asks a major mode beyond core's plain data: each
/// method looks up the capability its owner keys (see
/// [`pere_core::capability`]) along the mode's parent chain, with the
/// viewer's defaults where the mode sets none. Implemented once, for
/// [`MajorMode`].
pub(crate) trait ModeCapabilities {
    fn actions(&'static self) -> Option<&'static dyn PreparedActionFacts>;

    fn create_runtime(
        &'static self,
        path: &Path,
        catalog: &std::sync::Arc<Catalog>,
    ) -> runtime::Runtime;

    fn entries(&'static self) -> Option<&'static dyn crate::tui::entry_view::EntrySource>;

    fn query_blocks(&'static self) -> Option<&'static dyn crate::query::QueryBlocks>;

    fn query_entries(&'static self) -> Option<&'static dyn crate::query::QueryEntries>;

    fn document(&'static self) -> Option<&'static dyn Document>;

    fn prepare<'a>(
        &'static self,
        source: &'a str,
        path: Option<&Path>,
    ) -> crate::document::Projection<'a>;

    fn prepare_with<'a>(
        &'static self,
        source: &'a str,
        path: Option<&Path>,
        escapes: crate::document::Escapes,
    ) -> crate::document::Projection<'a>;

    fn elements(&'static self) -> Option<&'static dyn Elements>;

    fn survey(&'static self) -> Option<&'static dyn Survey>;

    fn symbols(&'static self) -> Option<&'static dyn Symbols>;

    /// Which lines separate paragraphs; blank lines unless the mode says
    /// otherwise.
    fn paragraph_lines(&'static self) -> &'static dyn pere_core::mode::ParagraphLines;

    fn org_source(&'static self) -> bool;

    fn startup_visibility(&'static self, text: &str) -> StartupVisibility;

    fn highlight(&'static self) -> &'static dyn Highlight;

    fn keyword_faces(&'static self) -> Option<&'static dyn KeywordFaces>;

    fn definition_rules(&'static self) -> Option<&'static DefinitionRules>;

    fn tags(&'static self) -> Option<(&'static TagsGrammar, tree_sitter::Language)>;

    fn xref_backends(&'static self) -> &'static [&'static dyn XrefBackend];

    fn locals(&'static self) -> Option<(&'static LocalsGrammar, tree_sitter::Language)>;

    fn parses_in_pieces(&'static self) -> bool;

    fn language_server(&'static self) -> Option<&'static LanguageServer>;

    fn special(&'static self) -> Option<&'static dyn Special>;

    fn buffer_name(&'static self, path: &Path) -> Option<String>;

    fn generator(&'static self) -> Option<&'static dyn Generator>;

    fn is_generated(&'static self) -> bool;

    fn is_special(&'static self) -> bool;

    fn is_transient(&'static self) -> bool;

    fn load_special(&'static self, path: &Path, width: usize) -> Option<io::Result<LoadedText>>;

    fn render_preview(
        &'static self,
        source: &crate::document::OutlineDocument,
        width: usize,
        color: bool,
        decorations: crate::render::Decorations,
    ) -> String;
}

impl ModeCapabilities for MajorMode {
    fn paragraph_lines(&'static self) -> &'static dyn pere_core::mode::ParagraphLines {
        self.get::<dyn pere_core::mode::ParagraphLines>()
            .unwrap_or(&pere_core::mode::BlankLines)
    }

    fn actions(&'static self) -> Option<&'static dyn PreparedActionFacts> {
        self.get::<dyn PreparedActionFacts>()
    }

    fn create_runtime(
        &'static self,
        path: &Path,
        catalog: &std::sync::Arc<Catalog>,
    ) -> runtime::Runtime {
        let preparation = if self.special().is_some() {
            None
        } else {
            self.get::<dyn Preparation>()
        };
        runtime::Runtime::new(self, path, preparation, catalog)
    }

    fn entries(&'static self) -> Option<&'static dyn crate::tui::entry_view::EntrySource> {
        self.get::<dyn EntrySource>()
    }

    fn query_blocks(&'static self) -> Option<&'static dyn crate::query::QueryBlocks> {
        self.get::<dyn QueryBlocks>()
    }

    fn query_entries(&'static self) -> Option<&'static dyn crate::query::QueryEntries> {
        self.get::<dyn QueryEntries>()
    }

    fn document(&'static self) -> Option<&'static dyn Document> {
        self.get::<dyn Document>()
    }

    fn prepare<'a>(
        &'static self,
        source: &'a str,
        path: Option<&Path>,
    ) -> crate::document::Projection<'a> {
        self.prepare_with(source, path, crate::document::Escapes::Dropped)
    }

    fn prepare_with<'a>(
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

    fn elements(&'static self) -> Option<&'static dyn Elements> {
        self.get::<dyn Elements>()
    }

    fn survey(&'static self) -> Option<&'static dyn Survey> {
        self.get::<dyn Survey>()
    }

    fn symbols(&'static self) -> Option<&'static dyn Symbols> {
        self.get::<dyn Symbols>()
    }

    fn org_source(&'static self) -> bool {
        self.document()
            .is_some_and(|document| document.org_source())
    }

    fn startup_visibility(&'static self, text: &str) -> StartupVisibility {
        self.document()
            .map_or_else(StartupVisibility::default, |document| {
                document.startup_visibility(text)
            })
    }

    fn highlight(&'static self) -> &'static dyn Highlight {
        self.get::<dyn Highlight>().unwrap_or(&DefaultHighlight)
    }

    fn keyword_faces(&'static self) -> Option<&'static dyn KeywordFaces> {
        self.get::<dyn KeywordFaces>()
    }

    fn definition_rules(&'static self) -> Option<&'static DefinitionRules> {
        self.get::<DefinitionRules>()
    }

    fn tags(&'static self) -> Option<(&'static TagsGrammar, tree_sitter::Language)> {
        let tags = self.get::<TagsGrammar>()?;
        Some((tags, self.grammar()?.language()))
    }

    fn xref_backends(&'static self) -> &'static [&'static dyn XrefBackend] {
        self.get::<XrefBackendsSlot>().unwrap_or(&[])
    }

    fn locals(&'static self) -> Option<(&'static LocalsGrammar, tree_sitter::Language)> {
        let grammar = self.get::<LocalsGrammar>()?;
        Some((grammar, self.grammar()?.language()))
    }

    fn parses_in_pieces(&'static self) -> bool {
        self.symbols().is_some_and(|symbols| symbols.pieces())
    }

    fn language_server(&'static self) -> Option<&'static LanguageServer> {
        self.get::<LanguageServer>()
    }

    fn special(&'static self) -> Option<&'static dyn Special> {
        self.get::<dyn Special>()
    }

    fn buffer_name(&'static self, path: &Path) -> Option<String> {
        self.special()?.buffer_name(path)
    }

    fn generator(&'static self) -> Option<&'static dyn Generator> {
        self.special()?.generator()
    }

    fn is_generated(&'static self) -> bool {
        self.generator().is_some()
    }

    fn is_special(&'static self) -> bool {
        self.special().is_some()
    }

    fn is_transient(&'static self) -> bool {
        self.special().is_some_and(|special| special.transient())
    }

    fn load_special(&'static self, path: &Path, width: usize) -> Option<io::Result<LoadedText>> {
        self.special()?.load(path, width)
    }

    fn render_preview(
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

/// `dyn Document` is the capability key of a mode whose buffers show as an outline document
/// ([`crate::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn Document {
    type Value = Self;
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

/// `dyn Elements` is the capability key of the elements of a mode's documents
/// ([`crate::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn Elements {
    type Value = Self;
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

/// Org text, and Markdown's projection to it, also separate paragraphs at
/// heading lines.
struct OrgParagraphs;

impl pere_core::mode::ParagraphLines for OrgParagraphs {
    fn separates(&self, line: &str) -> bool {
        line.trim().is_empty() || crate::org_scan::heading_level(line).is_some()
    }
}

/// Org's elements, of Org text and of Markdown's projection to it.
struct OrgElements;

impl Elements for OrgElements {}

/// `dyn Survey` is the capability key of a mode's survey questions
/// ([`crate::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn Survey {
    type Value = Self;
}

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

/// `dyn Symbols` is the capability key of a mode's symbol outline
/// ([`crate::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn Symbols {
    type Value = Self;
}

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

struct WrappedRows;
impl RowProjection for WrappedRows {
    fn configurable_wrap(&self) -> bool {
        true
    }
}

/// `dyn Highlight` is the capability key of how the source view highlights a mode's text
/// ([`crate::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn Highlight {
    type Value = Self;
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

/// `dyn PreparedActionFacts` is the capability key of a mode's prepared action facts
/// ([`crate::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn PreparedActionFacts {
    type Value = Self;
}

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

/// `dyn KeywordFaces` is the capability key of a mode's TODO keyword faces
/// ([`crate::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn KeywordFaces {
    type Value = Self;
}

/// Faces for TODO keywords a mode's text declares beyond Org's own, such as
/// `*log*`'s levels.
pub(crate) trait KeywordFaces: Sync {
    /// The semantic face for `keyword`, if the mode gives it one.
    fn face(&self, keyword: &str) -> Option<FaceId>;
}

/// `dyn Special` is the capability key of what makes a mode's buffers special
/// ([`crate::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn Special {
    type Value = Self;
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
            keymap: KEYMAP.get_or_init(|| {
                crate::tui::keymap::Keymap::document_defaults(crate::test_fixtures::catalog())
            }),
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
    row_projection: Some(&WrappedRows),
    keys: WINDOW_KEYS,
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_OTHER,

        listing: DIRECTORY_ENTRY_OTHER,
    }),
    capabilities: pere_core::capabilities![
        XrefBackendsSlot => &[&Ctags],
    ],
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
            icon: Some(Icon { glyph: $glyph, face: $face, listing: $listing }),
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
            icon: Some(Icon { glyph: $glyph, face: $face, listing: $listing }),
            capabilities: pere_core::capabilities![
                dyn Highlight => &SyntaxHighlight($syntax),
            ],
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
    SINGULAR_MODE, "singular-mode", "Singular", "Singular", PROG_MODE, "󰿈", MODELINE_ICON_OTHER, DIRECTORY_ENTRY_OTHER;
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
    comment_links: Some(&CommonCommentLinks),
    capabilities: pere_core::capabilities![
        dyn Highlight => &yaml::YamlHighlight,
    ],
    ..MajorMode::BASE
};

pub(crate) static CONF_MODE: MajorMode = MajorMode {
    name: Name::core("conf-mode"),
    label: "Config",
    doc: Some("Configuration text with format-specific or generic highlighting"),
    weak_content_detection: true,
    parent: Some(&FUNDAMENTAL_MODE),
    comment_links: Some(&CommonCommentLinks),
    capabilities: pere_core::capabilities![
        dyn Highlight => &ConfigHighlight,
    ],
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
        face: MODELINE_ICON_ORG,

        listing: DIRECTORY_ENTRY_ORG,
    }),
    parent: Some(&OUTLINE_MODE),
    keys: &ORG_KEYS,
    commands: ORG_COMMANDS,
    capabilities: pere_core::capabilities![
        dyn Document => &crate::document::OrgDocument,
        dyn Elements => &OrgElements,
        dyn pere_core::mode::ParagraphLines => &OrgParagraphs,
        dyn Preparation => &crate::query::Preparation,
        dyn QueryBlocks => &crate::query::OrgQueries,
        dyn QueryEntries => &crate::query::OrgQueries,
        dyn Survey => &OrgSurvey,
    ],
    ..MajorMode::BASE
};

pub(crate) static MARKDOWN_MODE: MajorMode = MajorMode {
    name: Name::core("markdown-mode"),
    label: "Markdown",
    doc: Some("Markdown shown as an outline, like Org"),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_MARKDOWN,

        listing: DIRECTORY_ENTRY_MARKDOWN,
    }),
    parent: Some(&OUTLINE_MODE),
    keys: OUTLINE_KEYS,
    capabilities: pere_core::capabilities![
        dyn Document => &crate::document::MarkdownDocument,
        dyn Elements => &OrgElements,
        dyn pere_core::mode::ParagraphLines => &OrgParagraphs,
    ],
    ..MajorMode::BASE
};

pub(crate) static PROG_MODE: MajorMode = MajorMode {
    name: Name::core("prog-mode"),
    label: "Prog",
    doc: Some("Raw text as a program in no particular language"),
    row_projection: Some(&WrappedRows),
    parent: Some(&FUNDAMENTAL_MODE),
    comment_links: Some(&CommonCommentLinks),
    capabilities: pere_core::capabilities![
        XrefBackendsSlot => &[&Locals, &Lsp, &DumbJump, &Ctags],
    ],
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
pub(crate) static RUST_OUTLINE: TreeOutline = TreeOutline {
    grammar: &RUST_GRAMMAR,
    outline: source_outline::rust_declarations,
    by_piece: true,
    nesting: Some(source_outline::rust_nesting),
};
pub(crate) static RUST_MODE: MajorMode = MajorMode {
    name: Name::core("rust-mode"),
    label: "Rust",
    doc: Some("Rust source with its symbol outline"),
    grammar: Some(&RUST_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_RUST,

        listing: DIRECTORY_ENTRY_RUST,
    }),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        DefinitionRules => &definition_rules::RUST,
        dyn Highlight => &TreeHighlight {
            syntax: "Rust",
            full_pass: true,
            typed_rows: true,
            colour: &RUST_COLOUR,
        },
        dyn Symbols => &RUST_OUTLINE,
        LocalsGrammar => &RUST_LOCALS,
        LanguageServer => &RUST_LANGUAGE_SERVER,
        TagsGrammar => &RUST_TAGS,
    ],
    ..MajorMode::BASE
};

static PYTHON_GRAMMAR: Grammar = Grammar::new("python", || tree_sitter_python::LANGUAGE.into());
pub(crate) static PYTHON_MODE: MajorMode = MajorMode {
    name: Name::core("python-mode"),
    label: "Python",
    doc: Some("Python source with its symbol outline"),
    grammar: Some(&PYTHON_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_PYTHON,

        listing: DIRECTORY_ENTRY_PYTHON,
    }),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &TreeHighlight {
            syntax: "Python",
            full_pass: false,
            typed_rows: false,
            colour: &PYTHON_COLOUR,
        },
        DefinitionRules => &definition_rules::PYTHON,
        dyn Symbols => &TreeOutline {
            grammar: &PYTHON_GRAMMAR,
            outline: source_outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &PYTHON_LOCALS,
        TagsGrammar => &PYTHON_TAGS,
    ],
    ..MajorMode::BASE
};

static JS_GRAMMAR: Grammar = Grammar::new("javascript", || tree_sitter_javascript::LANGUAGE.into());
pub(crate) static JS_MODE: MajorMode = MajorMode {
    name: Name::core("js-mode"),
    label: "JavaScript",
    doc: Some("JavaScript source with its symbol outline"),
    grammar: Some(&JS_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_JAVASCRIPT,

        listing: DIRECTORY_ENTRY_JAVASCRIPT,
    }),
    symbol_chars: Some("$"),
    xref_family: Some(&JS_MODE),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("js"),
        DefinitionRules => &definition_rules::SCRIPT,
        dyn Symbols => &TreeOutline {
            grammar: &JS_GRAMMAR,
            outline: source_outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &JS_LOCALS,
        TagsGrammar => &JS_TAGS,
    ],
    ..MajorMode::BASE
};

/// JavaScript modules, which differ from `js-mode` only in highlighting.
pub(crate) static JS_MODULE_MODE: MajorMode = MajorMode {
    name: Name::core("js-module-mode"),
    label: "JS Module",
    doc: Some("JavaScript module source (.mjs highlighting)"),
    parent: Some(&JS_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &ModuleHighlight,
    ],
    ..MajorMode::BASE
};

static TYPESCRIPT_GRAMMAR: Grammar = Grammar::new("typescript", || {
    tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
});
pub(crate) static TYPESCRIPT_MODE: MajorMode = MajorMode {
    name: Name::core("typescript-mode"),
    label: "TypeScript",
    doc: Some("TypeScript source with its symbol outline"),
    grammar: Some(&TYPESCRIPT_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_TYPESCRIPT,

        listing: DIRECTORY_ENTRY_TYPESCRIPT,
    }),
    symbol_chars: Some("$"),
    xref_family: Some(&TYPESCRIPT_MODE),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("TypeScript"),
        DefinitionRules => &definition_rules::SCRIPT,
        dyn Symbols => &TreeOutline {
            grammar: &TYPESCRIPT_GRAMMAR,
            outline: source_outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &TYPESCRIPT_LOCALS,
        TagsGrammar => &TYPESCRIPT_TAGS,
    ],
    ..MajorMode::BASE
};

static TSX_GRAMMAR: Grammar = Grammar::new("tsx", || tree_sitter_typescript::LANGUAGE_TSX.into());
pub(crate) static TSX_MODE: MajorMode = MajorMode {
    name: Name::core("tsx-mode"),
    label: "TSX",
    doc: Some("TypeScript JSX source with its symbol outline"),
    grammar: Some(&TSX_GRAMMAR),
    parent: Some(&TYPESCRIPT_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("tsx"),
        dyn Symbols => &TreeOutline {
            grammar: &TSX_GRAMMAR,
            outline: source_outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &TSX_LOCALS,
        TagsGrammar => &TSX_TAGS,
    ],
    ..MajorMode::BASE
};

static GO_GRAMMAR: Grammar = Grammar::new("go", || tree_sitter_go::LANGUAGE.into());
pub(crate) static GO_MODE: MajorMode = MajorMode {
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_GO,
        listing: DIRECTORY_ENTRY_GO,
    }),
    name: Name::core("go-mode"),
    label: "Go",
    doc: Some("Go source with its symbol outline"),
    grammar: Some(&GO_GRAMMAR),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &TreeHighlight {
            syntax: "Go",
            full_pass: false,
            typed_rows: false,
            colour: &GO_COLOUR,
        },
        DefinitionRules => &definition_rules::GO,
        dyn Symbols => &TreeOutline {
            grammar: &GO_GRAMMAR,
            outline: source_outline::declarations,
            by_piece: true,
            nesting: None,
        },
        LocalsGrammar => &GO_LOCALS,
        TagsGrammar => &GO_TAGS,
    ],
    ..MajorMode::BASE
};

static C_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/c.scm"));
static C_GRAMMAR: Grammar = Grammar::new("c", || tree_sitter_c::LANGUAGE.into());
pub(crate) static C_MODE: MajorMode = MajorMode {
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_C,
        listing: DIRECTORY_ENTRY_C,
    }),
    name: Name::core("c-mode"),
    label: "C",
    doc: Some("C source with its symbol outline"),
    grammar: Some(&C_GRAMMAR),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("C"),
        dyn Symbols => &TagsOutline::new(&C_GRAMMAR, &C_TAGS),
        TagsGrammar => &C_TAGS,
        DefinitionRules => &definition_rules::C,
        LocalsGrammar => &C_LOCALS,
    ],
    ..MajorMode::BASE
};

static BASH_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/bash.scm"));
static BASH_GRAMMAR: Grammar = Grammar::new("bash", || tree_sitter_bash::LANGUAGE.into());
pub(crate) static BASH_MODE: MajorMode = MajorMode {
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_BASH,
        listing: DIRECTORY_ENTRY_BASH,
    }),
    name: Name::core("bash-mode"),
    label: "Bash",
    doc: Some("Bash source with its symbol outline"),
    grammar: Some(&BASH_GRAMMAR),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("bash"),
        dyn Symbols => &TagsOutline::new(&BASH_GRAMMAR, &BASH_TAGS),
        TagsGrammar => &BASH_TAGS,
        DefinitionRules => &definition_rules::BASH,
        LocalsGrammar => &BASH_LOCALS,
    ],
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
    doc: Some("SQL source with its symbol outline"),
    grammar: Some(&SQL_GRAMMAR),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("SQL"),
        dyn Symbols => &TagsOutline::new(&SQL_GRAMMAR, &SQL_TAGS),
        TagsGrammar => &SQL_TAGS,
        DefinitionRules => &definition_rules::SQL,
    ],
    ..MajorMode::BASE
};

static HASKELL_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/haskell.scm"));
static HASKELL_GRAMMAR: Grammar = Grammar::new("haskell", || tree_sitter_haskell::LANGUAGE.into());
pub(crate) static HASKELL_MODE: MajorMode = MajorMode {
    name: Name::core("haskell-mode"),
    label: "Haskell",
    doc: Some("Haskell source with its symbol outline"),
    grammar: Some(&HASKELL_GRAMMAR),
    symbol_chars: Some("'"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("Haskell"),
        dyn Symbols => &TagsOutline::new(&HASKELL_GRAMMAR, &HASKELL_TAGS),
        TagsGrammar => &HASKELL_TAGS,
        DefinitionRules => &definition_rules::HASKELL,
    ],
    ..MajorMode::BASE
};

static LEAN_TAGS: TagsGrammar =
    TagsGrammar::with_name_delimiters(include_str!("xref/tags/lean.scm"), &[("«", "»")]);
static LEAN_GRAMMAR: Grammar = Grammar::new("lean", || tree_sitter_lean4::LANGUAGE.into());
pub(crate) static LEAN_MODE: MajorMode = MajorMode {
    name: Name::core("lean-mode"),
    label: "Lean",
    doc: Some("Lean source with its symbol outline"),
    grammar: Some(&LEAN_GRAMMAR),
    symbol_chars: Some("'"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("Lean"),
        dyn Symbols => &TagsOutline::new(&LEAN_GRAMMAR, &LEAN_TAGS),
        TagsGrammar => &LEAN_TAGS,
        DefinitionRules => &definition_rules::LEAN,
        LocalsGrammar => &LEAN_LOCALS,
    ],
    ..MajorMode::BASE
};

static NUSHELL_TAGS: TagsGrammar = TagsGrammar::new(include_str!("xref/tags/nushell.scm"));
static NUSHELL_GRAMMAR: Grammar = Grammar::new("nu", || tree_sitter_nu::LANGUAGE.into());
pub(crate) static NUSHELL_MODE: MajorMode = MajorMode {
    name: Name::core("nushell-mode"),
    label: "Nushell",
    // The shipped syntax pack has no Nushell grammar. Select plain explicitly
    // so both the viewer and Bat's CLI adapter ignore misleading filenames.
    doc: Some("Nushell source with its symbol outline"),
    grammar: Some(&NUSHELL_GRAMMAR),
    symbol_chars: Some("-"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("Plain Text"),
        dyn Symbols => &TagsOutline::new(&NUSHELL_GRAMMAR, &NUSHELL_TAGS),
        TagsGrammar => &NUSHELL_TAGS,
        DefinitionRules => &definition_rules::NUSHELL,
        LocalsGrammar => &NUSHELL_LOCALS,
    ],
    ..MajorMode::BASE
};

static LATEX_TAGS: TagsGrammar =
    TagsGrammar::with_name_delimiters(include_str!("xref/tags/latex.scm"), &[("{", "}")]);
static LATEX_GRAMMAR: Grammar = Grammar::new("latex", || tree_sitter_latex::LANGUAGE.into());
pub(crate) static LATEX_MODE: MajorMode = MajorMode {
    name: Name::core("latex-mode"),
    label: "LaTeX",
    doc: Some("LaTeX source with its symbol outline"),
    grammar: Some(&LATEX_GRAMMAR),
    symbol_chars: Some("\\:-"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("LaTeX"),
        dyn Symbols => &TagsOutline::new(&LATEX_GRAMMAR, &LATEX_TAGS),
        TagsGrammar => &LATEX_TAGS,
        DefinitionRules => &definition_rules::LATEX,
    ],
    ..MajorMode::BASE
};

static JSON_GRAMMAR: Grammar = Grammar::new("json", || tree_sitter_json::LANGUAGE.into());
pub(crate) static JSON_MODE: MajorMode = MajorMode {
    name: Name::core("json-mode"),
    label: "JSON",
    doc: Some("JSON data with its key outline"),
    grammar: Some(&JSON_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_JSON,

        listing: DIRECTORY_ENTRY_JSON,
    }),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("JSON"),
        dyn Symbols => &TreeOutline {
            grammar: &JSON_GRAMMAR,
            outline: source_outline::json_outline,
            by_piece: false,
            nesting: None,
        },
    ],
    ..MajorMode::BASE
};

static TOML_GRAMMAR: Grammar = Grammar::new("toml", || tree_sitter_toml_ng::LANGUAGE.into());
pub(crate) static TOML_MODE: MajorMode = MajorMode {
    name: Name::core("toml-mode"),
    label: "TOML",
    doc: Some("TOML data with its table outline"),
    grammar: Some(&TOML_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_TOML,

        listing: DIRECTORY_ENTRY_TOML,
    }),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        dyn Highlight => &SyntaxHighlight("TOML"),
        dyn Symbols => &TreeOutline {
            grammar: &TOML_GRAMMAR,
            outline: source_outline::toml_outline,
            by_piece: false,
            nesting: None,
        },
    ],
    ..MajorMode::BASE
};

static EMACS_LISP_GRAMMAR: Grammar = Grammar::new("elisp", || tree_sitter_elisp::LANGUAGE.into());
pub(crate) static EMACS_LISP_MODE: MajorMode = MajorMode {
    name: Name::core("emacs-lisp-mode"),
    label: "ELisp",
    doc: Some("Emacs Lisp source with its definition outline"),
    grammar: Some(&EMACS_LISP_GRAMMAR),
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_ELISP,

        listing: DIRECTORY_ENTRY_ELISP,
    }),
    symbol_chars: Some("-+*/<>=!?$%&:^~"),
    parent: Some(&PROG_MODE),
    capabilities: pere_core::capabilities![
        DefinitionRules => &definition_rules::EMACS_LISP,
        dyn Highlight => &ElispHighlight,
        dyn Symbols => &TreeOutline {
            grammar: &EMACS_LISP_GRAMMAR,
            outline: source_outline::elisp_outline,
            by_piece: false,
            nesting: None,
        },
        LocalsGrammar => &ELISP_LOCALS,
        TagsGrammar => &ELISP_TAGS,
    ],
    ..MajorMode::BASE
};

/// Buffers the session makes rather than files the user edits.
pub(crate) static SPECIAL_MODE: MajorMode = MajorMode {
    name: Name::core("special-mode"),
    label: "Special",
    row_projection: Some(&ClippedRows),
    parent: Some(&FUNDAMENTAL_MODE),
    session_buffer: true,
    capabilities: pere_core::capabilities![
        dyn Special => &SpecialBuffer,
    ],
    ..MajorMode::BASE
};

/// `*log*`: the session's messages as Org text.
pub(crate) static LOG_MODE: MajorMode = MajorMode {
    name: Name::core("log-mode"),
    label: "Log",
    icon: Some(Icon {
        glyph: "󰍩",
        face: MODELINE_ICON_OTHER,

        listing: DIRECTORY_ENTRY_OTHER,
    }),
    parent: Some(&ORG_MODE),
    keys: CLOSE_KEYS,
    session_buffer: true,
    capabilities: pere_core::capabilities![
        dyn KeywordFaces => &crate::render::LogLevelFaces,
        dyn Special => &crate::tui::message_log::LogBuffer,
    ],
    ..MajorMode::BASE
};

/// `*help*`: every key binding, as Org text.
pub(crate) static HELP_MODE: MajorMode = MajorMode {
    name: Name::core("help-mode"),
    label: "Help",
    icon: Some(Icon {
        glyph: "󰋖",
        face: MODELINE_ICON_OTHER,

        listing: DIRECTORY_ENTRY_OTHER,
    }),
    parent: Some(&ORG_MODE),
    keys: CLOSE_KEYS,
    session_buffer: true,
    capabilities: pere_core::capabilities![
        dyn Special => &crate::tui::help::HelpBuffer,
    ],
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
    session_buffer: true,
    capabilities: pere_core::capabilities![
        dyn PreparedActionFacts => &GeneratedActionFacts,
        dyn Special => &InteractionStatsBuffer,
    ],
    ..MajorMode::BASE
};

/// Generated inspection content, with the same action facts and ordinary
/// Org UI; the viewer package claims it as the inspection role.
pub(crate) static INSPECTION_MODE: MajorMode = MajorMode {
    name: Name::core("inspection-mode"),
    label: "Inspection",
    parent: Some(&ORG_MODE),
    keys: &[
        ("RET", core("inspect-action")),
        ("q", core("kill-buffer")),
        ("C-g", core("kill-buffer")),
    ],
    session_buffer: true,
    capabilities: pere_core::capabilities![
        dyn Special => &SpecialBuffer,
        dyn PreparedActionFacts => &GeneratedActionFacts,
    ],
    ..MajorMode::BASE
};

/// `*files*`: the inert CLI shell replaced by the directory entry launcher.
pub(crate) static FILES_MODE: MajorMode = MajorMode {
    name: Name::core("files-mode"),
    label: "Files",
    icon: Some(Icon {
        glyph: "",
        face: MODELINE_ICON_OTHER,

        listing: DIRECTORY_ENTRY_OTHER,
    }),
    parent: Some(&ORG_MODE),
    session_buffer: true,
    capabilities: pere_core::capabilities![
        dyn Special => &LauncherBuffer,
    ],
    ..MajorMode::BASE
};

/// A retained directory overview with Orderless search and auxiliary preview.
pub(crate) static DIRECTORY_MODE: MajorMode = MajorMode {
    name: Name::core("directory-mode"),
    label: "Directory",
    close_on_departure: true,
    icon: Some(Icon {
        glyph: "󰉋",
        face: FaceRef::Core(faces::LINK),

        listing: DIRECTORY_ENTRY_DIRECTORY,
    }),
    doc: Some("Browse a directory tree with Orderless search and file or directory preview."),
    parent: Some(&SPECIAL_MODE),
    // The generic document facade supplies the retained provider; directory
    // entries own the visible rows without inheriting Org commands or queries.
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
    capabilities: pere_core::capabilities![
        dyn Document => &crate::document::OrgDocument,
        dyn EntrySource => &crate::directory::DirectorySource,
    ],
    ..MajorMode::BASE
};

/// A commit shown through `git show`.
pub(crate) static GIT_SHOW_MODE: MajorMode = MajorMode {
    name: Name::core("git-show-mode"),
    label: "Commit",
    parent: Some(&SPECIAL_MODE),
    session_buffer: true,
    capabilities: pere_core::capabilities![
        dyn Special => &CommitBuffer,
        dyn Symbols => &CommitOutline,
    ],
    ..MajorMode::BASE
};

/// A second generated buffer, for tests of the generic generated-buffer
/// code: its text tallies the session's messages.
#[cfg(test)]
static TALLY_MODE: MajorMode = MajorMode {
    name: Name::core("tally-mode"),
    label: "Tally",
    parent: Some(&ORG_MODE),
    session_buffer: true,
    capabilities: pere_core::capabilities![
        dyn Special => &TallyBuffer,
    ],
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

/// The virtual path of the `*log*` buffer.
pub(crate) const LOG_PATH: &str = "*log*.org";

/// The virtual path of the `*help*` buffer.
pub(crate) const HELP_PATH: &str = "*help*.org";

/// The virtual path of the frozen interaction statistics buffer.
pub(crate) const INTERACTION_STATS_PATH: &str = "*interaction-stats*.org";

/// The file name of the directory launcher's buffer, in the directory it
/// lists.
pub(crate) const LAUNCHER_NAME: &str = "*files*.org";

/// [`Catalog::file_globs`] over the test fixture catalog.
#[cfg(test)]
pub(crate) fn file_globs(mode: &'static MajorMode) -> Vec<String> {
    crate::test_fixtures::CATALOG.file_globs(mode)
}

/// The test fixture catalog's modes, in package order.
#[cfg(test)]
pub(crate) fn builtin_modes() -> Vec<&'static MajorMode> {
    crate::test_fixtures::CATALOG.modes().collect()
}

/// [`org_source_globs_in`] over the test fixture catalog.
#[cfg(test)]
pub(crate) fn org_source_globs() -> Vec<String> {
    org_source_globs_in(&crate::test_fixtures::CATALOG)
}

/// Listing presentation follows the same mode loader and icon descriptors;
/// the returned icon's `face` is the listing face.
/// Reads only the test fixture catalog.
#[cfg(test)]
pub(crate) fn builtin_listing_icon(path: &Path, directory: bool) -> Icon {
    crate::test_fixtures::CATALOG.listing_icon(path, directory)
}

/// The major mode a buffer visiting `path` starts in.
/// Reads only the test fixture catalog.
#[cfg(test)]
pub(crate) fn builtin_mode_for(path: &Path) -> &'static MajorMode {
    crate::test_fixtures::CATALOG.mode_for(path)
}

/// Content declarations and signatures are interpreted only by the loader.
/// Reads only the test fixture catalog.
#[cfg(test)]
pub(crate) fn builtin_mode_for_content(path: &Path, content: &[u8]) -> &'static MajorMode {
    crate::test_fixtures::CATALOG.mode_for_content(path, content)
}

/// The mode of a resource: its provider's MIME type, else its content.
pub(crate) fn mode_for_resource_in(
    catalog: &Catalog,
    path: &Path,
    resource: &crate::resource::ResourceData,
) -> io::Result<&'static MajorMode> {
    if let Some(mime) = &resource.mime {
        catalog.mode_for_type(mime).map_err(io::Error::other)
    } else {
        Ok(catalog.mode_for_content(path, &resource.bytes))
    }
}

/// Globs for the files whose text is Org as written, such as `*.org`,
/// for the Org ID lookup; see [`Catalog::discovery_globs`].
pub(crate) fn org_source_globs_in(catalog: &Catalog) -> Vec<String> {
    catalog.discovery_globs(|mode| mode.org_source())
}

/// Restore the loader's interpretation of the accepted bytes and metadata.
/// No filesystem read is needed when toggling a retained resource.
pub(crate) fn toggled_mode_for_resource(
    catalog: &Catalog,
    current: &'static MajorMode,
    path: &Path,
    resource: Option<&crate::resource::ResourceData>,
) -> io::Result<&'static MajorMode> {
    if current == catalog.fallback() {
        resource.map_or_else(
            || Ok(catalog.mode_for(path)),
            |resource| mode_for_resource_in(catalog, path, resource),
        )
    } else {
        Ok(catalog.fallback())
    }
}

/// [`Catalog::mode_for_type`] over the test fixture catalog.
#[cfg(test)]
pub(crate) fn mode_for_type(
    name: &str,
) -> Result<&'static MajorMode, pere_core::mode::UnknownMime> {
    crate::test_fixtures::CATALOG.mode_for_type(name)
}

/// [`Catalog::stdin_path`] over the test fixture catalog.
#[cfg(test)]
pub(crate) fn stdin_path(directory: &Path, mode: &'static MajorMode) -> std::path::PathBuf {
    crate::test_fixtures::CATALOG.stdin_path(directory, mode)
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
/// Reads only the test fixture catalog.
#[cfg(test)]
pub(crate) fn builtin_mode_for_resource(
    path: &std::path::Path,
    resource: &crate::resource::ResourceData,
) -> std::io::Result<&'static MajorMode> {
    mode_for_resource_in(&crate::test_fixtures::CATALOG, path, resource)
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
