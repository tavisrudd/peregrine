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
pub(crate) mod survey;

#[cfg(test)]
pub(crate) use packages::TEST_TALLY;
#[cfg(test)]
use packages::VIEWER;
#[cfg(test)]
pub(crate) use packages::{directory_faces, org_faces};
use packages::{directory_faces::*, org_faces::*};
use pere_syntax::prog::prog_faces::*;

use crate::command_name::{CommandRef, KeyBinding, Name};
use crate::commit_outline::CommitOutline;
use crate::faces::{self, FaceId, FaceRef};
use crate::org_scan::StartupVisibility;
use crate::query::{QueryBlocks, QueryEntries};
use crate::tui::entry_view::EntrySource;
use pere_core::mode::{Catalog, ClippedRows, Element, Icon, MajorMode};
use pere_core::rules::{Pattern, git_show_location};
use pere_syntax::definition_rules::DefinitionRules;
use pere_syntax::highlight::{DefaultHighlight, Highlight};
use pere_syntax::language_server::LanguageServer;
use pere_syntax::locals::LocalsGrammar;
use pere_syntax::outline::Symbols;
use pere_syntax::prog::{FUNDAMENTAL_MODE, TEXT_MODE};
use pere_syntax::tags::TagsGrammar;
use runtime::Preparation;
use std::{borrow::Cow, io, path::Path};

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

/// A mode whose buffers open with the link preview
/// (`core/org-link-preview-mode`) on, as an Emacs mode hook turns a minor
/// mode on. It applies when a generated buffer of the mode is made and
/// shown; `x p` then turns it off and on as in any buffer, and a refresh of
/// the text keeps the window's choice.
pub(crate) struct LinkPreviewOnOpen;

impl pere_core::capability::Capability for LinkPreviewOnOpen {
    type Value = Self;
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
    /// The session's selections, which `*selections*` shows.
    pub(crate) selections: Option<&'a std::sync::Arc<crate::tui::selection::SelectionSnapshot>>,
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
            selections: None,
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
    minor_modes: &[&survey::SURVEY_MODE],
    capabilities: pere_core::capabilities![
        dyn Document => &crate::document::OrgDocument,
        dyn Elements => &OrgElements,
        dyn pere_core::mode::ParagraphLines => &OrgParagraphs,
        dyn Preparation => &crate::query::Preparation,
        dyn QueryBlocks => &crate::query::OrgQueries,
        dyn QueryEntries => &crate::query::OrgQueries,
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

/// `*selections*`: the session's selections, one row each.
pub(crate) static SELECTIONS_MODE: MajorMode = MajorMode {
    name: Name::core("selections-mode"),
    label: "Selections",
    icon: Some(Icon {
        glyph: "󰄬",
        face: MODELINE_ICON_OTHER,

        listing: DIRECTORY_ENTRY_OTHER,
    }),
    parent: Some(&ORG_MODE),
    commands: &[
        Name::core("selections-visit"),
        Name::core("selections-remove"),
        Name::core("selections-move-up"),
        Name::core("selections-move-down"),
    ],
    keys: &[
        ("RET", core("selections-visit")),
        ("C-k", core("selections-remove")),
        ("DEL", core("selections-remove")),
        ("-", core("selections-move-up")),
        ("+", core("selections-move-down")),
        ("ESC", core("kill-buffer")),
        ("C-g", core("kill-buffer")),
    ],
    session_buffer: true,
    capabilities: pere_core::capabilities![
        LinkPreviewOnOpen => &LinkPreviewOnOpen,
        dyn PreparedActionFacts => &GeneratedActionFacts,
        dyn Special => &crate::tui::selection::review::SelectionsBuffer,
        crate::tui::selection::review::SelectionsBuffer => &crate::tui::selection::review::SelectionsBuffer,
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

/// The virtual path of the `*selections*` buffer.
pub(crate) const SELECTIONS_PATH: &str = "*selections*.org";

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

/// The extensions a file listing hides, matched case-insensitively, as the
/// mode packages declare them ([`pere_core::mode::ModePackage::hidden_extensions`]).
/// Installed once from the session catalog; tests read the fixture catalog.
static LISTING_HIDDEN: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();

/// Record the catalog's hidden extensions for every listing.
pub(crate) fn install_listing_visibility(catalog: &Catalog) {
    let _ = LISTING_HIDDEN.set(catalog.hidden_extensions().collect());
}

/// The files a listing hides: files the viewer cannot show (images, media,
/// archives, fonts, office files, objects) and compiled or cache artefacts.
/// The `rg` globs of [`crate::paths::file_listing_command`], the picker's
/// junk check and [`is_binary`] all read it.
pub(crate) fn hidden_extensions() -> &'static [&'static str] {
    LISTING_HIDDEN.get_or_init(|| {
        #[cfg(test)]
        {
            crate::test_fixtures::CATALOG.hidden_extensions().collect()
        }
        #[cfg(not(test))]
        {
            unreachable!("listing visibility is installed before any listing")
        }
    })
}

/// Name-only exclusion for discovery; content sniffing belongs to file loading.
pub(crate) fn excluded_listing_path(path: &Path) -> bool {
    path.extension().is_some_and(is_hidden_extension)
}

/// Whether a listing hides `extension`.
pub(crate) fn is_hidden_extension(extension: &std::ffi::OsStr) -> bool {
    hidden_extensions()
        .iter()
        .any(|hidden| extension.eq_ignore_ascii_case(hidden))
}

/// The one rule every file listing uses to hide binary files: a hidden
/// extension ([`hidden_extensions`]), or, for a file with no extension, a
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
