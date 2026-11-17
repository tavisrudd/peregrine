//! The Rust lexical scan into `pere_syntax::outline::nesting::Nesting`, which
//! the bounded outline reads.

use pere_syntax::outline::nesting::{Block, Nesting};

fn ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// The nesting of Rust source: braces outside strings, characters and
/// comments, and the line starts where an item may begin — a line whose
/// previous token ends an item or opens its block (`;`, `}` or `{`, or the
/// start of the file), directly inside a brace or at the top level, with no
/// closing bracket first. None when the scan does not end balanced, outside every
/// string and comment (the source may not parse, so the whole parse decides).
pub(crate) fn rust(source: &[u8]) -> Option<Nesting> {
    rust_scanning(source, || {})
}

// The observer counts actual parent lookup operations in scaling regressions;
// the production instantiation uses a zero-sized no-op closure.
fn rust_scanning(source: &[u8], mut parent_step: impl FnMut()) -> Option<Nesting> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut starts = vec![Vec::new()];
    // Open brackets: Some(block) for a brace, None for `(` or `[`.
    let mut open: Vec<Option<usize>> = Vec::new();
    // Parentheses and brackets do not change this brace. Closing a brace
    // restores its recorded parent without searching the delimiter stack.
    let mut enclosing = None;
    // The last significant byte: whether it ends an item or opens a block.
    let mut item_edge = true;
    let mut line_start = Some(0usize);
    let len = source.len();
    let mut at = 0usize;
    while at < len {
        let byte = source[at];
        if let Some(start) = line_start
            && !byte.is_ascii_whitespace()
        {
            line_start = None;
            let opener = !matches!(byte, b'}' | b')' | b']');
            // Directly inside a brace, not a parenthesis or bracket.
            let list = match open.last() {
                None => Some(0),
                Some(Some(block)) => Some(block + 1),
                Some(None) => None,
            };
            if let (true, true, Some(list)) = (item_edge, opener, list) {
                starts[list].push(start);
            }
        }
        match byte {
            b'\n' => {
                line_start = Some(at + 1);
                at += 1;
            }
            b'/' if source.get(at + 1) == Some(&b'/') => {
                at = memchr_newline(source, at);
            }
            b'/' if source.get(at + 1) == Some(&b'*') => {
                at = block_comment_end(source, at)?;
            }
            b'"' => {
                at = string_end(source, at + 1)?;
                item_edge = false;
            }
            b'\'' => {
                at = quote_end(source, at)?;
                item_edge = false;
            }
            b'{' => {
                let index = blocks.len();
                parent_step();
                blocks.push(Block {
                    open: at,
                    close: usize::MAX,
                    parent: enclosing,
                });
                starts.push(Vec::new());
                open.push(Some(index));
                enclosing = Some(index);
                item_edge = true;
                at += 1;
            }
            b'}' => {
                let index = open.pop()??;
                blocks[index].close = at;
                enclosing = blocks[index].parent;
                item_edge = true;
                at += 1;
            }
            b'(' | b'[' => {
                open.push(None);
                item_edge = false;
                at += 1;
            }
            b')' | b']' => {
                if open.pop()?.is_some() {
                    return None;
                }
                item_edge = false;
                at += 1;
            }
            b';' => {
                item_edge = true;
                at += 1;
            }
            _ if ident_byte(byte) => {
                let end = (at..len)
                    .find(|end| !ident_byte(source[*end]))
                    .unwrap_or(len);
                let word = &source[at..end];
                at = if matches!(word, b"r" | b"br" | b"cr") {
                    raw_string_end(source, end)?.unwrap_or(end)
                } else {
                    end
                };
                item_edge = false;
            }
            _ => {
                if !byte.is_ascii_whitespace() {
                    item_edge = false;
                }
                at += 1;
            }
        }
    }
    if !open.is_empty() {
        return None;
    }
    Some(Nesting { blocks, starts })
}

/// The newline ending the line comment at `at` (or the end of the source).
fn memchr_newline(source: &[u8], at: usize) -> usize {
    source[at..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(source.len(), |offset| at + offset)
}

/// Past the nested block comment opening at `at`; None when unterminated.
fn block_comment_end(source: &[u8], at: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut at = at;
    while at + 1 < source.len() {
        match (source[at], source[at + 1]) {
            (b'/', b'*') => {
                depth += 1;
                at += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => at += 1,
        }
    }
    None
}

/// Past the closing quote of a string whose body starts at `at`.
fn string_end(source: &[u8], mut at: usize) -> Option<usize> {
    while at < source.len() {
        match source[at] {
            b'\\' => at += 2,
            b'"' => return Some(at + 1),
            _ => at += 1,
        }
    }
    None
}

/// Past a raw string whose `r` prefix ends at `at` (`#`s then `"`); Some(None)
/// when no raw string starts there (a raw identifier or a plain name).
fn raw_string_end(source: &[u8], at: usize) -> Option<Option<usize>> {
    let hashes = source[at..]
        .iter()
        .take_while(|byte| **byte == b'#')
        .count();
    if source.get(at + hashes) != Some(&b'"') {
        return Some(None);
    }
    let mut search = at + hashes + 1;
    while search < source.len() {
        if source[search] == b'"'
            && source[search + 1..]
                .iter()
                .take(hashes)
                .filter(|byte| **byte == b'#')
                .count()
                == hashes
        {
            return Some(Some(search + 1 + hashes));
        }
        search += 1;
    }
    None
}

/// Past a character literal at `at`, or just past the quote of a lifetime
/// or label (`'a`), as the Rust lexer tells them apart; None for an escape
/// with no closing quote.
fn quote_end(source: &[u8], at: usize) -> Option<usize> {
    let after = at + 1;
    if source.get(after) == Some(&b'\\') {
        // An escape: `'\n'`, `'\''`, `'\u{10FFFF}'`.
        let from = (after + 2).min(source.len());
        let to = (from + 10).min(source.len());
        return source[from..to]
            .iter()
            .position(|byte| *byte == b'\'')
            .map(|offset| from + offset + 1);
    }
    let width = source.get(after).map_or(1, |byte| utf8_width(*byte));
    Some(if source.get(after + width) == Some(&b'\'') {
        after + width + 1
    } else {
        after
    })
}

fn utf8_width(first: u8) -> usize {
    match first {
        0xF0..=0xFF => 4,
        0xE0..=0xEF => 3,
        0xC0..=0xDF => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests;
