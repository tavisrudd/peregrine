//! Org and Markdown mode declarations and preparation runtime.
pub(crate) mod runtime;
pub(crate) mod survey;

use crate::command_name::{CommandRef, KeyBinding, Name};
use crate::document::prepared_text::Projection;
use crate::document::structure::{CardMetadata, LinkBase};
use crate::document::{Escapes, MarkdownDocument, OrgDocument, OutlineDocument};
use crate::faces::FaceId;
use crate::folds::StartupVisibility;
use crate::org_scan::{BLOCK_BEGIN, BLOCK_END, ListItem, heading_level};
use crate::query::{OrgQueries, Preparation, QueryBlocks, QueryEntries};
use crate::render::{TitleLink, strip_prefix_ascii_ci};
use pere_core::capability::Capability;
use pere_core::mode::{Element, Icon, MajorMode, ParagraphLines};
use pere_syntax::prog::TEXT_MODE;
use std::{borrow::Cow, ops::Range, path::Path, sync::Arc};

const fn core(local: &'static str) -> CommandRef {
    CommandRef::new(Name::core(local))
}

pere_core::package_faces! {
    /// The Org package's faces: its modes' icons in the mode line and their
    /// entries in a directory-mode listing, which inherit the icons' faces.
    pub(crate) org_faces;
    /// The Org mode icon in the mode line.
    MODELINE_ICON_ORG "mode-line-icon-org" = own(fg(197, 123, 219));
    /// The Markdown mode icon in the mode line.
    MODELINE_ICON_MARKDOWN "mode-line-icon-markdown" = own(fg(221, 221, 221));
    /// Org files in a directory-mode listing.
    DIRECTORY_ENTRY_ORG "directory-entry-org" = inherits(Index::MODELINE_ICON_ORG, SAME);
    /// Markdown files in a directory-mode listing.
    DIRECTORY_ENTRY_MARKDOWN "directory-entry-markdown" = inherits(Index::MODELINE_ICON_MARKDOWN, SAME);
}

use org_faces::{
    DIRECTORY_ENTRY_MARKDOWN, DIRECTORY_ENTRY_ORG, MODELINE_ICON_MARKDOWN, MODELINE_ICON_ORG,
};

/// `dyn Document` is the capability key of a mode whose buffers show as an outline document
/// ([`pere_core::mode::MajorMode::get`]).
impl Capability for dyn Document {
    type Value = Self;
}

/// A borrowed, mode-neutral outline entry in canonical prepared coordinates.
#[derive(Clone)]
pub(crate) struct OutlineHeading<'a> {
    pub(crate) offset: usize,
    pub(crate) level: usize,
    pub(crate) parent: Option<usize>,
    pub(crate) title_range: Range<usize>,
    pub(crate) title: &'a str,
    pub(crate) main: Option<&'a str>,
    pub(crate) title_links: Option<&'a Arc<[TitleLink]>>,
    pub(crate) keyword: Option<&'a str>,
    pub(crate) id: Option<&'a str>,
    pub(crate) visible_predecessor: usize,
    pub(crate) title_cut: Option<Range<usize>>,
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
        _escapes: Escapes,
    ) -> Projection<'a> {
        Projection::plain(Cow::Borrowed(source))
    }

    /// Whether paragraphs follow Markdown rules (list markers, hard
    /// breaks, prose escapes) rather than Org's.
    fn markdown_dialect(&self) -> bool {
        false
    }

    /// Whether the text as written is Org, its own projection: Org's
    /// keywords (`#+title`), IDs and property drawers apply to it as is.
    fn org_source(&self) -> bool {
        false
    }

    /// Buffer-local card identity supplied by proven prepared metadata.
    /// Modes without card semantics leave it absent.
    fn card_metadata<'a>(&self, _document: &'a OutlineDocument) -> Option<CardMetadata<'a>> {
        None
    }

    /// Query cold immutable authored context without physical source authority.
    fn link_base(&self, _document: &OutlineDocument, _offset: usize) -> LinkBase {
        Ok(None)
    }

    /// Byte ranges of the text's blocks (Org blocks, Markdown fences), end
    /// line included: a line inside one renders with the whole block.
    fn block_ranges(&self, _text: &str) -> Vec<(usize, usize)> {
        Vec::new()
    }

    /// Block ranges in the exact prepared text range being indexed.
    fn prepared_block_ranges(&self, _text: &str) -> Vec<(usize, usize)> {
        Vec::new()
    }

    /// The folds and drawer visibility a buffer of `text` starts with when
    /// it is first shown; nothing folded and drawers closed by default.
    fn startup_visibility(&self, _text: &str) -> StartupVisibility {
        StartupVisibility::default()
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
        if let Some(rest) = strip_prefix_ascii_ci(opener, BLOCK_BEGIN) {
            let kind = rest.split_whitespace().next().unwrap_or("");
            fragment.push_str(BLOCK_END);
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

/// `dyn Elements` is the capability key of the elements of a mode's documents
/// ([`pere_core::mode::MajorMode::get`]).
impl Capability for dyn Elements {
    type Value = Self;
}

/// A mode whose documents say what element a line belongs to, for commands
/// that act on the element at point, as Org's `org-cycle` does.
pub(crate) trait Elements: Sync {
    /// The element at a canonical prepared line start, without source scanning.
    fn element_at(&self, _document: &OutlineDocument, _line: usize) -> Element {
        Element::Text
    }

    /// Canonical item and descendants, borrowed from the shared preparation.
    fn list_items<'a>(&self, _document: &'a OutlineDocument, _line: usize) -> &'a [ListItem] {
        &[]
    }

    /// Whether the prepared heading body has text under the drawer policy.
    fn entry_shows_text(
        &self,
        _document: &OutlineDocument,
        _heading: usize,
        _show_drawers: bool,
    ) -> bool {
        false
    }
}

/// Org text, and Markdown's projection to it, also separate paragraphs at
/// heading lines.
struct OrgParagraphs;

impl ParagraphLines for OrgParagraphs {
    fn separates(&self, line: &str) -> bool {
        line.trim().is_empty() || heading_level(line).is_some()
    }
}

/// Org's elements, of Org text and of Markdown's projection to it.
struct OrgElements;

impl Elements for OrgElements {
    fn element_at(&self, document: &OutlineDocument, line: usize) -> Element {
        document.fold_facts().element(line)
    }
    fn list_items<'a>(&self, document: &'a OutlineDocument, line: usize) -> &'a [ListItem] {
        document.fold_facts().items(line)
    }
    fn entry_shows_text(
        &self,
        document: &OutlineDocument,
        heading: usize,
        show_drawers: bool,
    ) -> bool {
        document.fold_facts().body(heading, show_drawers)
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

/// `dyn KeywordFaces` is the capability key of a mode's TODO keyword faces
/// ([`pere_core::mode::MajorMode::get`]).
impl Capability for dyn KeywordFaces {
    type Value = Self;
}

/// Faces for TODO keywords a mode's text declares beyond Org's own, such as
/// `*log*`'s levels.
pub(crate) trait KeywordFaces: Sync {
    /// The semantic face for `keyword`, if the mode gives it one.
    fn face(&self, keyword: &str) -> Option<FaceId>;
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
        dyn Document => &OrgDocument,
        dyn Elements => &OrgElements,
        dyn ParagraphLines => &OrgParagraphs,
        dyn runtime::Preparation => &Preparation,
        dyn QueryBlocks => &OrgQueries,
        dyn QueryEntries => &OrgQueries,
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
        dyn Document => &MarkdownDocument,
        dyn Elements => &OrgElements,
        dyn ParagraphLines => &OrgParagraphs,
    ],
    ..MajorMode::BASE
};
