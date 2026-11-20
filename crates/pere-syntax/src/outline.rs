//! Imenu-style symbol outlines for source files: the [`Symbols`] capability
//! a mode supplies, the symbol values, and the two stock outlines
//! ([`TreeOutline`] over a whole parse, [`TagsOutline`] from a tags query).
//! The parser runs once at open; scrolling and highlighting never traverse a
//! syntax tree. Nothing here names a language.

use pere_core::mode::Grammar;
use tree_sitter::{Node, Parser};

pub mod bounded;
pub mod nesting;
pub mod tags;
pub use nesting::NestingScan;
pub use tags::TagsOutline;

/// `dyn Symbols` is the capability key of a mode's symbol outline
/// ([`pere_core::mode::MajorMode::get`]).
impl pere_core::capability::Capability for dyn Symbols {
    type Value = Self;
}

/// A mode whose text has a symbol outline, as imenu's index.
pub trait Symbols: Sync {
    /// The symbols of `source`, in order, with their nesting depth.
    fn symbols(&self, source: &[u8]) -> Outcome;

    /// Whether cold synchronous callers must enter the shared worker envelope.
    fn requires_worker(&self) -> bool {
        false
    }

    /// The grammar whose whole-file parse [`Self::tree_symbols`] walks;
    /// None when the outline does not walk a tree it is given. The source
    /// view hands its colour parse to the outline only when the two
    /// grammars are the same. This says what the outline accepts, not
    /// what the mode parses with ([`pere_core::mode::MajorMode::grammar`]).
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
    fn tree_symbols(&self, _root: tree_sitter::Node<'_>, _source: &[u8]) -> Option<Outcome> {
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

/// An outline failure is distinct from a successfully empty outline.
pub type Outcome = Result<Vec<Symbol>, String>;

/// Semantic label ranges supplied by the mode, independent of a tree or picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelRole {
    Keyword,
    Name,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelSpan {
    pub bytes: std::ops::Range<usize>,
    pub role: LabelRole,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Symbol {
    /// A buffer preamble, rather than a declaration from its parser.
    pub preamble: bool,
    /// Byte offset of the declaration in the input snapshot.
    pub start_byte: usize,
    pub line: usize,
    pub end_line: usize,
    pub depth: usize,
    pub label: String,
    pub qualified: String,
    pub label_spans: Vec<LabelSpan>,
    pub qualified_spans: Vec<LabelSpan>,
    /// Bare name that a `symbol:` path segment matches, without the kind
    /// word, generics or receiver: `fmt`, `Foo`, `Display for Foo`.
    pub name: String,
    /// Other names the same segment answers to, such as the self type of a
    /// trait impl or the entry name of a TOML array table.
    pub aliases: Vec<String>,
    /// A logical parent that is not an enclosing declaration, such as a Go
    /// method's receiver type. Paths treat it as one extra segment.
    pub scope: Option<String>,
}

impl Symbol {
    /// The entry's `--tree` line: its source line, then Org stars for its
    /// depth and the label.
    pub fn tree_row(&self) -> String {
        format!(
            "{:>5} {} {}",
            self.line,
            "*".repeat(self.depth.min(20) + 1),
            self.label
        )
    }
}

/// The longest qualified name an outline entry keeps, in bytes. A qualified
/// name repeats every ancestor's label, so without a limit a deep entry's
/// name grows with its depth and an outline's memory with depth times
/// entries: a crafted 44 KB JSON file needed 180 MB. With it, an entry's
/// qualified name costs at most this much beyond its own label, whatever
/// its depth.
pub const QUALIFIED_MAX: usize = 256;
/// What replaces the elided ancestors of a qualified name.
#[cfg(any(test, feature = "test-support"))]
pub const ELIDED: &str = "… / ";

// The fixture compiles this same bounded qualifier; no guest-specific copy.
#[path = "../../pere-ext/src/outline/qualify.rs"]
pub mod qualification;
pub use qualification::qualify;

/// A mode's symbol outline from a tree-sitter grammar: the grammar and the
/// function that walks its syntax tree into symbols. Each language's
/// mode carries one.
pub struct TreeOutline {
    pub grammar: &'static Grammar,
    pub outline: fn(Node<'_>, &[u8]) -> Vec<Symbol>,
    /// Whether `outline` of a run of whole top-level items is the same as
    /// its part of the outline of the whole file (a declaration outline:
    /// nothing in one item depends on another). A tree costs about
    /// thirty-five times the text it parses, so a large source is parsed a
    /// piece at a time and each piece's tree dropped.
    pub by_piece: bool,
    /// The lexical nesting of the language's items, with which a target
    /// is resolved from the items around its name ([`bounded`]); None
    /// resolves every target over the whole outline. Only a `by_piece`
    /// outline uses it.
    pub nesting: Option<NestingScan>,
}

/// The size of one parse of a large source: a source longer than this is
/// parsed in pieces of about this size.
const PIECE_BYTES: usize = 1 << 18;

/// How many cut points a piece tries before it grows.
const CUTS_TRIED: usize = 3;

/// Whether a piece of a source may start at `at`: the start of a line whose
/// first byte opens something (not indentation, not a closing bracket). The
/// window parse of deep source rows starts at such a line too.
pub fn starts_item(source: &[u8], at: usize) -> bool {
    (at == 0 || source[at - 1] == b'\n')
        && source
            .get(at)
            .is_some_and(|byte| !byte.is_ascii_whitespace() && !matches!(byte, b'}' | b')' | b']'))
}

/// The top-level item holding byte `at`, by the same line rule that cuts
/// pieces: from the line that starts it to the line that starts the next.
pub fn item_around(source: &[u8], at: usize) -> std::ops::Range<usize> {
    let at = at.min(source.len());
    let start = (1..=at)
        .rev()
        .find(|start| starts_item(source, *start))
        .unwrap_or(0);
    let end = (at + 1..source.len())
        .find(|end| starts_item(source, *end))
        .unwrap_or(source.len());
    start..end
}

impl TreeOutline {
    /// A parser set to the outline's grammar.
    pub fn parser(&self) -> Option<Parser> {
        let mut parser = Parser::new();
        parser.set_language(&self.grammar.language()).ok()?;
        Some(parser)
    }

    /// [`Self::symbols_by_piece`] for the application's tests.
    #[cfg(feature = "test-support")]
    pub fn symbols_by_piece_for_tests(
        &self,
        parser: &mut Parser,
        source: &[u8],
        piece: usize,
    ) -> Outcome {
        self.symbols_by_piece(parser, source, piece)
    }

    /// The symbols of `source` parsed `piece` bytes at a time. A piece ends
    /// where a line begins, and is used only when its own parse has no error:
    /// a cut inside an item leaves an unterminated string, comment or block,
    /// so it is refused and the piece ends earlier or grows. The last piece
    /// is used as it parses.
    pub(crate) fn symbols_by_piece(
        &self,
        parser: &mut Parser,
        source: &[u8],
        piece: usize,
    ) -> Outcome {
        let piece = piece.max(2);
        let mut result = Vec::new();
        let (mut start, mut rows_before, mut size) = (0usize, 0usize, piece);
        while start < source.len() {
            let limit = start.saturating_add(size).min(source.len());
            let last = limit == source.len();
            let cuts = (start + size / 2..=limit)
                .rev()
                .filter(|at| starts_item(source, *at))
                .take(CUTS_TRIED);
            let ends = if last { Some(limit) } else { None };
            let mut used = None;
            for end in ends.into_iter().chain(cuts.filter(|_| !last)) {
                let Some(tree) = parser.parse(&source[start..end], None) else {
                    return Err("Outline piece parse stopped".into());
                };
                let root = tree.root_node();
                if last || !root.has_error() {
                    let mut symbols = (self.outline)(root, &source[start..end]);
                    for symbol in &mut symbols {
                        symbol.start_byte += start;
                        symbol.line += rows_before;
                        symbol.end_line += rows_before;
                    }
                    used = Some((end, symbols));
                    break;
                }
            }
            let Some((end, symbols)) = used else {
                size = size.saturating_mul(2);
                continue;
            };
            result.extend(symbols);
            rows_before += source[start..end]
                .iter()
                .filter(|byte| **byte == b'\n')
                .count();
            start = end;
            size = piece;
        }
        Ok(result)
    }
}

impl Symbols for TreeOutline {
    fn tree_grammar(&self) -> Option<&'static Grammar> {
        Some(self.grammar)
    }

    fn pieces(&self) -> bool {
        self.by_piece
    }

    fn tree_symbols(&self, root: Node<'_>, source: &[u8]) -> Option<Outcome> {
        Some(Ok((self.outline)(root, source)))
    }

    fn bounded_symbols(&self, source: &[u8], words: &[&str]) -> Option<Vec<Symbol>> {
        let nesting = self.nesting.filter(|_| self.by_piece)?;
        bounded::symbols(self, nesting, source, words)
    }

    fn symbols(&self, source: &[u8]) -> Outcome {
        let mut parser = self.parser().ok_or("Could not initialize outline parser")?;
        if self.by_piece && source.len() > PIECE_BYTES {
            return self.symbols_by_piece(&mut parser, source, PIECE_BYTES);
        }
        let tree = parser.parse(source, None).ok_or("Outline parse stopped")?;
        Ok((self.outline)(tree.root_node(), source))
    }
}
