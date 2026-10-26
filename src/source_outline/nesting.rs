//! Where a source's items nest, from a lexical scan its mode supplies. The
//! bounded outline ([`super::bounded`]) parses only the items around a
//! target's name; these facts say where an item may begin and which braces
//! hold it, without a parse of the whole source.

/// A mode's lexical scan of its source into [`Nesting`].
pub(crate) type NestingScan = fn(&[u8]) -> Option<Nesting>;

/// The braces of a source and the line starts where an item may begin.
pub(crate) struct Nesting {
    /// Each `{ … }`: its open and close bytes and the enclosing block, in
    /// order of opening.
    pub(super) blocks: Vec<Block>,
    /// For the top level (index 0) and each block (its index + 1), the line
    /// starts directly inside it where an item may begin, in order.
    pub(super) starts: Vec<Vec<usize>>,
}

#[derive(Clone, Copy)]
pub(super) struct Block {
    pub(super) open: usize,
    pub(super) close: usize,
    pub(super) parent: Option<usize>,
}

impl Nesting {
    /// The blocks holding byte `at`, outermost first.
    pub(super) fn enclosing(&self, at: usize) -> Vec<usize> {
        let mut next = self
            .blocks
            .partition_point(|block| block.open < at)
            .checked_sub(1);
        // The last block opened before `at` may have closed before it; its
        // ancestors are the candidates then.
        while let Some(index) = next {
            if self.blocks[index].close > at {
                break;
            }
            next = self.blocks[index].parent;
        }
        let mut chain: Vec<usize> =
            std::iter::successors(next, |index| self.blocks[*index].parent).collect();
        chain.reverse();
        chain
    }

    /// The bytes inside `block` (None: the top level) that an item there may
    /// span: from after its open brace to its close brace.
    pub(super) fn body(&self, block: Option<usize>, len: usize) -> std::ops::Range<usize> {
        block.map_or(0..len, |index| {
            self.blocks[index].open + 1..self.blocks[index].close
        })
    }

    /// The item starts directly inside `block` (None: the top level).
    pub(super) fn starts_in(&self, block: Option<usize>) -> &[usize] {
        &self.starts[block.map_or(0, |index| index + 1)]
    }

    /// The run of whole items inside `block` that holds byte `at`: from the
    /// last item start at or before it to the next, or to the block's ends.
    pub(super) fn items_around(
        &self,
        block: Option<usize>,
        at: usize,
        len: usize,
    ) -> std::ops::Range<usize> {
        let body = self.body(block, len);
        let starts = self.starts_in(block);
        let next = starts.partition_point(|start| *start <= at);
        let start = next
            .checked_sub(1)
            .map_or(body.start, |index| starts[index].max(body.start));
        let end = starts
            .get(next)
            .map_or(body.end, |end| (*end).min(body.end));
        start..end
    }
}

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
        if let Some(start) = line_start {
            if !byte.is_ascii_whitespace() {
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
mod tests {
    use super::*;

    fn starts(source: &str, block: Option<usize>) -> Vec<&str> {
        let nesting = rust(source.as_bytes()).unwrap();
        nesting
            .starts_in(block)
            .iter()
            .map(|start| source[*start..].lines().next().unwrap().trim())
            .collect()
    }

    #[test]
    fn parent_lookup_steps_are_linear_in_delimiters_on_both_axes() {
        fn steps(parentheses: usize, siblings: usize) -> usize {
            let source = format!(
                "{{{}{}{}}}",
                "(".repeat(parentheses),
                "{},".repeat(siblings),
                ")".repeat(parentheses)
            );
            let mut steps = 0;
            let nesting = rust_scanning(source.as_bytes(), || steps += 1).unwrap();
            assert_eq!(nesting.blocks.len(), siblings + 1);
            assert_eq!(nesting.blocks[0].parent, None);
            assert!(nesting.blocks[1..]
                .iter()
                .all(|block| block.parent == Some(0)));
            assert!(
                steps <= 2 * (parentheses + siblings + 1),
                "P={parentheses}, B={siblings}, parent steps={steps}"
            );
            steps
        }
        for size in [16, 32, 64, 128, 256] {
            assert_eq!(steps(size, 128), 129);
            assert_eq!(steps(128, size), size + 1);
        }
    }

    #[test]
    fn parent_brace_restores_across_mixed_delimiters_and_sibling_blocks() {
        let source = "fn outer() {
 let tuple = ([{ fn first() {} }, { fn second() {} }]);
}
fn after() {}
";
        let nesting = rust(source.as_bytes()).unwrap();
        let parents: Vec<_> = nesting.blocks.iter().map(|block| block.parent).collect();
        assert_eq!(parents, [None, Some(0), Some(1), Some(0), Some(3), None]);
        assert_eq!(nesting.enclosing(source.find("first").unwrap()), [0, 1]);
        assert_eq!(nesting.enclosing(source.find("second").unwrap()), [0, 3]);
        assert!(nesting.enclosing(source.find("after").unwrap()).is_empty());
        assert_eq!(starts(source, None), ["fn outer() {", "fn after() {}"]);
    }

    #[test]
    fn malformed_delimiters_discard_partial_nesting() {
        for source in ["}", "{)", "({)}", "{(}", "[{]", "([{}"] {
            assert!(rust(source.as_bytes()).is_none(), "{source}");
        }
    }

    #[test]
    fn item_starts_follow_item_ends_outside_strings_and_comments() {
        let source = "use a;\n/* { */\nfn f() {\n    let s = r#\"\n}\nfn fake() {}\n\"#;\n    let c = '{';\n    g('a', b'}', \"}\\\"\")\n        .h();\n}\nimpl<'a> X<'a> {\n    fn m() {}\n}\n";
        assert_eq!(
            starts(source, None),
            ["use a;", "/* { */", "fn f() {", "impl<'a> X<'a> {"]
        );
        assert_eq!(
            starts(source, Some(0)),
            ["let s = r#\"", "let c = '{';", "g('a', b'}', \"}\\\"\")"]
        );
        assert_eq!(starts(source, Some(1)), ["fn m() {}"]);
    }

    #[test]
    fn unbalanced_or_unterminated_sources_have_no_nesting() {
        for source in ["fn f() {", "fn f() }", "fn f() { \"x }", "/* /* */"] {
            assert!(rust(source.as_bytes()).is_none(), "{source}");
        }
    }

    #[test]
    fn where_clauses_and_continuations_do_not_start_items() {
        let source = "fn f<T>()\nwhere\n    T: X,\n{\n    let a = b\n        - c;\n}\n";
        assert_eq!(starts(source, None), ["fn f<T>()"]);
        assert_eq!(starts(source, Some(0)), ["let a = b"]);
    }
}
