//! A structural target resolved from the items around its name, not from a
//! parse of the whole source.
//!
//! A symbol a target names carries that name in its own declaration, so a
//! search for the name's bytes finds a superset of the places to parse. For
//! each, the mode's lexical [`Nesting`] gives the run of whole items holding
//! it inside its innermost block, and the headers and closing braces of the
//! enclosing blocks. One parse over just those ranges (tree-sitter's included
//! ranges keep the file's own rows and columns) yields every symbol of those
//! items with the depth, extent and enclosing path it has in the whole file.
//! Resolution then runs the ordinary rules over them. A parse with an error
//! retries with whole top-level items, and then gives up so the caller parses
//! the whole source.

use super::nesting::Nesting;
use super::Symbol;
use tree_sitter::{Point, Range};

/// Whether a target word can only name symbols that hold it verbatim: letters,
/// digits and `_`, optionally `/`-separated (a path, or a name tried whole).
pub(super) fn plain_word(word: &str) -> bool {
    !word.is_empty()
        && word.split('/').all(|part| {
            !part.is_empty() && part.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
        })
}

/// Start bytes of `word` in `source`, ignoring ASCII case as target matching
/// does.
fn occurrences(source: &[u8], word: &[u8]) -> Vec<usize> {
    let Some((&first, rest)) = word.split_first() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(offset) = source[at..]
        .iter()
        .position(|byte| byte.eq_ignore_ascii_case(&first))
    {
        let start = at + offset;
        let tail = &source[start + 1..];
        if tail.len() >= rest.len() && tail[..rest.len()].eq_ignore_ascii_case(rest) {
            found.push(start);
        }
        at = start + 1;
    }
    found
}

/// The byte ranges to parse for occurrences at `places`: at each, the run of
/// items holding it in its innermost block (`deep`) or at the top level, and
/// each enclosing block's item header and closing tail. Sorted and merged.
fn plan(
    nesting: &Nesting,
    len: usize,
    places: &[usize],
    deep: bool,
) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    for &at in places {
        let chain = if deep {
            nesting.enclosing(at)
        } else {
            Vec::new()
        };
        let mut parent = None;
        for &block in &chain {
            // The item holding this block, minus the part of its body
            // that is not on the way to `at`.
            let open = nesting.blocks[block].open;
            let close = nesting.blocks[block].close;
            let head = nesting.items_around(parent, open, len);
            let tail = nesting.items_around(parent, close, len);
            ranges.push(head.start..open + 1);
            ranges.push(close..tail.end);
            parent = Some(block);
        }
        ranges.push(nesting.items_around(parent, at, len));
    }
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges.into_iter().filter(|range| !range.is_empty()) {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// The tree-sitter ranges of `bytes`, with the rows and columns they have
/// in `source`.
fn included(source: &[u8], bytes: &[std::ops::Range<usize>]) -> Vec<Range> {
    let mut row = 0usize;
    let mut line_start = 0usize;
    let mut counted = 0usize;
    let mut point = |at: usize| {
        for (offset, byte) in source[counted..at].iter().enumerate() {
            if *byte == b'\n' {
                row += 1;
                line_start = counted + offset + 1;
            }
        }
        counted = at;
        Point::new(row, at - line_start)
    };
    bytes
        .iter()
        .map(|range| Range {
            start_byte: range.start,
            end_byte: range.end,
            start_point: point(range.start),
            end_point: point(range.end),
        })
        .collect()
}

/// The symbols of the parts of `source` that hold any of `words` (see
/// [`super::Symbols::bounded_symbols`]); None when no parse of those parts is
/// free of errors, or they are most of the source.
pub(super) fn symbols(
    grammar: &super::TreeOutline,
    nesting: super::NestingScan,
    source: &[u8],
    words: &[&str],
) -> Option<Vec<Symbol>> {
    let mut places: Vec<usize> = words
        .iter()
        .flat_map(|word| occurrences(source, word.as_bytes()))
        .collect();
    if places.is_empty() {
        return Some(Vec::new());
    }
    places.sort_unstable();
    places.dedup();
    let nesting = nesting(source)?;
    let mut parser = grammar.parser()?;
    for deep in [true, false] {
        let bytes = plan(&nesting, source.len(), &places, deep);
        let size: usize = bytes.iter().map(|range| range.len()).sum();
        if size > (source.len() / 2).max(16 << 10) {
            return None;
        }
        parser.set_included_ranges(&included(source, &bytes)).ok()?;
        let tree = parser.parse(source, None)?;
        if !tree.root_node().has_error() {
            return Some((grammar.outline)(tree.root_node(), source));
        }
    }
    None
}

#[cfg(test)]
mod tests;
