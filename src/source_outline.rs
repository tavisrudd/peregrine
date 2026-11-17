//! A mode's symbol outline as the viewer reads it: parsed and sanitized once
//! at open ([`parse`]), and structural targets resolved over it. The
//! outline values and the [`Symbols`] capability are in
//! `pere_syntax::outline`; the language walkers that fill them are in
//! `pere_lang::outline`.

use crate::mode::ModeCapabilities as _;

use pere_core::mode::MajorMode;
use pere_syntax::outline::{Outcome, Symbol, bounded};
use tree_sitter::Node;

#[cfg(test)]
pub(crate) mod parse_probe;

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
// The bounded outline and the tags outline live in `pere_syntax::outline`,
// and the JSON, TOML and Emacs Lisp outlines in `pere_lang::outline`; their
// tests read through the viewer's outline parse.
#[cfg(test)]
#[path = "source_outline/bounded/tests.rs"]
mod bounded_tests;
#[cfg(test)]
#[path = "source_outline/data/tests.rs"]
mod data_tests;
#[cfg(test)]
#[path = "source_outline/elisp/tests.rs"]
mod elisp_tests;
#[cfg(test)]
#[path = "source_outline/tags/tests.rs"]
mod tags_tests;
