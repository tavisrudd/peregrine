//! One line scanner for Org structure: headings, property drawers and
//! blocks. Every text-level lookup that runs without a full parse (jump
//! targets, `--zoom` sections, Org ID lookup, coderefs, the document title,
//! block ranges) reads these events, so they agree with each other and with
//! the renderer on what is a heading, a drawer or a block.
//!
//! The rules follow orgize, which the renderer uses:
//! - a heading is a line of stars followed by a space or tab at column 0,
//!   and it ends any open block or drawer;
//! - `#+begin_KIND` opens a block only when a matching `#+end_KIND` line
//!   (case-insensitive, surrounding blanks ignored) comes before the next
//!   heading; otherwise the line is plain text;
//! - `:PROPERTIES:` opens a property drawer that `:END:` closes, both
//!   case-insensitive with surrounding blanks ignored. A drawer before the
//!   first heading holds the file's own properties.

use crate::render::{starts_ascii_ci, todo_keywords};

/// What one source line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineKind<'a> {
    Heading(Heading<'a>),
    /// A `#+begin_KIND` line whose block is closed; `kind` as written.
    BlockBegin {
        kind: &'a str,
    },
    /// A line inside a block; `kind` is the block's.
    BlockLine {
        kind: &'a str,
    },
    /// The block's matching `#+end_KIND` line.
    BlockEnd {
        kind: &'a str,
    },
    DrawerBegin,
    /// A line inside a property drawer, split into `:KEY:` and its value
    /// when it has that shape.
    Property {
        key: &'a str,
        value: &'a str,
    },
    DrawerEnd,
    Text,
}

/// A heading line, split the way the renderer splits it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Heading<'a> {
    pub(crate) level: usize,
    /// The TODO keyword, from the defaults or the file's `#+TODO:` lines.
    pub(crate) keyword: Option<&'a str>,
    /// The title as written, without keyword, priority cookie or tags.
    pub(crate) title: &'a str,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct OrgLine<'a> {
    /// Byte offset of the line start.
    pub(crate) offset: usize,
    /// One-based line number.
    pub(crate) number: usize,
    /// The line without its line ending.
    pub(crate) text: &'a str,
    pub(crate) kind: LineKind<'a>,
}

/// Iterates the lines of an Org document with their structural kind.
pub(crate) struct OrgLines<'a> {
    source: &'a str,
    offset: usize,
    number: usize,
    /// TODO keywords, when headings are split; `None` leaves the whole
    /// heading text as the title.
    keywords: Option<Vec<String>>,
    block: Option<&'a str>,
    drawer: bool,
}

pub(crate) fn lines(source: &str) -> OrgLines<'_> {
    let (todo, done) = todo_keywords(source);
    OrgLines {
        keywords: Some(todo.into_iter().chain(done).collect()),
        ..structure(source)
    }
}

/// Like `lines`, without splitting headings: a heading's title is its whole
/// text after the stars and `keyword` is `None`. It skips the pass over the
/// file's `#+TODO:` lines for callers that only need blocks and drawers.
pub(crate) fn structure(source: &str) -> OrgLines<'_> {
    OrgLines {
        source,
        offset: 0,
        number: 0,
        keywords: None,
        block: None,
        drawer: false,
    }
}

/// The heading level of `line`, if it is a heading line.
pub(crate) fn heading_level(line: &str) -> Option<usize> {
    let stars = line.bytes().take_while(|byte| *byte == b'*').count();
    (stars > 0 && matches!(line.as_bytes().get(stars), Some(b' ' | b'\t'))).then_some(stars)
}

/// The kind of a `#+begin_KIND` line, trimmed, if it is one with a kind.
fn block_begin(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if !starts_ascii_ci(trimmed, "#+begin_") {
        return None;
    }
    let kind = trimmed[8..].split_whitespace().next().unwrap_or("");
    (!kind.is_empty()).then_some(kind)
}

fn is_block_end(line: &str, kind: &str) -> bool {
    let trimmed = line.trim();
    starts_ascii_ci(trimmed, "#+end_") && trimmed[6..].eq_ignore_ascii_case(kind)
}

fn trimmed_is(line: &str, word: &str) -> bool {
    line.trim().eq_ignore_ascii_case(word)
}

impl<'a> OrgLines<'a> {
    /// Whether a block of `kind` opened at the line ending at `after` is
    /// closed before the next heading.
    fn block_closes(&self, after: usize, kind: &str) -> bool {
        for line in self.source[after..].lines() {
            if heading_level(line).is_some() {
                return false;
            }
            if line.trim_start().starts_with('#') && is_block_end(line, kind) {
                return true;
            }
        }
        false
    }

    fn heading(&self, line: &'a str, level: usize) -> Heading<'a> {
        let mut rest = line[level..].trim();
        let Some(keywords) = &self.keywords else {
            return Heading {
                level,
                keyword: None,
                title: rest,
            };
        };
        let mut keyword = None;
        if let Some((first, tail)) = rest.split_once([' ', '\t']).or(Some((rest, ""))) {
            if keywords.iter().any(|word| word == first) {
                keyword = Some(first);
                rest = tail.trim_start();
            }
        }
        if let Some(tail) = rest.strip_prefix("[#") {
            if let Some(close) = tail.find(']') {
                if close <= 1 {
                    rest = tail[close + 1..].trim_start();
                }
            }
        }
        // Trailing tags: a last word of the form `:a:b:` after a blank.
        if let Some(space) = rest.rfind([' ', '\t']) {
            let tags = &rest[space + 1..];
            if tags.len() > 1
                && tags.starts_with(':')
                && tags.ends_with(':')
                && !tags.contains(char::is_whitespace)
            {
                rest = rest[..space].trim_end();
            }
        } else if rest.len() > 1 && rest.starts_with(':') && rest.ends_with(':') {
            rest = "";
        }
        Heading {
            level,
            keyword,
            title: rest,
        }
    }
}

impl<'a> Iterator for OrgLines<'a> {
    type Item = OrgLine<'a>;

    fn next(&mut self) -> Option<OrgLine<'a>> {
        if self.offset >= self.source.len() {
            return None;
        }
        let rest = &self.source[self.offset..];
        let raw = rest.split_inclusive('\n').next()?;
        let offset = self.offset;
        self.offset += raw.len();
        self.number += 1;
        let text = raw.trim_end_matches(['\r', '\n']);
        // Only lines that start with `*`, `#` or `:` (after blanks) can
        // change state, so most lines stop at this byte check.
        let lead = text.trim_start().as_bytes().first().copied();
        let kind = if let Some(level) = heading_level(text) {
            self.block = None;
            self.drawer = false;
            LineKind::Heading(self.heading(text, level))
        } else if let Some(kind) = self.block {
            if lead == Some(b'#') && is_block_end(text, kind) {
                self.block = None;
                LineKind::BlockEnd { kind }
            } else {
                LineKind::BlockLine { kind }
            }
        } else if self.drawer {
            if lead == Some(b':') && trimmed_is(text, ":end:") {
                self.drawer = false;
                LineKind::DrawerEnd
            } else {
                let trimmed = text.trim();
                trimmed
                    .strip_prefix(':')
                    .and_then(|tail| tail.split_once(':'))
                    .filter(|(key, _)| !key.is_empty() && !key.contains(char::is_whitespace))
                    .map_or(LineKind::Property { key: "", value: "" }, |(key, value)| {
                        LineKind::Property {
                            key,
                            value: value.trim(),
                        }
                    })
            }
        } else if let Some(kind) = (lead == Some(b'#')).then(|| block_begin(text)).flatten() {
            if self.block_closes(self.offset, kind) {
                self.block = Some(kind);
                LineKind::BlockBegin { kind }
            } else {
                LineKind::Text
            }
        } else if lead == Some(b':') && trimmed_is(text, ":properties:") {
            self.drawer = true;
            LineKind::DrawerBegin
        } else {
            LineKind::Text
        };
        Some(OrgLine {
            offset,
            number: self.number,
            text,
            kind,
        })
    }
}

/// Byte ranges of `#+begin_` .. `#+end_` blocks, end line included. Like
/// orgize, a block whose end line does not come before the next headline is
/// not a block (see the rules above).
pub(crate) fn block_ranges(source: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for line in structure(source) {
        match line.kind {
            LineKind::BlockBegin { .. } => start = line.offset,
            LineKind::BlockEnd { .. } => {
                let end = source[line.offset..]
                    .find('\n')
                    .map_or(source.len(), |newline| line.offset + newline + 1);
                ranges.push((start, end));
            }
            _ => {}
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::{lines, Heading, LineKind};

    fn kinds(source: &str) -> Vec<LineKind<'_>> {
        lines(source).map(|line| line.kind).collect()
    }

    #[test]
    fn blocks_close_only_on_their_own_end_line() {
        let source = "#+begin_src org\n#+end_example\n* Not a heading?\n#+END_SRC  \n";
        // The heading line ends the unterminated-looking block first, so
        // the begin line is text; a matching end must come before it.
        assert_eq!(
            kinds(source),
            [
                LineKind::Text,
                LineKind::Text,
                LineKind::Heading(Heading {
                    level: 1,
                    keyword: None,
                    title: "Not a heading?"
                }),
                LineKind::Text,
            ]
        );
        let source = "#+begin_src sh\n#+end_example\n#+END_SRC  \nafter\n";
        assert_eq!(
            kinds(source),
            [
                LineKind::BlockBegin { kind: "src" },
                LineKind::BlockLine { kind: "src" },
                LineKind::BlockEnd { kind: "src" },
                LineKind::Text,
            ]
        );
    }

    #[test]
    fn blocks_match_their_kind_not_the_language() {
        let source = "#+begin_src sh\necho\n#+end_src\n";
        assert_eq!(
            kinds(source),
            [
                LineKind::BlockBegin { kind: "src" },
                LineKind::BlockLine { kind: "src" },
                LineKind::BlockEnd { kind: "src" },
            ]
        );
    }

    #[test]
    fn drawers_end_with_trailing_blanks_and_hold_properties() {
        let source = ":PROPERTIES:\n:ID:  file-id \n:END:  \n* Next\n";
        assert_eq!(
            kinds(source)[..3],
            [
                LineKind::DrawerBegin,
                LineKind::Property {
                    key: "ID",
                    value: "file-id"
                },
                LineKind::DrawerEnd,
            ]
        );
    }

    #[test]
    fn headings_split_keyword_priority_and_tags_like_the_renderer() {
        let source =
            "#+TODO: NEXT | DONE\n** NEXT [#A] Plan [[id:x][the link]] :work:urgent:\n* TODO\n";
        let headings: Vec<_> = lines(source)
            .filter_map(|line| match line.kind {
                LineKind::Heading(heading) => Some(heading),
                _ => None,
            })
            .collect();
        assert_eq!(
            headings,
            [
                Heading {
                    level: 2,
                    keyword: Some("NEXT"),
                    title: "Plan [[id:x][the link]]"
                },
                Heading {
                    level: 1,
                    keyword: Some("TODO"),
                    title: ""
                },
            ]
        );
    }
}
