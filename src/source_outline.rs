//! A mode's symbol outline as the viewer reads it: parsed and sanitized once
//! at open ([`parse`]), and structural targets resolved over it. The
//! outline values and the [`Symbols`] capability are in
//! `pere_syntax::outline`; the language walkers here fill them.

use crate::mode::ModeCapabilities as _;

use pere_core::mode::MajorMode;
use pere_syntax::outline::{LabelRole, LabelSpan, Outcome, Symbol, bounded, qualify};
use tree_sitter::Node;

mod data;
mod elisp;
mod nesting;
#[cfg(test)]
pub(crate) mod parse_probe;
pub(crate) use nesting::rust as rust_nesting;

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
    if node.kind() == "method_declaration"
        && let Some(receiver) = go_receiver(node, source)
    {
        return Some(Names {
            label: format!("{kind} ({receiver}) {text}"),
            name: text,
            aliases: Vec::new(),
            scope: Some(receiver),
        });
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
pub(crate) fn parse(mode: &'static MajorMode, source: &[u8]) -> Outcome {
    if mode.symbols().is_none() {
        return Ok(Vec::new());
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
            parse(mode, &bytes)
        })
        .wait_result();
    }
    #[cfg(test)]
    parse_probe::record(source);
    let mut symbols = mode
        .symbols()
        .map_or_else(|| Ok(Vec::new()), |outline| outline.symbols(source))?;
    sanitize_symbols(&mut symbols);
    Ok(symbols)
}

/// The symbol outline of `source` walked from `root`, a parse of all of it
/// with the outline's grammar, sanitized as [`parse`] does; None when the
/// mode's outline does not come from such a tree.
pub(crate) fn parse_tree(
    mode: &'static MajorMode,
    root: Node<'_>,
    source: &[u8],
) -> Option<Outcome> {
    let answer = mode.symbols()?.tree_symbols(root, source)?;
    Some(answer.map(|mut symbols| {
        #[cfg(test)]
        parse_probe::record(source);
        sanitize_symbols(&mut symbols);
        symbols
    }))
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
    if let std::borrow::Cow::Owned(safe) = pere_text::sanitize_label(text) {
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
    if node.kind() == "impl_item"
        && node.child_by_field_name("trait").is_some()
        && let Some(at) = label.rfind(" for ")
    {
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
    // The outline index of each enclosing declaration.
    let mut ancestors = Vec::<usize>::new();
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
            let label_spans = spans(node, &label);
            let parent = ancestors.last().map(|index| {
                let parent: &Symbol = &result[*index];
                (parent.qualified.as_str(), parent.qualified_spans.as_slice())
            });
            let (qualified, qualified_spans) = qualify(parent, &label, &label_spans);
            ancestors.push(result.len());
            result.push(Symbol {
                preamble: false,
                line: node.start_position().row + 1,
                end_line: node.end_position().row + usize::from(node.end_position().column > 0),
                depth,
                label,
                label_spans,
                qualified_spans,
                qualified,
                name,
                aliases,
                scope,
            });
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
        None => resolve_target(&parse(mode, source)?, search),
    }
}

#[cfg(test)]
mod tests;
// The bounded outline and the tags outline live in `pere_syntax::outline`;
// their tests need the language modes, which are here.
#[cfg(test)]
#[path = "source_outline/bounded/tests.rs"]
mod bounded_tests;
#[cfg(test)]
#[path = "source_outline/tags/tests.rs"]
mod tags_tests;
