//! Worker-only YAML literal-scalar facts for the generic highlight capability.

use super::{EmbeddedRegion, Highlight};

pub(super) struct YamlHighlight;

impl Highlight for YamlHighlight {
    fn syntax(&self) -> Option<&'static str> {
        Some("YAML")
    }

    fn embedded_regions(
        &self,
        source: &[u8],
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Option<Vec<EmbeddedRegion>> {
        embedded_regions(source, cancelled)
    }
}

const SAMPLE_BYTES: usize = 8 * 1024;
const POLL_LINES: usize = 64;
const POLL_BYTES: usize = 4 * 1024;

#[derive(Clone, Copy)]
struct Line<'a> {
    text: &'a [u8],
    next: usize,
}

fn line_at<'a>(
    source: &'a [u8],
    start: usize,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<Line<'a>> {
    let mut end = start;
    while end < source.len() && source[end] != b'\n' {
        end += 1;
        if (end - start).is_multiple_of(POLL_BYTES) && cancelled() {
            return None;
        }
    }
    let content_end = if end > start && source[end - 1] == b'\r' {
        end - 1
    } else {
        end
    };
    Some(Line {
        text: &source[start..content_end],
        next: (end + usize::from(end < source.len())).min(source.len()),
    })
}

fn indentation(line: &[u8]) -> Option<usize> {
    let count = line.iter().take_while(|byte| **byte == b' ').count();
    if line.get(count) == Some(&b'\t') {
        None
    } else {
        Some(count)
    }
}

fn body_prefix(line: &[u8], cancelled: &mut dyn FnMut() -> bool) -> Option<(bool, Option<usize>)> {
    let mut leading = 0;
    let mut tab = false;
    while matches!(line.get(leading), Some(b' ' | b'\t')) {
        tab |= line[leading] == b'\t';
        leading += 1;
        if leading % POLL_BYTES == 0 && cancelled() {
            return None;
        }
    }
    Some((leading == line.len(), (!tab).then_some(leading)))
}

#[derive(Clone, Copy)]
enum Header {
    Literal(usize, Option<usize>),
    Folded(usize, Option<usize>),
    Quoted(u8),
}

/// Conservative mapping/sequence-mapping lexer. A colon in a quoted key is
/// text; a quoted value or an inline comment cannot create a block header.
fn header(line: &[u8]) -> Option<Header> {
    let base = indentation(line)?;
    let mut cursor = base;
    if line.get(cursor) == Some(&b'#') || line.get(cursor) == Some(&b'{') {
        return None;
    }
    let sequence = line.get(cursor) == Some(&b'-') && line.get(cursor + 1) == Some(&b' ');
    if sequence {
        cursor += 2;
    }
    let parent_indent = cursor;
    if matches!(line.get(cursor), Some(b'|' | b'>')) {
        return indicator(line, cursor, if sequence { base } else { parent_indent });
    }
    if matches!(line.get(cursor), Some(b'\'' | b'"')) {
        let quote = line[cursor];
        cursor += 1;
        while cursor < line.len() {
            if line[cursor] == quote {
                if quote == b'\'' && line.get(cursor + 1) == Some(&quote) {
                    cursor += 2;
                    continue;
                }
                cursor += 1;
                break;
            }
            if quote == b'"' && line[cursor] == b'\\' {
                cursor += 1;
            }
            cursor += 1;
        }
    } else {
        let key_start = cursor;
        if matches!(line.get(cursor), Some(b'?' | b'[' | b']' | b'!')) {
            return None;
        }
        while let Some(&byte) = line.get(cursor) {
            if byte == b':' && matches!(line.get(cursor + 1), None | Some(b' ' | b'\t')) {
                break;
            }
            // Flow/complex keys, comments and embedded quotes need YAML's
            // full grammar. A plain key can otherwise contain UTF-8, spaces
            // and a colon that is not followed by separation (such as a URL).
            if matches!(
                byte,
                b'[' | b']' | b'{' | b'}' | b',' | b'\'' | b'"' | b'\t'
            ) || byte == b'#' && (cursor == key_start || line[cursor - 1] == b' ')
            {
                return None;
            }
            cursor += 1;
        }
        if !line[key_start..cursor]
            .iter()
            .any(|byte| !byte.is_ascii_whitespace())
        {
            return None;
        }
    }
    while line.get(cursor) == Some(&b' ') {
        cursor += 1;
    }
    if line.get(cursor) != Some(&b':') {
        return None;
    }
    cursor += 1;
    if !matches!(line.get(cursor), None | Some(b' ' | b'\t')) {
        return None;
    }
    while line.get(cursor) == Some(&b' ') {
        cursor += 1;
    }
    if let Some(quote @ (b'\'' | b'"')) = line.get(cursor).copied() {
        // Only a quote still open at end-of-line suppresses apparent headers
        // on following lines. Single quote doubling and double escapes are
        // handled conservatively by the closing search below.
        let mut at = cursor + 1;
        let mut closed = false;
        while at < line.len() {
            if line[at] == quote {
                if quote == b'\'' && line.get(at + 1) == Some(&quote) {
                    at += 2;
                    continue;
                }
                closed = true;
                break;
            }
            if quote == b'"' && line[at] == b'\\' {
                at += 1;
            }
            at += 1;
        }
        return (!closed).then_some(Header::Quoted(quote));
    }
    indicator(line, cursor, parent_indent)
}

fn indicator(line: &[u8], mut cursor: usize, parent_indent: usize) -> Option<Header> {
    let literal = match line.get(cursor) {
        Some(b'|') => true,
        Some(b'>') => false,
        _ => return None,
    };
    cursor += 1;
    let mut chomp = false;
    let mut explicit = None;
    while let Some(byte) = line.get(cursor) {
        match byte {
            b'+' | b'-' if !chomp => chomp = true,
            b'1'..=b'9' if explicit.is_none() => explicit = Some((*byte - b'0') as usize),
            b' ' => break,
            b'#' => break,
            _ => return None,
        }
        cursor += 1;
    }
    while line.get(cursor) == Some(&b' ') {
        cursor += 1;
    }
    if !matches!(line.get(cursor), None | Some(b'#')) {
        return None;
    }
    Some(if literal {
        Header::Literal(parent_indent, explicit)
    } else {
        Header::Folded(parent_indent, explicit)
    })
}

fn close_quote(line: &[u8], quote: u8, cancelled: &mut dyn FnMut() -> bool) -> Option<bool> {
    let mut at = 0;
    let mut next_poll = POLL_BYTES;
    while at < line.len() {
        if at >= next_poll {
            if cancelled() {
                return None;
            }
            next_poll = at + POLL_BYTES;
        }
        if line[at] == quote {
            if quote == b'\'' && line.get(at + 1) == Some(&quote) {
                at += 2;
                continue;
            }
            return Some(true);
        }
        if quote == b'"' && line[at] == b'\\' {
            at += 1;
        }
        at += 1;
    }
    Some(false)
}

fn direct_scalar_quote(line: &[u8]) -> Option<(usize, u8)> {
    let mut at = indentation(line)?;
    if line.get(at) == Some(&b'-') && line.get(at + 1) == Some(&b' ') {
        at += 2;
    }
    match line.get(at) {
        Some(quote @ (b'\'' | b'"')) => Some((at + 1, *quote)),
        _ => None,
    }
}

#[derive(Default)]
struct Flow {
    depth: usize,
    quote: Option<u8>,
}

impl Flow {
    /// A line inside a flow collection cannot start an indentation-delimited
    /// block scalar. Ignore brackets in quotes and comments.
    fn observe(&mut self, line: &[u8]) {
        let mut at = 0;
        while at < line.len() {
            let byte = line[at];
            if let Some(quote) = self.quote {
                if quote == b'"' && byte == b'\\' {
                    at += 2;
                    continue;
                }
                if byte == quote {
                    if quote == b'\'' && line.get(at + 1) == Some(&quote) {
                        at += 2;
                        continue;
                    }
                    self.quote = None;
                }
            } else {
                match byte {
                    b'#' if at == 0 || line[at - 1].is_ascii_whitespace() => break,
                    b'\'' | b'"' => self.quote = Some(byte),
                    b'[' | b'{' => self.depth += 1,
                    b']' | b'}' => self.depth = self.depth.saturating_sub(1),
                    _ => (),
                }
            }
            at += 1;
        }
        if self.depth == 0 {
            self.quote = None;
        }
    }
}

#[derive(Default)]
struct Clues {
    shell: bool,
    python: bool,
}

impl Clues {
    fn observe(&mut self, bytes: &[u8]) {
        let text = bytes.strip_prefix(b" ").unwrap_or(bytes);
        let text = text.strip_prefix(b"\t").unwrap_or(text);
        self.shell |= text.starts_with(b"#!/bin/sh")
            || text.starts_with(b"#!/bin/bash")
            || text.starts_with(b"#!/usr/bin/env bash")
            || text.starts_with(b"set -e")
            || text.starts_with(b"set -o pipefail")
            || text.starts_with(b"export ")
            || text.starts_with(b"echo ")
            || text.starts_with(b"if [ ");
        self.python |= text.starts_with(b"#!/usr/bin/env python")
            || text.strip_prefix(b"def ").is_some_and(function_header)
            || text.strip_prefix(b"class ").is_some_and(class_header)
            || text.strip_prefix(b"import ").is_some_and(import_list)
            || text.strip_prefix(b"from ").is_some_and(|rest| {
                rest.windows(8)
                    .position(|part| part == b" import ")
                    .is_some_and(|split| {
                        dotted_name(&rest[..split]) && import_list(&rest[split + 8..])
                    })
            })
            || text.starts_with(b"print(") && text.ends_with(b")")
            || text.starts_with(b"if __name__")
                && text.windows(2).any(|part| part == b"==")
                && text.ends_with(b":");
    }

    fn syntax(&self) -> Option<&'static str> {
        match (self.shell, self.python) {
            (true, false) => Some("sh"),
            (false, true) => Some("Python"),
            _ => None,
        }
    }
}

fn identifier(name: &[u8]) -> bool {
    name.first()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
        && name[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
}

fn dotted_name(name: &[u8]) -> bool {
    name.split(|byte| *byte == b'.').all(identifier)
}

fn import_list(names: &[u8]) -> bool {
    names.split(|byte| *byte == b',').all(|name| {
        let mut words = name
            .split(|byte| byte.is_ascii_whitespace())
            .filter(|word| !word.is_empty());
        let Some(path) = words.next() else {
            return false;
        };
        if !dotted_name(path) {
            return false;
        }
        match (words.next(), words.next(), words.next()) {
            (None, None, None) => true,
            (Some(word), Some(alias), None) if word == b"as" => identifier(alias),
            _ => false,
        }
    })
}

fn function_header(rest: &[u8]) -> bool {
    let Some(open) = rest.iter().position(|byte| *byte == b'(') else {
        return false;
    };
    identifier(&rest[..open]) && rest.ends_with(b"):")
}

fn class_header(rest: &[u8]) -> bool {
    let Some(name) = rest.strip_suffix(b":") else {
        return false;
    };
    let bare = name
        .iter()
        .position(|byte| *byte == b'(')
        .map_or(name, |open| &name[..open]);
    identifier(bare) && (bare.len() == name.len() || name.ends_with(b")"))
}

pub(super) fn embedded_regions(
    source: &[u8],
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<Vec<EmbeddedRegion>> {
    let source = source.strip_prefix(b"\xef\xbb\xbf").unwrap_or(source);
    let mut regions = Vec::new();
    let (mut byte, mut number) = (0, 0);
    let mut quoted = None;
    let mut flow = Flow::default();
    while byte < source.len() {
        if number % POLL_LINES == 0 && cancelled() {
            return None;
        }
        let line = line_at(source, byte, cancelled)?;
        if let Some(quote) = quoted {
            if close_quote(line.text, quote, cancelled)? {
                quoted = None;
            }
            byte = line.next;
            number += 1;
            continue;
        }
        let was_flow = flow.depth != 0;
        if line.text.len() <= 16 * 1024 {
            flow.observe(line.text);
        }
        let kind = if was_flow || flow.depth != 0 || line.text.len() > 16 * 1024 {
            None
        } else {
            header(line.text)
        };
        byte = line.next;
        number += 1;
        let Some(kind) = kind else {
            if !was_flow && flow.depth == 0 && line.text.len() <= 16 * 1024 {
                if let Some((start, quote)) = direct_scalar_quote(line.text) {
                    if !close_quote(&line.text[start..], quote, cancelled)? {
                        quoted = Some(quote);
                    }
                }
            }
            continue;
        };
        if let Header::Quoted(quote) = kind {
            quoted = Some(quote);
            continue;
        }
        let (parent_indent, explicit) = match kind {
            Header::Literal(indent, explicit) | Header::Folded(indent, explicit) => {
                (indent, explicit)
            }
            Header::Quoted(_) => unreachable!(),
        };
        let start = number;
        let mut body_indent = explicit.map(|amount| parent_indent + amount);
        let mut sampled = 0;
        let mut clues = Clues::default();
        while byte < source.len() {
            if number % POLL_LINES == 0 && cancelled() {
                return None;
            }
            let body = line_at(source, byte, cancelled)?;
            let (blank, indent) = body_prefix(body.text, cancelled)?;
            if !blank {
                let Some(indent) = indent else {
                    break;
                };
                match body_indent {
                    None if indent > parent_indent => body_indent = Some(indent),
                    Some(required) if indent >= required => (),
                    _ => break,
                }
                if sampled < SAMPLE_BYTES {
                    let content = &body.text[indent..];
                    let amount = content.len().min(SAMPLE_BYTES - sampled);
                    clues.observe(&content[..amount]);
                    sampled += amount;
                }
            }
            byte = body.next;
            number += 1;
        }
        if matches!(kind, Header::Literal(_, _)) && number > start {
            regions.push(EmbeddedRegion {
                lines: start..number,
                indent: body_indent.unwrap_or(parent_indent + 1),
                syntax: clues.syntax(),
            });
        }
    }
    Some(regions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regions(source: &str) -> Vec<EmbeddedRegion> {
        embedded_regions(source.as_bytes(), &mut || false).unwrap()
    }

    #[test]
    fn finds_literal_shell_python_and_plain_bodies_without_folded_or_flow_examples() {
        let source = "run: |\n  #!/bin/bash\n  echo hi\n\
                      script: |-\n  def main():\n    print(1)\n\
                      prose: |\n  a single word\n\
                      folded: >\n  run: |\n    echo this is still folded\n\
                      items: [\n  run: |\n]\n\
                      message: \"first line\n  run: |\nsecond line\"\n\
                      'quoted:key': |2+ # note\n  export X=1\n";
        let found = regions(source);
        assert_eq!(found.len(), 4);
        assert_eq!(found[0].lines, 1..3);
        assert_eq!(found[0].indent, 2);
        assert_eq!(found[0].syntax, Some("sh"));
        assert_eq!(found[1].syntax, Some("Python"));
        assert_eq!(found[2].syntax, None);
        assert_eq!(found[3].syntax, Some("sh"));
    }

    #[test]
    fn conflicting_clues_do_not_choose_a_grammar() {
        let source = "mixed: |\n  echo hello\n  def main():\n    pass\n";
        let found = regions(source);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].syntax, None);
    }

    #[test]
    fn multiline_quoted_sequence_cannot_supply_a_fake_nested_header() {
        let source = "- \"first\n  run: |\n    echo hi\n  last\"\nreal: |\n  echo yes\n";
        let found = regions(source);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].lines, 5..6);
        assert_eq!(found[0].syntax, Some("sh"));
    }

    #[test]
    fn root_and_sequence_literal_indicators_keep_their_body_indentation() {
        let root = regions("|\n  echo root\n");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].lines, 1..2);
        assert_eq!(root[0].indent, 2);
        assert_eq!(root[0].syntax, Some("sh"));

        let sequence = regions("- |\n  print(1)\n- run: |2\n    echo nested\n");
        assert_eq!(sequence.len(), 2);
        assert_eq!(sequence[0].lines, 1..2);
        assert_eq!(sequence[0].indent, 2);
        assert_eq!(sequence[0].syntax, Some("Python"));
        assert_eq!(sequence[1].lines, 3..4);
        assert_eq!(sequence[1].indent, 4);
        assert_eq!(sequence[1].syntax, Some("sh"));
    }

    #[test]
    fn unicode_plain_mapping_key_can_start_a_literal_body() {
        let found = regions("部署: |\n  echo ready\n");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].lines, 1..2);
        assert_eq!(found[0].syntax, Some("sh"));
    }

    #[test]
    fn spaced_plain_mapping_key_can_start_a_literal_body() {
        let found = regions("run script: |\n  def main():\n    pass\n");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].lines, 1..3);
        assert_eq!(found[0].syntax, Some("Python"));
        assert!(regions("[run, script]: |\n  echo false\n").is_empty());
        assert!(regions("run # comment: |\n  echo false\n").is_empty());
    }

    #[test]
    fn ordinary_prose_that_starts_with_python_words_stays_plain() {
        let found = regions("prose: |\n  import duties are expensive\n  def things could happen\n");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].syntax, None);
    }

    #[test]
    fn a_utf8_bom_keeps_physical_line_ranges() {
        let found = regions("\u{feff}run: |\n  echo hello\n");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].lines, 1..2);
        assert_eq!(found[0].syntax, Some("sh"));
    }

    #[test]
    fn cancellation_interrupts_an_oversized_line() {
        let mut source = b"run: |\n  ".to_vec();
        source.extend(vec![b'x'; 32 * 1024]);
        let mut checks = 0;
        assert!(embedded_regions(&source, &mut || {
            checks += 1;
            checks == 2
        })
        .is_none());
        assert_eq!(checks, 2);
    }
}
