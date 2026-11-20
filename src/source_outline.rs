//! A mode's symbol outline as the viewer reads it: parsed and sanitized once
//! at open ([`parse`]), and structural targets resolved over it. The
//! outline values and the [`Symbols`] capability are in
//! `pere_syntax::outline`; the language walkers that fill them are in
//! `pere_lang::outline`.

use crate::mode::ModeCapabilities as _;
use crate::navigation_target::JumpTarget;
use std::ops::Range;

use pere_core::mode::MajorMode;
use pere_syntax::outline::{Outcome, Symbol, Symbols, bounded};
use tree_sitter::Node;

/// The outline a major mode found in its text, as structural motion asks
/// for it: entries in text order, each with a level (1 at the top).
pub(crate) trait OutlineLevels {
    fn entry_count(&self) -> usize;
    fn entry_level(&self, entry: usize) -> usize;

    /// The next (or previous) entry of `entry`'s level before an entry of
    /// a lower level ends its parent, within `within`.
    fn sibling(&self, entry: usize, forward: bool, within: Range<usize>) -> Option<usize> {
        let level = self.entry_level(entry);
        let is_sibling = |&index: &usize| self.entry_level(index) == level;
        let in_parent = |&index: &usize| self.entry_level(index) >= level;
        if forward {
            (entry + 1..within.end.min(self.entry_count()))
                .take_while(in_parent)
                .find(is_sibling)
        } else {
            (within.start..entry)
                .rev()
                .take_while(in_parent)
                .find(is_sibling)
        }
    }

    /// The index after `entry`'s subtree: the next entry whose level is
    /// not deeper, or the entry count.
    fn subtree_end(&self, entry: usize) -> usize {
        let level = self.entry_level(entry);
        (entry + 1..self.entry_count())
            .find(|&index| self.entry_level(index) <= level)
            .unwrap_or(self.entry_count())
    }

    /// The nearest entry before `entry` with a lower level, within
    /// `within`.
    fn parent(&self, entry: usize, within: Range<usize>) -> Option<usize> {
        let level = self.entry_level(entry);
        (within.start..entry)
            .rev()
            .find(|&index| self.entry_level(index) < level)
    }
}

impl OutlineLevels for Vec<usize> {
    fn entry_count(&self) -> usize {
        self.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self[entry]
    }
}

impl OutlineLevels for Vec<Symbol> {
    fn entry_count(&self) -> usize {
        self.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self[entry].depth
    }
}

/// Outline extents, supplied by a mode rather than inferred by the companion.
pub(crate) trait OutlineExtents: OutlineLevels {
    fn entry_start(&self, entry: usize) -> usize;
    fn entry_end(&self, entry: usize) -> usize;
}
impl OutlineExtents for Vec<Symbol> {
    fn entry_start(&self, entry: usize) -> usize {
        self[entry].line
    }
    fn entry_end(&self, entry: usize) -> usize {
        self[entry].end_line
    }
}

/// The number of entries that start at or before `point`; entries ascend.
pub(crate) fn entries_started_by(outline: &dyn OutlineExtents, point: usize) -> usize {
    let mut low = 0;
    let mut high = outline.entry_count();
    while low < high {
        let mid = low + (high - low) / 2;
        if outline.entry_start(mid) <= point {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low
}

/// The innermost entry whose extent `entry_start..=entry_end` contains
/// `line`, the one selection every narrowing to a line target uses. Entries
/// nest, so only the last entry starting by the line and its ancestors can
/// contain it.
pub(crate) fn containing_entry(outline: &dyn OutlineExtents, line: usize) -> Option<usize> {
    let mut entry = entries_started_by(outline, line).checked_sub(1)?;
    loop {
        if outline.entry_end(entry) >= line {
            return Some(entry);
        }
        entry = outline.parent(entry, 0..entry)?;
    }
}

/// The symbol a `--zoom` target narrows to, for printed output and the
/// viewer alike. A line selects the innermost symbol containing it
/// ([`containing_entry`]); a name
/// goes to the outline's resolver. Either way the extent is the symbol's own
/// `line..=end_line`. The buffer preamble is not a symbol, so a line before
/// the first one is outside every symbol, as a line before the first heading
/// is in a document.
pub(crate) fn select_symbol(
    mode: &'static MajorMode,
    symbols: &Vec<Symbol>,
    target: &JumpTarget,
    total_lines: usize,
) -> Result<usize, String> {
    if mode.get::<dyn Symbols>().is_none() {
        return Err("source narrowing is unavailable: this file type has no outline".to_owned());
    }
    let selected = match target {
        JumpTarget::Line(line) => {
            if *line > total_lines {
                return Err(format!("raw line {line} is outside the file"));
            }
            containing_entry(symbols, *line)
                .filter(|index| !symbols[*index].preamble)
                .ok_or_else(|| format!("line {line} is inside no source symbol"))?
        }
        JumpTarget::Heading(name) => resolve_symbol(symbols, &format!("heading:{name}"))?
            .filter(|index| !symbols[*index].preamble)
            .ok_or_else(|| format!("source symbol {name:?} not found"))?,
        JumpTarget::Id(_) | JumpTarget::Anchor(_) => {
            return Err("source files support line and heading jump targets".to_owned());
        }
    };
    Ok(selected)
}

/// [`select_symbol`] for a target in `source` whose outline is not parsed,
/// from only the items around a heading target's name
/// ([`resolve_bounded`]): the symbols read and the selected
/// index among them, with the selection and errors the whole outline gives.
/// None when the target or the mode cannot be bounded.
pub(crate) fn select_bounded_symbol(
    mode: &'static MajorMode,
    source: &[u8],
    target: &JumpTarget,
) -> Option<Result<(Vec<Symbol>, usize), String>> {
    let JumpTarget::Heading(name) = target else {
        return None;
    };
    let BoundedTarget { symbols, resolved } =
        resolve_bounded(mode, source, &format!("heading:{name}"))?;
    Some(
        resolved
            .and_then(|index| index.ok_or_else(|| format!("source symbol {name:?} not found")))
            .map(|index| (symbols, index)),
    )
}

/// [`select_symbol`] for a target in `source`, bounded where it can be
/// ([`select_bounded_symbol`]) and otherwise over the whole outline: the
/// symbols read and the selected index among them.
pub(crate) fn select_source_symbol(
    mode: &'static MajorMode,
    source: &[u8],
    target: &JumpTarget,
    total_lines: usize,
) -> Result<(Vec<Symbol>, usize), String> {
    if let Some(selected) = select_bounded_symbol(mode, source, target) {
        return selected;
    }
    let symbols = parse(mode, source)?;
    let index = select_symbol(mode, &symbols, target, total_lines)?;
    Ok((symbols, index))
}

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
    let target = search.trim_prefix('#');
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
