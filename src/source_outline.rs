//! Imenu-style symbol outlines for source files. The parser runs once at open;
//! scrolling and highlighting never traverse a syntax tree.

use crate::mode::{MajorMode, Symbols};
use tree_sitter::{Language, Node, Parser};

mod bounded;
mod data;
mod elisp;
mod nesting;
mod tags;
pub(crate) use nesting::{rust as rust_nesting, NestingScan};
pub(crate) use tags::TagsOutline;

/// Semantic label ranges supplied by the mode, independent of a tree or picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LabelRole {
    Keyword,
    Name,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LabelSpan {
    pub(crate) bytes: std::ops::Range<usize>,
    pub(crate) role: LabelRole,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Symbol {
    /// A buffer preamble, rather than a declaration from its parser.
    pub(crate) preamble: bool,
    pub(crate) line: usize,
    pub(crate) end_line: usize,
    pub(crate) depth: usize,
    pub(crate) label: String,
    pub(crate) qualified: String,
    pub(crate) label_spans: Vec<LabelSpan>,
    pub(crate) qualified_spans: Vec<LabelSpan>,
    /// Bare name that a `symbol:` path segment matches, without the kind
    /// word, generics or receiver: `fmt`, `Foo`, `Display for Foo`.
    pub(crate) name: String,
    /// Other names the same segment answers to, such as the self type of a
    /// trait impl or the entry name of a TOML array table.
    pub(crate) aliases: Vec<String>,
    /// A logical parent that is not an enclosing declaration, such as a Go
    /// method's receiver type. Paths treat it as one extra segment.
    pub(crate) scope: Option<String>,
}

impl Symbol {
    /// The entry's `--tree` line: its source line, then Org stars for its
    /// depth and the label.
    pub(crate) fn tree_row(&self) -> String {
        format!(
            "{:>5} {} {}",
            self.line,
            "*".repeat(self.depth.min(20) + 1),
            self.label
        )
    }
}

/// The names one outline entry is addressed by.
#[derive(Default)]
struct Names {
    label: String,
    name: String,
    aliases: Vec<String>,
    scope: Option<String>,
}

/// `Foo<T>` → `Foo`, `crate::a::Foo` → `Foo`, `*Item` → `Item`,
/// `List[T]` → `List`.
fn bare_type(text: &str) -> String {
    let text = text.trim().trim_start_matches(['*', '&']).trim();
    let text = text.strip_prefix("mut ").unwrap_or(text).trim();
    let base = text.split(['<', '[']).next().unwrap_or(text).trim();
    base.rsplit("::").next().unwrap_or(base).to_owned()
}

/// A mode's symbol outline from a tree-sitter grammar: the grammar and the
/// function that walks its syntax tree into symbols. Each language's
/// descriptor in `crate::mode` carries one.
pub(crate) struct Grammar {
    pub(crate) language: fn() -> Language,
    pub(crate) outline: fn(Node<'_>, &[u8]) -> Vec<Symbol>,
    /// Whether `outline` of a run of whole top-level items is the same as
    /// its part of the outline of the whole file (a declaration outline:
    /// nothing in one item depends on another). A tree costs about
    /// thirty-five times the text it parses, so a large source is parsed a
    /// piece at a time and each piece's tree dropped.
    pub(crate) by_piece: bool,
    /// The lexical nesting of the language's items, with which a target
    /// is resolved from the items around its name ([`bounded`]); None
    /// resolves every target over the whole outline. Only a `by_piece`
    /// outline uses it.
    pub(crate) nesting: Option<NestingScan>,
}

/// The size of one parse of a large source: a source longer than this is
/// parsed in pieces of about this size.
const PIECE_BYTES: usize = 1 << 18;

/// How many cut points a piece tries before it grows.
const CUTS_TRIED: usize = 3;

/// Whether a piece of a source may start at `at`: the start of a line whose
/// first byte opens something (not indentation, not a closing bracket). The
/// window parse of deep source rows starts at such a line too.
pub(crate) fn starts_item(source: &[u8], at: usize) -> bool {
    (at == 0 || source[at - 1] == b'\n')
        && source
            .get(at)
            .is_some_and(|byte| !byte.is_ascii_whitespace() && !matches!(byte, b'}' | b')' | b']'))
}

/// The top-level item holding byte `at`, by the same line rule that cuts
/// pieces: from the line that starts it to the line that starts the next.
pub(crate) fn item_around(source: &[u8], at: usize) -> std::ops::Range<usize> {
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

impl Grammar {
    fn parser(&self) -> Option<Parser> {
        let mut parser = Parser::new();
        parser.set_language(&(self.language)()).ok()?;
        Some(parser)
    }

    /// The symbols of `source` parsed `piece` bytes at a time. A piece ends
    /// where a line begins, and is used only when its own parse has no error:
    /// a cut inside an item leaves an unterminated string, comment or block,
    /// so it is refused and the piece ends earlier or grows. The last piece
    /// is used as it parses.
    fn symbols_by_piece(&self, parser: &mut Parser, source: &[u8], piece: usize) -> Vec<Symbol> {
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
                    return result;
                };
                let root = tree.root_node();
                if last || !root.has_error() {
                    let mut symbols = (self.outline)(root, &source[start..end]);
                    for symbol in &mut symbols {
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
        result
    }
}

impl Symbols for Grammar {
    fn language(&self) -> Option<Language> {
        Some((self.language)())
    }

    fn pieces(&self) -> bool {
        self.by_piece
    }

    fn tree_symbols(&self, root: Node<'_>, source: &[u8]) -> Option<Vec<Symbol>> {
        Some((self.outline)(root, source))
    }

    fn bounded_symbols(&self, source: &[u8], words: &[&str]) -> Option<Vec<Symbol>> {
        let nesting = self.nesting.filter(|_| self.by_piece)?;
        bounded::symbols(self, nesting, source, words)
    }

    fn symbols(&self, source: &[u8]) -> Vec<Symbol> {
        let Some(mut parser) = self.parser() else {
            return Vec::new();
        };
        if self.by_piece && source.len() > PIECE_BYTES {
            return self.symbols_by_piece(&mut parser, source, PIECE_BYTES);
        }
        let Some(tree) = parser.parse(source, None) else {
            return Vec::new();
        };
        (self.outline)(tree.root_node(), source)
    }
}

pub(crate) use data::{json as json_outline, toml as toml_outline};
pub(crate) use elisp::outline as elisp_outline;

fn declaration(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "function_signature_item"
            | "function_signature"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item"
            | "impl_item"
            | "mod_item"
            | "macro_definition"
            | "type_item"
            | "const_item"
            | "static_item"
            | "function_definition"
            | "class_definition"
            | "function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration"
            | "internal_module"
            | "module"
            | "export_statement"
            | "method_definition"
            | "abstract_method_signature"
            | "generator_function_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "method_declaration"
            | "type_spec"
            | "type_alias"
            | "variable_declarator"
    )
}

fn compact_text(node: Node<'_>, source: &[u8]) -> Option<String> {
    let text = node.utf8_text(source).ok()?;
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn rust_impl(node: Node<'_>, source: &[u8]) -> Option<Names> {
    let self_type = compact_text(node.child_by_field_name("type")?, source)?;
    let generics = node
        .child_by_field_name("type_parameters")
        .and_then(|params| compact_text(params, source))
        .unwrap_or_default();
    let bare = bare_type(&self_type);
    Some(
        if let Some(trait_node) = node.child_by_field_name("trait") {
            let trait_name = compact_text(trait_node, source)?;
            let negative = source.get(trait_node.start_byte().saturating_sub(1)) == Some(&b'!');
            let bang = if negative { "!" } else { "" };
            Names {
                label: format!("impl{generics} {bang}{trait_name} for {self_type}"),
                name: format!("{bang}{} for {bare}", bare_type(&trait_name)),
                aliases: vec![bare],
                scope: None,
            }
        } else {
            Names {
                label: format!("impl{generics} {self_type}"),
                name: bare,
                aliases: Vec::new(),
                scope: None,
            }
        },
    )
}

fn go_receiver(node: Node<'_>, source: &[u8]) -> Option<String> {
    let receiver = node.child_by_field_name("receiver")?;
    let mut cursor = receiver.walk();
    let parameter = receiver
        .named_children(&mut cursor)
        .find(|child| child.kind() == "parameter_declaration")?;
    let receiver_type = parameter.child_by_field_name("type")?;
    let name = bare_type(receiver_type.utf8_text(source).ok()?);
    (!name.is_empty()).then_some(name)
}

/// Whether `node` is inside a TypeScript `declare …` (an ambient context,
/// where a signature is all a function has).
fn is_ambient(node: Node<'_>) -> bool {
    std::iter::successors(node.parent(), Node::parent)
        .any(|ancestor| ancestor.kind() == "ambient_declaration")
}

fn names(node: Node<'_>, source: &[u8]) -> Option<Names> {
    if node.kind() == "variable_declarator" {
        let value = node.child_by_field_name("value")?;
        if !matches!(
            value.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return None;
        }
    }
    if node.kind() == "impl_item" {
        return rust_impl(node, source);
    }
    if node.kind() == "export_statement" {
        // A named default export is indexed by its own declaration; only an
        // anonymous `export default …` needs an entry here.
        let text = node.utf8_text(source).ok()?;
        // `export default name;` re-exports something declared elsewhere.
        let reexport = node
            .child_by_field_name("value")
            .is_some_and(|value| matches!(value.kind(), "identifier" | "member_expression"));
        let anonymous = text.starts_with("export default")
            && !reexport
            && node
                .child_by_field_name("declaration")
                .and_then(|declaration| declaration.child_by_field_name("name"))
                .is_none();
        return anonymous.then(|| Names {
            label: "export default".to_owned(),
            name: "default".to_owned(),
            ..Names::default()
        });
    }
    let name = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("type"))
        .or_else(|| node.child_by_field_name("declarator"))?;
    // An overload signature outside an ambient declaration sits beside its
    // implementation, which is the entry a path should find.
    if node.kind() == "function_signature" && !is_ambient(node) {
        return None;
    }
    let text = if name.kind() == "string" {
        // `declare module "foo"` is addressed as `foo`.
        let quoted = compact_text(name, source)?;
        quoted.trim_matches(['"', '\'']).to_owned()
    } else {
        compact_text(name, source)?
    };
    if text.is_empty() {
        return None;
    }
    let kind = match node.kind() {
        "function_item"
        | "function_signature_item"
        | "function_signature"
        | "function_definition"
        | "function_declaration"
        | "generator_function_declaration" => "fn",
        "method_definition" | "method_declaration" | "abstract_method_signature" => "method",
        "struct_item" => "struct",
        "enum_item" | "enum_declaration" => "enum",
        "union_item" => "union",
        "macro_definition" => "macro",
        "internal_module" | "module" => "namespace",
        "trait_item" => "trait",
        "mod_item" => "mod",
        "class_definition" | "class_declaration" | "abstract_class_declaration" => "class",
        "interface_declaration" => "interface",
        "type_item" | "type_alias_declaration" | "type_spec" | "type_alias" => "type",
        "variable_declarator" => "fn",
        "const_item" => "const",
        "static_item" => "static",
        other => other,
    };
    if node.kind() == "method_declaration" {
        if let Some(receiver) = go_receiver(node, source) {
            return Some(Names {
                label: format!("{kind} ({receiver}) {text}"),
                name: text,
                aliases: Vec::new(),
                scope: Some(receiver),
            });
        }
    }
    Some(Names {
        label: format!("{kind} {text}"),
        name: text,
        aliases: Vec::new(),
        scope: None,
    })
}

/// Parse the symbol outline. Labels are sanitized here once: JSON decoding
/// can turn the text `\u001b` into a real ESC byte even though the source
/// bytes were already sanitized. A mode without a symbol outline has no
/// symbols.
pub(crate) fn parse(mode: &'static MajorMode, source: &[u8]) -> Vec<Symbol> {
    if mode.symbols().is_none() {
        return Vec::new();
    }
    if mode
        .symbols()
        .is_some_and(|symbols| symbols.requires_worker())
        && crate::worker::WorkerPermit::current().is_none()
    {
        // Headless output and pre-terminal target admission keep their existing
        // synchronous contract; the generic preparation worker owns parsing.
        // Live source owners already lend their worker, so they create no job here.
        let bytes = source.to_vec();
        return crate::worker::WorkerJob::spawn("Source outline preparation", move |permit| {
            permit.check()?;
            Ok(parse(mode, &bytes))
        })
        .wait_result()
        .unwrap_or_default();
    }
    let mut symbols = mode
        .symbols()
        .map_or_else(Vec::new, |outline| outline.symbols(source));
    sanitize_symbols(&mut symbols);
    symbols
}

/// The symbol outline of `source` walked from `root`, a parse of all of it
/// with the outline's grammar, sanitized as [`parse`] does; None when the
/// mode's outline does not come from such a tree.
pub(crate) fn parse_tree(
    mode: &'static MajorMode,
    root: Node<'_>,
    source: &[u8],
) -> Option<Vec<Symbol>> {
    let mut symbols = mode.symbols()?.tree_symbols(root, source)?;
    sanitize_symbols(&mut symbols);
    Some(symbols)
}

fn sanitize_symbols(symbols: &mut [Symbol]) {
    for symbol in symbols {
        // Sanitization may change byte lengths. Such a label falls back to its
        // ordinary face rather than applying ranges from unsanitized text.
        if sanitize_symbol_text(&mut symbol.label) {
            symbol.label_spans.clear();
        }
        if sanitize_symbol_text(&mut symbol.qualified) {
            symbol.qualified_spans.clear();
        }
    }
}

fn sanitize_symbol_text(text: &mut String) -> bool {
    if let std::borrow::Cow::Owned(safe) = ov_text::sanitize_label(text) {
        *text = safe;
        return true;
    }
    false
}

/// The declaration outline of the languages whose symbols are nested
/// declarations (Rust, Python, JavaScript, TypeScript, Go).
pub(crate) fn declarations(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    declaration_labels(root, source, |_, _| Vec::new())
}

/// Rust mode supplies syntax roles from its declaration nodes once at parse time.
pub(crate) fn rust_declarations(root: Node<'_>, source: &[u8]) -> Vec<Symbol> {
    declaration_labels(root, source, rust_label_spans)
}

fn rust_label_spans(node: Node<'_>, label: &str) -> Vec<LabelSpan> {
    let keyword = match node.kind() {
        "function_item" | "function_signature_item" => "fn",
        "struct_item" => "struct",
        "enum_item" => "enum",
        "union_item" => "union",
        "trait_item" => "trait",
        "impl_item" => "impl",
        "mod_item" => "mod",
        "type_item" => "type",
        "const_item" => "const",
        "static_item" => "static",
        "macro_definition" => "macro",
        _ => return Vec::new(),
    };
    let mut spans = vec![LabelSpan {
        bytes: 0..keyword.len(),
        role: LabelRole::Keyword,
    }];
    let mut name_start = keyword.len();
    // The parser's impl formatter inserts this separator for trait impls.
    if node.kind() == "impl_item" && node.child_by_field_name("trait").is_some() {
        if let Some(at) = label.rfind(" for ") {
            spans.push(LabelSpan {
                bytes: name_start..at + 1,
                role: LabelRole::Name,
            });
            spans.push(LabelSpan {
                bytes: at + 1..at + 4,
                role: LabelRole::Keyword,
            });
            name_start = at + 4;
        }
    }
    spans.push(LabelSpan {
        bytes: name_start..label.len(),
        role: LabelRole::Name,
    });
    spans
}

fn declaration_labels(
    root: Node<'_>,
    source: &[u8],
    spans: impl Fn(Node<'_>, &str) -> Vec<LabelSpan>,
) -> Vec<Symbol> {
    let mut cursor = root.walk();
    let mut result = Vec::new();
    let mut ancestors = Vec::<String>::new();
    let mut ancestor_spans = Vec::<Vec<LabelSpan>>::new();
    let mut parent_depths = Vec::new();
    let mut depth = 0usize;
    loop {
        let node = cursor.node();
        let label = declaration(node.kind())
            .then(|| names(node, source))
            .flatten();
        let child_depth = if label.is_some() { depth + 1 } else { depth };
        if let Some(Names {
            label,
            name,
            aliases,
            scope,
        }) = label
        {
            ancestors.truncate(depth);
            ancestor_spans.truncate(depth);
            let label_spans = spans(node, &label);
            let mut qualified_spans = Vec::new();
            let mut shift = 0;
            for (parent, roles) in ancestors.iter().zip(&ancestor_spans) {
                qualified_spans.extend(roles.iter().map(|span| LabelSpan {
                    bytes: span.bytes.start + shift..span.bytes.end + shift,
                    role: span.role,
                }));
                shift += parent.len() + " / ".len();
            }
            qualified_spans.extend(label_spans.iter().map(|span| LabelSpan {
                bytes: span.bytes.start + shift..span.bytes.end + shift,
                role: span.role,
            }));
            let qualified = if ancestors.is_empty() {
                label.clone()
            } else {
                format!("{} / {label}", ancestors.join(" / "))
            };
            result.push(Symbol {
                preamble: false,
                line: node.start_position().row + 1,
                end_line: node.end_position().row + usize::from(node.end_position().column > 0),
                depth,
                label: label.clone(),
                label_spans: label_spans.clone(),
                qualified_spans,
                qualified,
                name,
                aliases,
                scope,
            });
            ancestors.push(label);
            ancestor_spans.push(label_spans);
        }
        if cursor.goto_first_child() {
            parent_depths.push(depth);
            depth = child_depth;
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return result;
            }
            depth = parent_depths
                .pop()
                .expect("cursor depth matches parent stack");
        }
    }
}

/// Resolve `symbol:module/type/function`, `heading:...`, or Org's `*name`
/// selector against the parsed declaration hierarchy. Plain file searches
/// remain text searches in the source viewer.
pub(crate) fn is_structural_target(search: &str) -> bool {
    search.starts_with("symbol:")
        || search.starts_with("heading:")
        || search.starts_with('*')
        || search.starts_with('#')
}

fn is_impl(symbol: &Symbol) -> bool {
    symbol.label.starts_with("impl ") || symbol.label.starts_with("impl<")
}

fn segment_matches(symbol: &Symbol, wanted: &str) -> bool {
    symbol.name.eq_ignore_ascii_case(wanted)
        || symbol.label.eq_ignore_ascii_case(wanted)
        || symbol
            .aliases
            .iter()
            .any(|alias| alias.eq_ignore_ascii_case(wanted))
}

/// Indices of symbols whose path ends with `parts`. A path is the enclosing
/// declarations, then the symbol's scope (a Go receiver), then the symbol.
fn matching_symbols(symbols: &[Symbol], parts: &[&str]) -> Vec<usize> {
    let mut stack: Vec<usize> = Vec::new();
    let mut found = Vec::new();
    for (index, symbol) in symbols.iter().enumerate() {
        while stack
            .last()
            .is_some_and(|parent| symbols[*parent].depth >= symbol.depth)
        {
            stack.pop();
        }
        let Some((last, earlier)) = parts.split_last() else {
            break;
        };
        if segment_matches(symbol, last) {
            let mut ok = true;
            let mut scope = symbol.scope.as_deref();
            let mut ancestors = stack.iter().rev();
            for part in earlier.iter().rev() {
                if let Some(receiver) = scope.take() {
                    if !receiver.eq_ignore_ascii_case(part) {
                        ok = false;
                        break;
                    }
                    continue;
                }
                if !ancestors
                    .next()
                    .is_some_and(|parent| segment_matches(&symbols[*parent], part))
                {
                    ok = false;
                    break;
                }
            }
            if ok {
                found.push(index);
            }
        }
        stack.push(index);
    }
    found
}

/// The name a structural target ends with, for a text search when the
/// outline cannot resolve it: `symbol:a/b/run` → `run`.
pub(crate) fn structural_name(search: &str) -> &str {
    let target = search.strip_prefix('#').unwrap_or(search);
    let query = target
        .strip_prefix("symbol:")
        .or_else(|| target.strip_prefix("heading:"))
        .unwrap_or(target)
        .trim_start_matches('*')
        .trim();
    query
        .rsplit('/')
        .map(str::trim)
        .find(|part| !part.is_empty())
        .unwrap_or(query)
}

/// The name or path a structural target asks for, before trimming; None
/// for a plain text search.
fn target_query(search: &str) -> Option<&str> {
    let anchor = search.strip_prefix('#');
    let target = anchor.unwrap_or(search);
    target
        .strip_prefix("symbol:")
        .or_else(|| target.strip_prefix("heading:"))
        .or_else(|| target.strip_prefix('*'))
        .or(anchor)
}

pub(crate) fn resolve_symbol(symbols: &[Symbol], search: &str) -> Result<Option<usize>, String> {
    let Some(query) = target_query(search) else {
        return Ok(None);
    };
    let whole = query.trim_start_matches('*').trim();
    if whole.is_empty() {
        return Err("source symbol target is empty".to_owned());
    }
    // A name may itself contain `/` (Elisp `my/open`, JSON "src/lib"), so the
    // whole query is tried as one name before it is read as a path.
    let mut found = matching_symbols(symbols, &[whole]);
    if found.is_empty() {
        let parts: Vec<_> = whole
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() > 1 {
            found = matching_symbols(symbols, &parts);
        }
    }
    // `Foo` names both `struct Foo` and every `impl … Foo`; a path that ends
    // there means the definition. Impl blocks answer to the type name as a
    // parent segment (`Foo/new`) or when nothing else is called that.
    if found.len() > 1 && found.iter().any(|index| !is_impl(&symbols[*index])) {
        found.retain(|index| !is_impl(&symbols[*index]));
    }
    match found.as_slice() {
        [] => Err(format!("source symbol {query:?} not found")),
        [index] => Ok(Some(*index)),
        _ => Err(format!(
            "source symbol {query:?} is ambiguous; include its parent path"
        )),
    }
}

/// A target resolved from only the symbols around its name.
pub(crate) struct BoundedTarget {
    /// The symbols read, sanitized as [`parse`] makes them.
    pub(crate) symbols: Vec<Symbol>,
    /// [`resolve_symbol`] over them, which is its result over the whole
    /// outline.
    pub(crate) resolved: Result<Option<usize>, String>,
}

/// [`resolve_symbol`] over only the symbols around the target's name, where
/// the mode can bound them ([`Symbols::bounded_symbols`]). None when the target or the mode
/// cannot be bounded; the caller then resolves over [`parse`].
pub(crate) fn resolve_bounded(
    mode: &'static MajorMode,
    source: &[u8],
    search: &str,
) -> Option<BoundedTarget> {
    let whole = target_query(search)?.trim_start_matches('*').trim();
    if !bounded::plain_word(whole) {
        return None;
    }
    let outline = mode
        .symbols()
        .filter(|outline| !outline.requires_worker())?;
    let last = whole.rsplit('/').next().unwrap_or(whole);
    let words: &[&str] = if last == whole {
        &[whole]
    } else {
        &[whole, last]
    };
    let mut symbols = outline.bounded_symbols(source, words)?;
    sanitize_symbols(&mut symbols);
    let resolved = resolve_symbol(&symbols, search);
    Some(BoundedTarget { symbols, resolved })
}

pub(crate) fn resolve_target(symbols: &[Symbol], search: &str) -> Result<Option<usize>, String> {
    resolve_symbol(symbols, search).map(|index| index.map(|index| symbols[index].line))
}

/// [`resolve_target`] in `source`, bounded where it can be
/// ([`resolve_bounded`]) and otherwise over the whole outline.
pub(crate) fn resolve_target_in(
    mode: &'static MajorMode,
    source: &[u8],
    search: &str,
) -> Result<Option<usize>, String> {
    match resolve_bounded(mode, source, search) {
        Some(BoundedTarget { symbols, resolved }) => {
            resolved.map(|index| index.map(|index| symbols[index].line))
        }
        None => resolve_target(&parse(mode, source), search),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// The outline of `source` in the mode the loader picks for `path`.
    fn parse(path: &Path, source: &[u8]) -> Vec<Symbol> {
        super::parse(crate::mode::mode_for(path), source)
    }

    #[test]
    fn rust_declaration_roles_cover_nested_and_unicode_labels() {
        let symbols = super::parse(
            &crate::mode::RUST_MODE,
            "struct Café;\nimpl<T> Display for Café { fn show(&self) {} }\nconst READY: bool = true;\n".as_bytes(),
        );
        let roles = |symbol: &Symbol, qualified: bool| {
            let (label, spans) = if qualified {
                (&symbol.qualified, &symbol.qualified_spans)
            } else {
                (&symbol.label, &symbol.label_spans)
            };
            spans
                .iter()
                .filter(|span| span.role == super::LabelRole::Keyword)
                .map(|span| label[span.bytes.clone()].to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(roles(&symbols[0], false), ["struct"]);
        assert_eq!(roles(&symbols[1], false), ["impl", "for"]);
        assert_eq!(roles(&symbols[2], true), ["impl", "for", "fn"]);
        assert_eq!(roles(&symbols[3], false), ["const"]);
        for symbol in &symbols {
            for (text, spans) in [
                (&symbol.label, &symbol.label_spans),
                (&symbol.qualified, &symbol.qualified_spans),
            ] {
                assert_eq!(spans.first().unwrap().bytes.start, 0);
                assert_eq!(spans.last().unwrap().bytes.end, text.len());
                assert!(spans
                    .iter()
                    .all(|span| text.get(span.bytes.clone()).is_some()));
                assert!(spans
                    .windows(2)
                    .all(|pair| pair[0].bytes.end <= pair[1].bytes.start));
            }
        }
        let other = super::parse(&crate::mode::PYTHON_MODE, b"def run():\n    pass\n");
        assert!(other[0].label_spans.is_empty());
        assert!(other[0].qualified_spans.is_empty());
    }

    #[test]
    fn tree_rows_use_stars_for_depth_and_no_glyphs() {
        let source = b"mod api {\n struct Item;\n impl Item {\n  fn go(&self) {}\n }\n}\n";
        let rows: Vec<String> = parse(Path::new("x.rs"), source)
            .iter()
            .map(Symbol::tree_row)
            .collect();
        assert!(rows[0].starts_with("    1 * "), "{rows:?}");
        assert!(rows[1].starts_with("    2 ** "), "{rows:?}");
        assert!(rows.iter().all(|row| row.is_ascii()), "{rows:?}");
    }

    #[test]
    fn rust_outline_preserves_hierarchy_and_lines() {
        let source = b"mod api {\n struct Item;\n impl Item {\n  fn go(&self) {}\n }\n}\n";
        let symbols = parse(Path::new("x.rs"), source);
        assert!(symbols
            .iter()
            .any(|s| s.line == 1 && s.label.contains("api")));
        assert!(symbols
            .iter()
            .any(|s| s.line == 2 && s.depth == 1 && s.label.contains("Item")));
        assert!(symbols
            .iter()
            .any(|s| s.line == 4 && s.depth >= 2 && s.label.contains("go")));
        assert!(
            symbols
                .iter()
                .any(|s| s.qualified.contains("api / impl Item / fn go")),
            "{symbols:?}"
        );
    }

    #[test]
    fn python_and_typescript_have_nested_methods() {
        for (path, source, method) in [
            (
                "x.py",
                "class Thing:\n    def run(self):\n        pass\n",
                "run",
            ),
            ("x.ts", "class Thing {\n  run() {}\n}\n", "run"),
        ] {
            let symbols = parse(Path::new(path), source.as_bytes());
            assert!(
                symbols
                    .iter()
                    .any(|s| s.line == 2 && s.depth > 0 && s.label.contains(method)),
                "{symbols:?}"
            );
        }
    }

    #[test]
    fn javascript_arrow_function_and_go_type_are_indexed() {
        let js = parse(Path::new("x.js"), b"const run = () => 1;\n");
        assert!(
            js.iter().any(|symbol| symbol.label.contains("fn run")),
            "{js:?}"
        );
        let go = parse(
            Path::new("x.go"),
            b"package main\ntype Item struct{}\nfunc (x Item) Run() {}\n",
        );
        assert!(
            go.iter().any(|symbol| symbol.label.contains("type Item")),
            "{go:?}"
        );
        assert!(
            go.iter().any(|symbol| symbol.label.contains("Run")),
            "{go:?}"
        );
    }

    #[test]
    fn structural_targets_use_hierarchy_and_reject_ambiguous_names() {
        let source = b"mod a { fn run() {} }\nmod b { fn run() {} }\n";
        let symbols = parse(Path::new("x.rs"), source);
        assert_eq!(resolve_target(&symbols, "symbol:a/run"), Ok(Some(1)));
        assert_eq!(resolve_target(&symbols, "*b/run"), Ok(Some(2)));
        assert_eq!(resolve_target(&symbols, "#b/run"), Ok(Some(2)));
        assert!(resolve_target(&symbols, "symbol:run")
            .unwrap_err()
            .contains("ambiguous"));
        assert_eq!(resolve_target(&symbols, "run"), Ok(None));
    }

    #[test]
    fn json_keys_with_escaped_controls_become_safe_labels() {
        let source = br#"{
  "\u001b]2;PWNED-TITLE\u0007k": {"inner": 1},
  "\u009b31mred": {"inner": 2},
  "tab\tcr\rbidi\u202e": {"inner": 3}
}
"#;
        let symbols = parse(Path::new("evil.json"), source);
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert!(labels.contains(&"?]2;PWNED-TITLE?k"), "{labels:?}");
        assert!(labels.contains(&"?31mred"), "{labels:?}");
        assert!(labels.contains(&"tab cr?bidi?"), "{labels:?}");
        for symbol in &symbols {
            for text in [&symbol.label, &symbol.qualified] {
                assert!(
                    !text.chars().any(|ch| ch.is_control() || ch == '\u{202E}'),
                    "{text:?}"
                );
            }
        }
    }

    /// Runs `body` in a child process (this executable run again on `test`),
    /// where a stack overflow aborts the child and fails the parent.
    fn in_child_process(test: &str, body: impl FnOnce()) {
        const CHILD: &str = "OV_OUTLINE_DEEP_CHILD";
        if std::env::var_os(CHILD).is_some() {
            body();
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The JSON outline of `source`, built on a real worker thread.
    fn json_outline_on_worker(source: String) -> Vec<Symbol> {
        crate::worker::WorkerJob::spawn("outline-test", move |_| {
            Ok(super::parse(
                crate::mode::mode_for(Path::new("deep.json")),
                source.as_bytes(),
            ))
        })
        .wait_result()
        .unwrap()
    }

    #[test]
    fn deeply_nested_json_arrays_survive_on_a_worker_stack() {
        in_child_process(
            "source_outline::tests::deeply_nested_json_arrays_survive_on_a_worker_stack",
            || {
                let depth = 4000;
                let symbols = json_outline_on_worker(format!(
                    "{}{{}}{}",
                    "[".repeat(depth),
                    "]".repeat(depth)
                ));
                assert_eq!(symbols[0].label, "[0]");
                assert_eq!(symbols[0].depth, 0);
                let marker = symbols.last().unwrap();
                assert!(marker.label.contains("omitted"), "{}", marker.label);
                assert_eq!(marker.depth, 256);
                assert_eq!(symbols.len(), 257);
                assert_eq!(
                    symbols
                        .iter()
                        .filter(|s| s.label.contains("omitted"))
                        .count(),
                    1
                );
            },
        );
    }

    #[test]
    fn deeply_nested_json_objects_survive_on_a_worker_stack() {
        in_child_process(
            "source_outline::tests::deeply_nested_json_objects_survive_on_a_worker_stack",
            || {
                let depth = 4000;
                let symbols = json_outline_on_worker(format!(
                    "{}{{}}{}",
                    "{\"k\":".repeat(depth),
                    "}".repeat(depth)
                ));
                assert_eq!(symbols[0].label, "k");
                assert_eq!(symbols[255].depth, 255);
                assert!(symbols.last().unwrap().label.contains("omitted"));
                assert!(symbols.len() <= 257);
            },
        );
    }

    #[test]
    fn json_nesting_at_the_depth_limit_has_no_marker() {
        let source = format!("{}{}", "[".repeat(255) + "[]", "]".repeat(255));
        let symbols = parse(Path::new("edge.json"), source.as_bytes());
        assert_eq!(symbols.len(), 255);
        assert!(symbols
            .iter()
            .all(|symbol| !symbol.label.contains("omitted")));
    }

    #[test]
    fn json_outline_uses_container_paths_and_named_array_entries() {
        let source = br#"{
  "modules": [
    {"name": "datalog", "fixtures": {"main": {"hex": "abc"}},
     "calls": [{"label": "prepare", "input": "long scalar"}]}
  ]
}"#;
        let symbols = parse(Path::new("vectors.json"), source);
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "modules",
                "[0] datalog",
                "fixtures",
                "main",
                "calls",
                "[0] prepare"
            ]
        );
        assert_eq!(
            resolve_target(&symbols, "symbol:modules/datalog/calls/prepare"),
            Ok(Some(4))
        );
        assert_eq!(symbols[1].end_line, 4);
    }

    #[test]
    fn toml_outline_nests_tables_and_exposes_keys() {
        let source = b"title = \"demo\"\n[package]\nname = \"ov\"\n[package.metadata]\nmode = \"fast\"\n[[package.items]]\nname = \"first\"\nvalue = 2\n";
        let symbols = parse(Path::new("Cargo.toml"), source);
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "title",
                "table package",
                "name",
                "table metadata",
                "mode",
                "array items · first",
                "name",
                "value"
            ],
            "{symbols:?}"
        );
        assert_eq!(symbols[1].end_line, 8);
        assert_eq!(
            resolve_target(&symbols, "symbol:package/metadata/mode"),
            Ok(Some(5))
        );
    }

    #[test]
    fn toml_quoted_table_key_keeps_its_dot() {
        let symbols = parse(
            Path::new("settings.toml"),
            b"[\"host.name\"]\nvalue = 1\n[\"host.name\".child]\nactive = true\n",
        );
        assert_eq!(symbols[0].label, "table host.name");
        assert_eq!(symbols[2].label, "table child");
        assert_eq!(symbols[2].depth, 1);
    }

    #[test]
    fn elisp_outline_indexes_top_level_and_grouped_definitions() {
        let source = b"(defcustom ov-theme 'dark \"Theme.\")\n(progn\n  (defun ov-open (file) file)\n  (defvar ov-cache nil))\n(use-package consult :ensure t)\n";
        let symbols = parse(Path::new("ov.el"), source);
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "defcustom ov-theme",
                "defun ov-open",
                "defvar ov-cache",
                "use-package consult"
            ],
            "{symbols:?}"
        );
        assert_eq!(resolve_target(&symbols, "symbol:ov-open"), Ok(Some(3)));
    }

    #[test]
    fn rust_trait_impls_keep_the_trait_and_strip_generics_for_lookup() {
        let source = b"struct Foo<T>(T);\nimpl<T> Foo<T> {\n fn new() {}\n}\nimpl<T> Display for Foo<T> {\n fn fmt() {}\n}\nimpl<T> fmt::Debug for Foo<T> {\n fn fmt() {}\n}\n";
        let symbols = parse(Path::new("x.rs"), source);
        let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "struct Foo",
                "impl<T> Foo<T>",
                "fn new",
                "impl<T> Display for Foo<T>",
                "fn fmt",
                "impl<T> fmt::Debug for Foo<T>",
                "fn fmt"
            ]
        );
        assert_eq!(resolve_target(&symbols, "symbol:Foo/new"), Ok(Some(3)));
        assert_eq!(
            resolve_target(&symbols, "symbol:Display for Foo/fmt"),
            Ok(Some(6))
        );
        assert_eq!(
            resolve_target(&symbols, "symbol:Debug for Foo/fmt"),
            Ok(Some(9))
        );
        assert!(resolve_target(&symbols, "symbol:Foo/fmt")
            .unwrap_err()
            .contains("ambiguous"));
    }

    #[test]
    fn go_methods_are_addressed_through_their_receiver() {
        let source = b"package main\ntype A struct{}\ntype B struct{}\nfunc (a A) String() string { return \"a\" }\nfunc (b *B) String() string { return \"b\" }\n";
        let symbols = parse(Path::new("x.go"), source);
        assert!(
            symbols
                .iter()
                .any(|symbol| symbol.label == "method (B) String"),
            "{symbols:?}"
        );
        assert_eq!(resolve_target(&symbols, "symbol:A/String"), Ok(Some(4)));
        assert_eq!(resolve_target(&symbols, "symbol:B/String"), Ok(Some(5)));
        assert!(resolve_target(&symbols, "symbol:String")
            .unwrap_err()
            .contains("ambiguous"));
    }

    #[test]
    fn names_containing_a_slash_resolve_as_one_segment() {
        let elisp = parse(
            Path::new("x.el"),
            b"(defun my/open (file) file)\n(defun other () nil)\n",
        );
        assert_eq!(resolve_target(&elisp, "symbol:my/open"), Ok(Some(1)));
        let json = parse(
            Path::new("x.json"),
            b"{\n \"src/lib\": {\"a\": {}},\n \"src\": {\"lib\": {}}\n}\n",
        );
        assert_eq!(resolve_target(&json, "symbol:src/lib"), Ok(Some(2)));
    }

    #[test]
    fn data_keys_match_whole_names_and_array_table_entries() {
        let json = parse(
            Path::new("x.json"),
            b"{\n \"user name\": {},\n \"other\": {}\n}\n",
        );
        assert!(resolve_target(&json, "symbol:name")
            .unwrap_err()
            .contains("not found"));
        assert_eq!(resolve_target(&json, "symbol:user name"), Ok(Some(2)));
        let toml = parse(
            Path::new("x.toml"),
            b"[package]\n[[package.items]]\nname = \"first\"\n[[package.items]]\nname = \"second\"\nvalue = 1\n",
        );
        assert_eq!(
            resolve_target(&toml, "symbol:package/second/value"),
            Ok(Some(6))
        );
        assert_eq!(resolve_target(&toml, "symbol:package/first"), Ok(Some(2)));
        assert!(resolve_target(&toml, "symbol:package/items")
            .unwrap_err()
            .contains("ambiguous"));
    }

    #[test]
    fn toml_subtable_extends_only_its_own_array_element() {
        let source =
            b"[[items]]\nname = \"first\"\n[[items]]\nname = \"second\"\n[items.sub]\nkey = 1\n";
        let symbols = parse(Path::new("x.toml"), source);
        let ranges: Vec<_> = symbols
            .iter()
            .map(|symbol| (symbol.label.as_str(), symbol.line, symbol.end_line))
            .collect();
        assert_eq!(
            ranges,
            [
                ("array items · first", 1, 2),
                ("name", 2, 2),
                ("array items · second", 3, 6),
                ("name", 4, 4),
                ("table sub", 5, 6),
                ("key", 6, 6)
            ]
        );
    }

    #[test]
    fn outlines_cover_enums_namespaces_signatures_macros_aliases_and_elisp_forms() {
        let labels = |path: &str, source: &str| -> Vec<String> {
            parse(Path::new(path), source.as_bytes())
                .into_iter()
                .map(|symbol| symbol.label)
                .collect()
        };
        assert_eq!(
            labels(
                "x.ts",
                "enum Color { Red }\nabstract class Shape {\n  abstract area(): number;\n}\nnamespace Geo {\n  export function scale() {}\n}\nexport default function () {}\n"
            ),
            [
                "enum Color",
                "class Shape",
                "method area",
                "namespace Geo",
                "fn scale",
                "export default"
            ]
        );
        assert_eq!(
            labels(
                "x.rs",
                "trait Speak {\n    fn speak(&self);\n}\nmacro_rules! square {\n    ($x:expr) => { $x * $x };\n}\nunion Bits { a: u32 }\n"
            ),
            ["trait Speak", "fn speak", "macro square", "union Bits"]
        );
        assert_eq!(
            labels("x.go", "package main\ntype Alias = string\n"),
            ["type Alias"]
        );
        assert_eq!(
            labels(
                "x.el",
                "(defalias 'my-open #'find-file)\n(cl-defstruct (person (:constructor make-person)) name)\n"
            ),
            ["defalias my-open", "cl-defstruct person"]
        );
    }

    #[test]
    fn structural_names_are_the_last_path_segment() {
        assert_eq!(structural_name("symbol:a/b/run"), "run");
        assert_eq!(structural_name("#heading:Foo"), "Foo");
        assert_eq!(structural_name("*run"), "run");
    }

    #[test]
    fn a_type_name_means_the_definition_not_its_impls() {
        let generic = parse(
            Path::new("x.rs"),
            b"struct Foo<T>(T);\nimpl<T> Foo<T> {\n fn new() {}\n}\nimpl<T> Clone for Foo<T> {\n fn clone(&self) -> Self { todo!() }\n}\n",
        );
        assert_eq!(resolve_target(&generic, "symbol:Foo"), Ok(Some(1)));
        assert_eq!(resolve_target(&generic, "symbol:Foo/new"), Ok(Some(3)));
        assert_eq!(
            resolve_target(&generic, "symbol:Clone for Foo"),
            Ok(Some(5))
        );
        let plain = parse(
            Path::new("x.rs"),
            b"struct Bar;\nimpl Bar {\n fn go() {}\n}\n",
        );
        assert_eq!(resolve_target(&plain, "symbol:Bar"), Ok(Some(1)));
        assert_eq!(resolve_target(&plain, "*Bar/go"), Ok(Some(3)));
        let only_impl = parse(Path::new("x.rs"), b"impl Remote {\n fn go() {}\n}\n");
        assert_eq!(resolve_target(&only_impl, "symbol:Remote"), Ok(Some(1)));
    }

    #[test]
    fn default_export_of_a_name_adds_no_entry() {
        for path in ["x.ts", "x.js"] {
            let symbols = parse(
                Path::new(path),
                b"function run() {}\nconst api = { run };\nexport default run;\nexport default api.run;\n",
            );
            let labels: Vec<_> = symbols.iter().map(|symbol| symbol.label.as_str()).collect();
            assert_eq!(labels, ["fn run"], "{path}");
        }
        let anonymous = parse(Path::new("x.js"), b"export default () => 1;\n");
        assert_eq!(anonymous[0].label, "export default");
    }

    /// A declaration grammar over `language`, as a mode descriptor carries it.
    fn declaration_grammar(language: fn() -> Language) -> Grammar {
        Grammar {
            language,
            outline: declarations,
            by_piece: true,
            nesting: None,
        }
    }

    /// The outline of `source` parsed whole and `piece` bytes at a time.
    fn whole_and_by_piece(
        grammar: &Grammar,
        source: &[u8],
        piece: usize,
    ) -> (Vec<Symbol>, Vec<Symbol>) {
        let mut parser = grammar.parser().unwrap();
        let tree = parser.parse(source, None).unwrap();
        let whole = (grammar.outline)(tree.root_node(), source);
        (whole, grammar.symbols_by_piece(&mut parser, source, piece))
    }

    #[test]
    fn a_source_parsed_in_pieces_has_the_same_outline_as_parsed_whole() {
        let rust = declaration_grammar(|| tree_sitter_rust::LANGUAGE.into());
        let mut checked = 0;
        for (path, text) in crate::test_fixtures::SOURCES {
            if !path.ends_with(".rs") {
                continue;
            }
            for piece in [97, 1500, 20_000] {
                let (whole, pieces) = whole_and_by_piece(&rust, text.as_bytes(), piece);
                assert_eq!(whole, pieces, "{path} in pieces of {piece} bytes");
                checked += whole.len();
            }
        }
        assert!(checked > 1000, "the sources hold many symbols");
    }

    #[test]
    fn pieces_keep_python_typescript_and_go_outlines() {
        let python = declaration_grammar(|| tree_sitter_python::LANGUAGE.into());
        let typescript = declaration_grammar(|| tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into());
        let go = declaration_grammar(|| tree_sitter_go::LANGUAGE.into());
        let cases: [(&Grammar, String); 3] = [
            (
                &python,
                "class A:\n    def f(self):\n        return 1\n\n\ndef g():\n    x = 1; y = 2\n    return x\n".repeat(40),
            ),
            (
                &typescript,
                "export class A {\n  run() {}\n}\nfunction g() { return 1 }; const h = () => 2;\ninterface I { a: number }\n".repeat(40),
            ),
            (
                &go,
                "package main\ntype T struct{}\nfunc (t T) Run() {}\nfunc g() {}\n".replace("package main\n", "").repeat(40).replacen("type", "package main\ntype", 1),
            ),
        ];
        for (grammar, text) in &cases {
            for piece in [1, 7, 61, 300] {
                let (whole, pieces) = whole_and_by_piece(grammar, text.as_bytes(), piece);
                assert!(!whole.is_empty());
                assert_eq!(whole, pieces, "pieces of {piece} bytes");
            }
        }
    }

    /// This process's peak resident size. Linux reads `VmHWM`, which `exec`
    /// resets; its `ru_maxrss` keeps the forked parent's peak.
    #[cfg(target_os = "linux")]
    fn peak_resident_kib() -> usize {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse().ok())
            .unwrap()
    }

    /// This process's peak resident size; `ru_maxrss` is in bytes on macOS.
    #[cfg(not(target_os = "linux"))]
    fn peak_resident_kib() -> usize {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: getrusage fills the rusage it is given.
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
            0
        );
        // SAFETY: the call succeeded and filled the zeroed struct.
        let peak = unsafe { usage.assume_init() }.ru_maxrss as usize;
        if cfg!(target_os = "macos") {
            peak / 1024
        } else {
            peak
        }
    }

    /// Peak resident size of parsing a large source, read in a child process
    /// that holds nothing else (the test executable run again on this test).
    #[test]
    fn a_large_source_is_parsed_in_pieces_so_its_tree_stays_small() {
        const CHILD: &str = "OV_OUTLINE_PEAK_CHILD";
        let source_len = 8 << 20;
        if std::env::var_os(CHILD).is_some() {
            let item = "pub struct S<T> { pub v: T }\nimpl<T> S<T> {\n    pub fn get(&self) -> &T { &self.v }\n}\npub fn run(x: usize) -> usize { let y = x * 2; y + 1 }\n";
            let source = item.repeat(source_len / item.len() + 1);
            let symbols = parse(Path::new("big.rs"), source.as_bytes());
            assert!(symbols.len() > 1000);
            let peak_kib = peak_resident_kib();
            println!("PEAK_KIB={peak_kib}");
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "source_outline::tests::a_large_source_is_parsed_in_pieces_so_its_tree_stays_small",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let peak_kib: usize = stdout
            .lines()
            .find_map(|line| line.split("PEAK_KIB=").nth(1))
            .unwrap_or_else(|| {
                panic!(
                    "child printed no peak: {stdout}{}",
                    String::from_utf8_lossy(&output.stderr)
                )
            })
            .parse()
            .unwrap();
        // One tree of the whole source is about thirty-five times its size
        // (nearly 500 MiB here; about 85 MiB with pieces); the pieces and the symbols stay under.
        // mimalloc peaks higher than glibc did (about 190 MiB against 140): the
        // preparation thread abandons its pages when it exits, and large
        // vectors grow by copying where glibc remapped them. Re-measure when
        // workers stop exiting after each job.
        assert!(
            peak_kib < 210 * 1024,
            "parsing {source_len} bytes peaked at {peak_kib} KiB"
        );
    }

    #[test]
    fn typescript_declare_module_lists_its_signatures_under_the_bare_name() {
        let source = b"declare module \"foo\" {\n  export function bar(): void;\n  export interface Baz { a: number }\n}\ndeclare namespace Legacy {\n  function old(): void;\n}\nfunction over(a: string): void;\nfunction over(a: number): void;\nfunction over(a: any) {}\n";
        let symbols = parse(Path::new("x.d.ts"), source);
        let shown: Vec<_> = symbols
            .iter()
            .map(|symbol| (symbol.depth, symbol.label.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                (0, "namespace foo"),
                (1, "fn bar"),
                (1, "interface Baz"),
                (0, "namespace Legacy"),
                (1, "fn old"),
                (0, "fn over"),
            ]
        );
        assert_eq!(resolve_target(&symbols, "symbol:foo/bar"), Ok(Some(2)));
        assert_eq!(resolve_target(&symbols, "symbol:Legacy/old"), Ok(Some(6)));
        assert_eq!(resolve_target(&symbols, "symbol:over"), Ok(Some(10)));
    }
}
