//! One line scanner for Org structure: headings, property drawers and
//! blocks. Every text-level lookup that runs without a full parse (jump
//! targets, `--zoom` sections, Org ID lookup, coderefs, the document title,
//! block ranges) reads these events, so they agree with each other and with
//! the renderer on what is a heading, a drawer or a block.
//!
//! The rules follow orgize, which the renderer uses:
//! - a heading is a line of stars followed by a space at column 0,
//!   and it ends any open block or drawer;
//! - `#+begin_KIND` opens a block only when a matching `#+end_KIND` line
//!   (case-insensitive, surrounding blanks ignored) comes before the next
//!   heading; otherwise the line is plain text;
//! - `:PROPERTIES:` opens a property drawer that `:END:` closes, both
//!   case-insensitive with surrounding blanks ignored. As in Org, a
//!   heading's drawer must come directly after its heading line, or after
//!   the planning line (`SCHEDULED:`, `DEADLINE:`, `CLOSED:`) that follows
//!   it; elsewhere it is a generic drawer and cannot declare properties.
//!   A drawer before the first heading holds the file's own properties.
//! - a closed generic `:NAME:` drawer can appear anywhere in a section;
//!   its interior is drawer text, including list-looking lines.

mod id_lookup;
pub(crate) use id_lookup::{DuplicateId, Resolved, org_source_globs_in, resolve_input_path};

use crate::folds::{DepthText, Fold, Folds, StartupVisibility};
use crate::render::{TodoKeywords, starts_ascii_ci, strip_prefix_ascii_ci};
use std::borrow::Cow;

pub(crate) const BLOCK_BEGIN: &str = "#+begin_";
pub(crate) const BLOCK_END: &str = "#+end_";
pub(crate) const DYNAMIC_BLOCK_BEGIN: &str = "#+BEGIN:";

/// Case-sensitive COMMENT marker on a parsed heading title.
#[inline]
pub(crate) fn is_comment_title(title: &str) -> bool {
    title == "COMMENT" || title.starts_with("COMMENT ")
}

pub(crate) fn id_source_section<'a>(
    source: &'a str,
    wanted: &str,
) -> std::io::Result<Option<&'a str>> {
    property_source_section(source, "ID", wanted)
}

/// The section whose property drawer sets `property` to `wanted`: the
/// heading's subtree, or the whole file for a drawer before the first
/// heading (an org-roam file node). A value set twice is an error.
pub(crate) fn property_source_section<'a>(
    source: &'a str,
    property: &str,
    wanted: &str,
) -> std::io::Result<Option<&'a str>> {
    // The file itself is level 0: no heading closes its section.
    let mut current = (0, 0);
    let mut selected: Option<(usize, usize, Option<usize>)> = None;
    for line in lines(source) {
        match line.kind {
            LineKind::Heading(heading) => {
                if let Some((_, level, end)) = &mut selected
                    && end.is_none()
                    && heading.level <= *level
                {
                    *end = Some(line.offset);
                }
                current = (line.offset, heading.level);
            }
            LineKind::Property { key, value }
                if key.eq_ignore_ascii_case(property) && value == wanted =>
            {
                if selected.is_some() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("Org ID {wanted:?} occurs more than once"),
                    ));
                }
                selected = Some((current.0, current.1, None));
            }
            _ => {}
        }
    }
    Ok(selected.map(|(start, _, end)| &source[start..end.unwrap_or(source.len())]))
}

/// Whether the canonical property scan finds one unambiguous Org ID.
pub(crate) fn org_id_in_file(source: &str, wanted: &str) -> std::io::Result<bool> {
    Ok(id_source_section(source, wanted)?.is_some())
}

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
    /// A closed generic drawer, including misplaced PROPERTIES drawers.
    GenericDrawerBegin,
    GenericDrawerLine,
    GenericDrawerEnd,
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
    /// End of the physical line, including its line ending.
    pub(crate) end: usize,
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
    keywords: Option<Cow<'a, TodoKeywords>>,
    block: Option<&'a str>,
    drawer: bool,
    /// Whether a `:PROPERTIES:` line here opens a drawer: before the first
    /// heading, and right after a heading line or its planning line.
    drawer_allowed: bool,
    /// Whether the previous line was a heading, so a planning line may
    /// follow.
    after_heading: bool,
    seen_heading: bool,
    pending: std::collections::VecDeque<OrgLine<'a>>,
    buffer_drawers: bool,
    generic_end: Option<usize>,
}

/// The lines of `source`, headings split with the TODO keywords it
/// declares itself.
pub(crate) fn lines(source: &str) -> OrgLines<'_> {
    OrgLines {
        keywords: Some(TodoKeywords::scan(source)),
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
        drawer_allowed: true,
        after_heading: false,
        seen_heading: false,
        pending: std::collections::VecDeque::new(),
        buffer_drawers: false,
        generic_end: None,
    }
}

/// Whether `line` is an Org planning line (`SCHEDULED:`, `DEADLINE:` or
/// `CLOSED:` first).
fn is_planning(line: &str) -> bool {
    let trimmed = line.trim_start();
    ["SCHEDULED:", "DEADLINE:", "CLOSED:"]
        .iter()
        .any(|word| trimmed.starts_with(word))
}

/// The heading level of `line`, if it is a heading line.
pub(crate) fn heading_level(line: &str) -> Option<usize> {
    let stars = line.bytes().take_while(|byte| *byte == b'*').count();
    (stars > 0 && line.as_bytes().get(stars) == Some(&b' ')).then_some(stars)
}

/// The shared heading split used by structural facts and row formatting.
/// All ranges address the supplied physical heading line.
pub(crate) struct HeadingParts {
    pub(crate) keyword: Option<std::ops::Range<usize>>,
    pub(crate) done: Option<bool>,
    pub(crate) priority_range: Option<std::ops::Range<usize>>,
    pub(crate) title: std::ops::Range<usize>,
    pub(crate) title_scope: std::ops::Range<usize>,
    pub(crate) tags: Option<std::ops::Range<usize>>,
}

pub(crate) fn heading_parts(
    line: &str,
    level: usize,
    keyword: impl Fn(&str) -> Option<bool>,
) -> HeadingParts {
    heading_parts_with::<false>(line, level, |word| Ok(keyword(word)), &mut || Ok(()))
        .expect("unchecked heading split")
}

pub(crate) fn heading_parts_checked(
    line: &str,
    level: usize,
    keyword: impl FnMut(&str) -> Result<Option<bool>, String>,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<HeadingParts, String> {
    heading_parts_with::<true>(line, level, keyword, check)
}

fn skip_heading_space<const CHECKED: bool>(
    bytes: &[u8],
    mut at: usize,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<usize, String> {
    while matches!(bytes.get(at), Some(b' ' | b'\t')) {
        if CHECKED && at.is_multiple_of(4096) {
            check()?;
        }
        at += 1;
    }
    Ok(at)
}

fn trimmed_bounds(
    text: &str,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<std::ops::Range<usize>, String> {
    let mut start = 0;
    let mut checked = 0;
    for (at, ch) in text.char_indices() {
        if at - checked >= 4096 {
            check()?;
            checked = at;
        }
        if !ch.is_whitespace() {
            start = at;
            break;
        }
        start = at + ch.len_utf8();
    }
    let mut end = text.len();
    let mut checked = end;
    for (at, ch) in text[start..].char_indices().rev() {
        let at = at + start;
        if checked - at >= 4096 {
            check()?;
            checked = at;
        }
        if !ch.is_whitespace() {
            break;
        }
        end = at;
    }
    Ok(start..end)
}

fn heading_parts_with<const CHECKED: bool>(
    line: &str,
    level: usize,
    mut keyword: impl FnMut(&str) -> Result<Option<bool>, String>,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<HeadingParts, String> {
    let bytes = line.as_bytes();
    let mut at = skip_heading_space::<CHECKED>(bytes, level, check)?;
    let mut word = None;
    let mut done = None;
    let mut len = 0;
    while bytes
        .get(at + len)
        .is_some_and(|byte| !byte.is_ascii_whitespace())
    {
        if CHECKED && len.is_multiple_of(4096) {
            check()?;
        }
        len += 1;
    }
    if len > 0 {
        done = keyword(&line[at..at + len])?;
        if done.is_some() {
            word = Some(at..at + len);
            at = skip_heading_space::<CHECKED>(bytes, at + len, check)?;
        }
    }
    let mut priority_range = None;
    if bytes.get(at) == Some(&b'[')
        && bytes.get(at + 1) == Some(&b'#')
        && let Some(ch) = line[at + 2..].chars().next()
        && bytes.get(at + 2 + ch.len_utf8()) == Some(&b']')
    {
        priority_range = Some(at..at + 3 + ch.len_utf8());
        at = skip_heading_space::<CHECKED>(bytes, at + 3 + ch.len_utf8(), check)?;
    }
    let rest = if CHECKED {
        let mut end = line.len();
        while end > at && matches!(bytes[end - 1], b' ' | b'\t' | b'\r') {
            if (line.len() - end).is_multiple_of(4096) {
                check()?;
            }
            end -= 1;
        }
        &line[at..end]
    } else {
        line[at..].trim_end_matches([' ', '\t', '\r'])
    };
    let (raw, tags) = split_heading_tags::<CHECKED>(rest, check)?;
    let title = if CHECKED {
        trimmed_bounds(raw, check)?
    } else {
        let lead = raw.len() - raw.trim_start().len();
        lead..lead + raw.trim().len()
    };
    Ok(HeadingParts {
        keyword: word,
        done,
        priority_range,
        title: at + title.start..at + title.end,
        title_scope: at..at + raw.len(),
        tags: tags.map(|tags| {
            let start = pere_text::checked_substr_range(line, tags, "tags borrow from line").start;
            start..start + tags.len()
        }),
    })
}

/// The length of a heading title's main part: for a title written as
/// `main part :: sub-parts`, the text before the first ` :: ` separator,
/// with trailing whitespace trimmed. The outline tree and heading search
/// name a heading by this part; the body and the header line keep the whole
/// title. `title` is the title as written, without keyword, priority cookie
/// or tags ([`HeadingParts::title`]).
///
/// `None` means the title has no main part and shows whole:
/// - no separator: `::` counts only with whitespace or the title start
///   before it and whitespace or the title end after it, so `std::fs` or a
///   bare `file:a::b` stays whole;
/// - an empty main part (`:: notes`): showing nothing, or only the
///   sub-parts, would hide what the author wrote first, so the whole title
///   shows;
/// - a `::` inside a bracket link (`[[file:x::y]]`), a verbatim or code span
///   (`=a :: b=`, `~a :: b~`), or a span `literal` reports (its argument is a
///   byte range of `title`) does not split.
///
/// Emphasis spanning the separator (`*a :: b*`) is not tracked: the cut
/// leaves its opening marker, which then renders as written.
pub(crate) fn heading_main_part(
    title: &str,
    literal: impl Fn(std::ops::Range<usize>) -> bool,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<Option<usize>, String> {
    let bytes = title.as_bytes();
    let space = |at: usize| matches!(bytes.get(at), Some(b' ' | b'\t'));
    // Org's emphasis borders, as `org-emphasis-regexp-components` sets them.
    let opens = |at: usize| at == 0 || space(at - 1) || b"-('\"{".contains(&bytes[at - 1]);
    let closes = |at: usize| {
        bytes
            .get(at + 1)
            .is_none_or(|next| b" \t-.,;:!?')}\"\\[".contains(next))
    };
    // A closing search that failed fails again from any later opening, so
    // each kind of span searches to the end at most once.
    let mut unclosed = [false; 3];
    let mut at = 0;
    let mut polled = 0;
    while at < bytes.len() {
        if at - polled >= 4096 {
            check()?;
            polled = at;
        }
        match bytes[at] {
            b'[' if bytes.get(at + 1) == Some(&b'[') && !unclosed[0] => {
                match title[at + 2..].find("]]") {
                    Some(end) => {
                        at += 2 + end + 2;
                        continue;
                    }
                    None => unclosed[0] = true,
                }
            }
            marker @ (b'=' | b'~')
                if !unclosed[usize::from(marker == b'~') + 1]
                    && opens(at)
                    && bytes
                        .get(at + 1)
                        .is_some_and(|next| !next.is_ascii_whitespace()) =>
            {
                let close = (at + 2..bytes.len()).find(|&end| {
                    bytes[end] == marker && !bytes[end - 1].is_ascii_whitespace() && closes(end)
                });
                match close {
                    Some(end) => {
                        at = end + 1;
                        continue;
                    }
                    None => unclosed[usize::from(marker == b'~') + 1] = true,
                }
            }
            b':' if bytes.get(at + 1) == Some(&b':')
                && (at == 0 || space(at - 1))
                && (at + 2 == bytes.len() || space(at + 2))
                && !literal(at..at + 2) =>
            {
                let main = title[..at].trim_end();
                return Ok((!main.is_empty()).then_some(main.len()));
            }
            _ => {}
        }
        at += 1;
    }
    Ok(None)
}

/// Orgize's heading tags, shared with the fused heading writer.
fn split_heading_tags<'a, const CHECKED: bool>(
    rest: &'a str,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<(&'a str, Option<&'a str>), String> {
    let bytes = rest.as_bytes();
    if !rest.ends_with(':') {
        return Ok((rest, None));
    }
    let mut i = bytes.len() - 1;
    let mut can_not_be_ws = true;
    let mut children = 1;
    for ii in (0..bytes.len() - 1).rev() {
        if CHECKED && ii.is_multiple_of(4096) {
            check()?;
        }
        if bytes[ii] != b':' {
            continue;
        }
        let item = &rest[ii + 1..i];
        if item.is_empty() {
            children += 1;
            can_not_be_ws = false;
            i = ii;
        } else if tag_item::<CHECKED>(item, check)? {
            children += 2;
            can_not_be_ws = false;
            i = ii;
        } else if tag_spaces::<CHECKED>(item, check)? && !can_not_be_ws {
            children += 2;
            can_not_be_ws = true;
            i = ii;
        } else {
            break;
        }
    }
    if children <= 2 || (i != 0 && !matches!(bytes[i - 1], b' ' | b'\t')) {
        return Ok((rest, None));
    }
    Ok((&rest[..i], Some(&rest[i..])))
}

fn tag_spaces<const CHECKED: bool>(
    item: &str,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    for (at, byte) in item.bytes().enumerate() {
        if CHECKED && at.is_multiple_of(4096) {
            check()?;
        }
        if byte != b' ' && byte != b'\t' {
            return Ok(false);
        }
    }
    Ok(true)
}

fn tag_item<const CHECKED: bool>(
    item: &str,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    let mut checked = 0;
    for (at, ch) in item.char_indices() {
        if CHECKED && at - checked >= 4096 {
            check()?;
            checked = at;
        }
        if !ch.is_alphanumeric() && !matches!(ch, '_' | '@' | '#' | '%') {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The kind of a `#+begin_KIND` line, trimmed, if it is one with a kind.
fn block_begin(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let kind = strip_prefix_ascii_ci(trimmed, BLOCK_BEGIN)?
        .split_whitespace()
        .next()
        .unwrap_or("");
    (!kind.is_empty()).then_some(kind)
}

fn is_block_end(line: &str, kind: &str) -> bool {
    let trimmed = line.trim();
    strip_prefix_ascii_ci(trimmed, BLOCK_END).is_some_and(|rest| rest.eq_ignore_ascii_case(kind))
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

    fn block_closes_checked(
        &self,
        mut at: usize,
        kind: &str,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<bool, String> {
        while at < self.source.len() {
            let len = checked_line_len(&self.source.as_bytes()[at..], check)?;
            let line = &self.source[at..at + len];
            if heading_level(line).is_some() {
                return Ok(false);
            }
            if line.trim_start().starts_with('#') && is_block_end(line, kind) {
                return Ok(true);
            }
            at += len;
        }
        Ok(false)
    }

    fn heading(&self, line: &'a str, level: usize) -> Heading<'a> {
        if self.keywords.is_none() {
            return Heading {
                level,
                keyword: None,
                title: line[level..].trim(),
            };
        }
        let parts = heading_parts(line, level, |word| {
            self.keywords
                .as_ref()
                .and_then(|keywords| keywords.kind(word))
        });
        Heading {
            level,
            keyword: parts.keyword.map(|range| &line[range]),
            title: &line[parts.title],
        }
    }
}

impl<'a> Iterator for OrgLines<'a> {
    type Item = OrgLine<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        self.next_with::<false>(&mut || Ok(()))
            .expect("unchecked scanner")
    }
}

impl<'a> OrgLines<'a> {
    /// Canonical worker preparation retains provisional events so drawers
    /// are resolved in one physical pass. Lightweight callers keep their
    /// allocation-free closure probes, using the same transition rules.
    pub(crate) fn buffered_drawers(mut self) -> Self {
        self.buffer_drawers = true;
        self
    }

    pub(crate) fn next_checked(
        &mut self,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Option<OrgLine<'a>>, String> {
        self.next_with::<true>(check)
    }

    fn next_with<const CHECKED: bool>(
        &mut self,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Option<OrgLine<'a>>, String> {
        if let Some(line) = self.pending.pop_front() {
            if CHECKED {
                check()?;
            }
            return Ok(Some(line));
        }
        let Some(first) = self.next_raw::<CHECKED>(check)? else {
            return Ok(None);
        };
        if first.kind != LineKind::Text || !drawer_name(first.text) {
            return Ok(Some(first));
        }
        if self.buffer_drawers {
            self.drawer_with::<CHECKED, true>(first, check)
        } else {
            self.drawer_with::<CHECKED, false>(first, check)
        }
    }

    fn drawer_with<const CHECKED: bool, const BUFFERED: bool>(
        &mut self,
        mut first: OrgLine<'a>,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Option<OrgLine<'a>>, String> {
        // Save scalar cursor state for allocation-free callers. Preparation
        // instead retains these same events and never scans their bytes again.
        let saved = (
            self.offset,
            self.number,
            self.block,
            self.drawer,
            self.drawer_allowed,
            self.after_heading,
            self.seen_heading,
        );
        let mut closed = None;
        while let Some(mut line) = self.next_raw::<CHECKED>(check)? {
            let heading = matches!(line.kind, LineKind::Heading(_));
            if !heading && trimmed_is(line.text, ":end:") {
                closed = Some(line.offset);
                line.kind = LineKind::GenericDrawerEnd;
            }
            if BUFFERED {
                self.pending.push_back(line);
            }
            if heading || closed.is_some() {
                break;
            }
        }
        if !BUFFERED {
            (
                self.offset,
                self.number,
                self.block,
                self.drawer,
                self.drawer_allowed,
                self.after_heading,
                self.seen_heading,
            ) = saved;
            self.generic_end = closed;
        }
        if closed.is_some() {
            first.kind = LineKind::GenericDrawerBegin;
            if BUFFERED {
                for buffered in &mut self.pending {
                    if CHECKED {
                        check()?;
                    }
                    if buffered.kind != LineKind::GenericDrawerEnd {
                        buffered.kind = LineKind::GenericDrawerLine;
                    }
                }
                self.block = None;
                self.drawer = false;
                self.after_heading = false;
                self.drawer_allowed = !self.seen_heading;
            }
        }
        Ok(Some(first))
    }

    fn next_raw<const CHECKED: bool>(
        &mut self,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Option<OrgLine<'a>>, String> {
        if CHECKED {
            check()?;
        }
        if self.offset >= self.source.len() {
            return Ok(None);
        }
        let rest = &self.source[self.offset..];
        let len = if CHECKED {
            checked_line_len(rest.as_bytes(), check)?
        } else {
            rest.split_inclusive('\n')
                .next()
                .expect("nonempty scanner remainder")
                .len()
        };
        let raw = &rest[..len];
        #[cfg(test)]
        tests::SOURCE_BYTES.update(|n| n + len);
        let offset = self.offset;
        self.offset += raw.len();
        self.number += 1;
        let text = raw.trim_end_matches(['\r', '\n']);
        // Only lines that start with `*`, `#` or `:` (after blanks) can
        // change state, so most lines stop at this byte check.
        let lead = text.trim_start().as_bytes().first().copied();
        let after_heading = std::mem::take(&mut self.after_heading);
        let drawer_allowed = std::mem::replace(&mut self.drawer_allowed, !self.seen_heading);
        let kind = if let Some(end) = self.generic_end {
            if offset == end {
                self.generic_end = None;
                LineKind::GenericDrawerEnd
            } else {
                LineKind::GenericDrawerLine
            }
        } else if let Some(level) = heading_level(text) {
            self.block = None;
            self.drawer = false;
            self.seen_heading = true;
            self.after_heading = true;
            self.drawer_allowed = true;
            let heading = if CHECKED && self.keywords.is_none() {
                let range = trimmed_bounds(&text[level..], check)?;
                Heading {
                    level,
                    keyword: None,
                    title: &text[level + range.start..level + range.end],
                }
            } else {
                self.heading(text, level)
            };
            LineKind::Heading(heading)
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
            let closed = if CHECKED {
                self.block_closes_checked(self.offset, kind, check)?
            } else {
                self.block_closes(self.offset, kind)
            };
            if closed {
                self.block = Some(kind);
                LineKind::BlockBegin { kind }
            } else {
                LineKind::Text
            }
        } else if drawer_allowed && lead == Some(b':') && trimmed_is(text, ":properties:") {
            self.drawer = true;
            LineKind::DrawerBegin
        } else {
            if after_heading && is_planning(text) {
                self.drawer_allowed = true;
            }
            LineKind::Text
        };
        Ok(Some(OrgLine {
            offset,
            number: self.number,
            end: self.offset,
            text,
            kind,
        }))
    }
}

pub(crate) fn checked_line_len(
    bytes: &[u8],
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<usize, String> {
    let mut at = 0;
    while at < bytes.len() {
        check()?;
        let end = (at + 4096).min(bytes.len());
        if let Some(newline) = bytes[at..end].iter().position(|byte| *byte == b'\n') {
            return Ok(at + newline + 1);
        }
        at = end;
    }
    Ok(at)
}

/// The file's `#+STARTUP:` visibility word; the last one wins.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Startup {
    /// `showall` or `nofold`, and a file without a word: nothing folded.
    ShowAll,
    /// `overview` or `fold`: top-level headings only.
    Overview,
    /// `content`: every heading, no body text.
    Content,
    /// `show2levels` to `show5levels`: headings down to that level, no
    /// body text.
    Levels(usize),
    /// `showeverything`: nothing folded, drawers open.
    Everything,
}

/// A heading's `:VISIBILITY:` property.
#[derive(Clone, Copy)]
enum Visibility {
    Folded,
    Children,
    Content,
    All,
}

/// How an Org buffer first shows, from the file's `#+STARTUP:` keyword and
/// each heading's `:VISIBILITY:` property, as Emacs's
/// `org-cycle-set-startup-visibility` reads them:
/// - `overview` (or `fold`) folds every heading, so only the top level
///   shows; `content` shows every heading with its body hidden;
///   `show2levels` to `show5levels` show the headings down to that level,
///   bodies hidden, the deepest shown level folded; `showall` (or `nofold`)
///   folds nothing; `showeverything` folds nothing and opens drawers. The
///   last such word wins.
/// - Unless the word is `showeverything`, the properties then apply in
///   document order: `folded` folds the heading, `children` opens it and
///   folds every heading below it, so its direct children show folded,
///   `content` hides the body of it and of every heading below it, and
///   `all` opens it and every heading below it.
pub(crate) fn startup_visibility(source: &str) -> StartupVisibility {
    let mut startup = Startup::ShowAll;
    // Offset, level and `:VISIBILITY:` of each heading.
    let mut headings: Vec<(usize, usize, Option<Visibility>)> = Vec::new();
    for line in structure(source) {
        match line.kind {
            LineKind::Heading(heading) => headings.push((line.offset, heading.level, None)),
            LineKind::Text if headings.is_empty() => {
                let rest = line.text.trim_start();
                if starts_ascii_ci(rest, "#+startup:") {
                    for word in rest["#+startup:".len()..].split_whitespace() {
                        startup = match word.to_ascii_lowercase().as_str() {
                            "overview" | "fold" => Startup::Overview,
                            "content" => Startup::Content,
                            "showall" | "nofold" => Startup::ShowAll,
                            "showeverything" => Startup::Everything,
                            "show2levels" => Startup::Levels(2),
                            "show3levels" => Startup::Levels(3),
                            "show4levels" => Startup::Levels(4),
                            "show5levels" => Startup::Levels(5),
                            _ => continue,
                        };
                    }
                }
            }
            LineKind::Property { key, value } if key.eq_ignore_ascii_case("visibility") => {
                if let Some(heading) = headings.last_mut() {
                    heading.2 = match value.to_ascii_lowercase().as_str() {
                        "folded" => Some(Visibility::Folded),
                        "children" => Some(Visibility::Children),
                        "content" => Some(Visibility::Content),
                        "all" => Some(Visibility::All),
                        _ => None,
                    };
                }
            }
            _ => {}
        }
    }
    let mut folds = match startup {
        Startup::ShowAll | Startup::Everything => Folds::new(),
        Startup::Overview => {
            Folds::to_depth(headings.iter().map(|h| (h.0, h.1)), 1, DepthText::Hidden)
        }
        Startup::Content => {
            let mut folds = Folds::new();
            for heading in &headings {
                folds.set(heading.0, Some(Fold::Body));
            }
            folds
        }
        Startup::Levels(shown) => Folds::to_depth(
            headings.iter().map(|h| (h.0, h.1)),
            shown,
            DepthText::Hidden,
        ),
    };
    if startup != Startup::Everything {
        for (index, &(offset, level, visibility)) in headings.iter().enumerate() {
            let Some(visibility) = visibility else {
                continue;
            };
            let below = headings[index + 1..]
                .iter()
                .take_while(|heading| heading.1 > level)
                .map(|heading| heading.0);
            // The heading's own fold, and its descendants' when they change.
            let (own, descendants) = match visibility {
                Visibility::Folded => (Some(Fold::Subtree), None),
                Visibility::Children => (None, Some(Some(Fold::Subtree))),
                Visibility::Content => (Some(Fold::Body), Some(Some(Fold::Body))),
                Visibility::All => (None, Some(None)),
            };
            folds.set(offset, own);
            if let Some(fold) = descendants {
                for heading in below {
                    folds.set(heading, fold);
                }
            }
        }
    }
    StartupVisibility {
        folds,
        show_drawers: startup == Startup::Everything,
    }
}

/// Leading indentation as a byte offset and display column.
pub(crate) fn indentation(line: &str) -> (usize, usize) {
    let mut column = 0;
    let mut bytes = 0;
    for byte in line.bytes() {
        match byte {
            b' ' => column += 1,
            b'\t' => column += pere_text::tab_width(column),
            _ => break,
        }
        bytes += 1;
    }
    (bytes, column)
}

/// The byte indent of a plain list item's first line (`- `, `+ `, an indented
/// `* `, `1.` or `1)` then a space), or `None` for any other line.
pub(crate) fn list_item_indent(line: &str) -> Option<usize> {
    let (indent, _) = indentation(line);
    list_item_indent_at(line, indent)
}

fn list_item_indent_at(line: &str, indent: usize) -> Option<usize> {
    let body = &line[indent..];
    if indent > 0
        && ["- ", "+ ", "* "]
            .iter()
            .any(|marker| body.starts_with(marker))
    {
        return Some(indent);
    }
    if ["- ", "+ "].iter().any(|marker| body.starts_with(marker)) {
        return Some(indent);
    }
    let digits = body
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    (digits > 0
        && matches!(body.as_bytes().get(digits), Some(b'.' | b')'))
        && body.as_bytes().get(digits + 1) == Some(&b' '))
    .then_some(indent)
}

/// A plain list item as `org-cycle` folds it, found by [`ListItemArena`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ListItem {
    /// Byte offset of the item's first line.
    pub(crate) offset: usize,
    /// Nesting depth: 1 for the item scanned from, 2 for its sub-items.
    pub(crate) depth: usize,
    /// Where the item ends, before the blank lines after it (Org's
    /// `org-list-get-item-end-before-blank`): its sub-items included.
    pub(crate) end: usize,
    /// Whether the item has text of its own below its first line, outside
    /// its sub-items.
    pub(crate) body: bool,
}

impl ListItem {
    /// What a fold on the item hides: from the line after its first to its
    /// end, empty when it is one line.
    pub(crate) fn hidden(&self, text: &str) -> std::ops::Range<usize> {
        let first_end = text[self.offset..]
            .find('\n')
            .map_or(text.len(), |newline| self.offset + newline + 1);
        first_end.min(self.end)..self.end
    }
}

/// The plain list item whose first line starts at byte `line` of `text`,
/// then each of its sub-items at any depth, in order; empty when that line
/// is no item. Org's rules: a line belongs to an item while it is indented
/// more than the item's bullet (lines inside a block go with the block's
/// first line), and a heading or two blank lines in a row end the list.
#[cfg(test)]
pub(crate) fn list_items(text: &str, line: usize) -> Vec<ListItem> {
    if element_at(text, line) != pere_core::mode::Element::Item {
        return Vec::new();
    }
    let mut arena = ListItemArena::default();
    arena.scan(text, line);
    arena.items
}

/// Reusable list extent scan storage; semantics are shared with `list_items`.
#[derive(Default)]
pub(crate) struct ListItemArena {
    items: Vec<ListItem>,
    descendants: Vec<usize>,
    open: Vec<(usize, usize)>,
    last_text_end: usize,
    blank_run: usize,
}

impl ListItemArena {
    pub(crate) fn reset(&mut self) {
        self.items.clear();
        self.descendants.clear();
        self.open.clear();
        self.last_text_end = 0;
        self.blank_run = 0;
    }

    pub(crate) fn state(&self) -> (&[ListItem], &[(usize, usize)], usize) {
        (&self.items, &self.open, self.last_text_end)
    }

    pub(crate) fn scan(&mut self, text: &str, line: usize) -> &[ListItem] {
        self.reset();
        self.last_text_end = line;
        // Renderer and survey callers already established a canonical item.
        // Property and generic drawers suppress the same item events, so the
        // extent reducer can start here without rescanning the section prefix.
        let Some(rest) = text.get(line..) else {
            return &self.items;
        };
        if line > 0 && !text[..line].ends_with('\n') {
            return &self.items;
        }
        for mut scanned in structure(rest) {
            scanned.offset += line;
            scanned.end += line;
            if self.items.is_empty()
                && (scanned.offset != line
                    || line_element(scanned) != pere_core::mode::Element::Item)
            {
                break;
            }
            if !self
                .push::<false>(scanned, &mut || Ok(()))
                .expect("unchecked item reducer")
            {
                break;
            }
        }
        self.finish(&mut || Ok(())).expect("unchecked item finish");
        &self.items
    }

    fn close_one(&mut self) {
        if let Some((index, _)) = self.open.pop() {
            self.items[index].end = self.last_text_end;
            self.descendants[index] = self.items.len();
        }
    }

    fn finish(&mut self, check: &mut impl FnMut() -> Result<(), String>) -> Result<(), String> {
        while !self.open.is_empty() {
            check()?;
            self.close_one();
        }
        Ok(())
    }

    /// The one item extent reducer, shared by standalone and prepared scans.
    pub(crate) fn push<const FOREST: bool>(
        &mut self,
        line: OrgLine<'_>,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<bool, String> {
        check()?;
        if matches!(line.kind, LineKind::Heading(_)) {
            self.finish(check)?;
            self.blank_run = 0;
            return Ok(FOREST);
        }
        let in_block = matches!(
            line.kind,
            LineKind::BlockLine { .. } | LineKind::BlockEnd { .. }
        );
        if line.text.trim().is_empty() && !in_block {
            self.blank_run += 1;
            if self.blank_run >= 2 {
                self.finish(check)?;
                return Ok(FOREST);
            }
            return Ok(true);
        }
        self.blank_run = 0;
        if !in_block {
            let (bytes, indent) = indentation(line.text);
            while self
                .open
                .last()
                .is_some_and(|(_, bullet)| *bullet >= indent)
            {
                check()?;
                self.close_one();
            }
            let item = (line.kind == LineKind::Text
                && list_item_indent_at(line.text, bytes).is_some())
            .then_some(indent);
            match (item, self.open.last()) {
                (Some(bullet), _) if FOREST || self.items.is_empty() || !self.open.is_empty() => {
                    self.items.push(ListItem {
                        offset: line.offset,
                        depth: self.open.len() + 1,
                        end: line.end,
                        body: false,
                    });
                    self.descendants.push(0);
                    self.open.push((self.items.len() - 1, bullet));
                }
                (None, Some((index, _))) => self.items[*index].body = true,
                _ if !FOREST => return Ok(false),
                _ => {}
            }
        } else if let Some((index, _)) = self.open.last() {
            self.items[*index].body = true;
        }
        self.last_text_end = line.end;
        Ok(true)
    }
}

/// Immutable scanner fold indices retained by the canonical SourceFacts owner.
#[derive(Default)]
pub(crate) struct FoldFacts {
    lines: Vec<(usize, pere_core::mode::Element)>,
    bodies: Vec<(usize, [bool; 2])>,
    items: ListItemArena,
    drawers: Vec<std::ops::Range<usize>>,
    drawer_start: Option<usize>,
}

impl FoldFacts {
    /// Relocate immutable canonical facts after a prepared prefix is attached.
    pub(crate) fn shift(
        &mut self,
        prefix: usize,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        let Self {
            lines,
            bodies,
            items,
            drawers,
            drawer_start: _,
        } = self;
        for offset in lines
            .iter_mut()
            .map(|(offset, _)| offset)
            .chain(bodies.iter_mut().map(|(offset, _)| offset))
        {
            check()?;
            *offset += prefix;
        }
        for item in &mut items.items {
            check()?;
            item.offset += prefix;
            item.end += prefix;
        }
        for range in drawers {
            check()?;
            range.start += prefix;
            range.end += prefix;
        }
        Ok(())
    }

    #[cfg(test)]
    fn push(&mut self, line: OrgLine<'_>) {
        self.push_checked(line, &mut || Ok(())).unwrap();
    }

    pub(crate) fn push_checked(
        &mut self,
        line: OrgLine<'_>,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        check()?;
        let element = line_element(line);
        if element != pere_core::mode::Element::Text {
            self.lines.push((line.offset, element));
        }
        match line.kind {
            LineKind::DrawerBegin | LineKind::GenericDrawerBegin => {
                self.drawer_start = Some(line.offset)
            }
            LineKind::DrawerEnd | LineKind::GenericDrawerEnd => {
                if let Some(start) = self.drawer_start.take() {
                    self.drawers.push(start..line.end);
                }
            }
            LineKind::Heading(_) => self.drawer_start = None,
            _ => {}
        }
        if matches!(line.kind, LineKind::Heading(_)) {
            self.bodies.push((line.offset, [false; 2]));
        } else if let Some((_, body)) = self.bodies.last_mut() {
            body[0] |= line_shows_text(line, false);
            body[1] |= line_shows_text(line, true);
        }
        self.items.push::<true>(line, check)?;
        Ok(())
    }

    #[cfg(test)]
    fn finish(&mut self) {
        self.finish_checked(&mut || Ok(())).unwrap();
    }

    pub(crate) fn finish_checked(
        &mut self,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        self.items.finish(check)
    }

    /// Reconcile scanner body segments after the canonical provider selects
    /// published headings. A rejected heading line is nonblank body text in
    /// its containing entry, rather than a new body boundary.
    pub(crate) fn finalize_bodies(
        &mut self,
        headings: impl Iterator<Item = usize>,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        let mut segments = std::mem::take(&mut self.bodies).into_iter().peekable();
        let mut headings = headings.peekable();
        self.bodies.reserve(headings.size_hint().0);
        while let Some(heading) = headings.next() {
            check()?;
            while segments.peek().is_some_and(|(offset, _)| *offset < heading) {
                check()?;
                segments.next();
            }
            let end = headings.peek().copied().unwrap_or(usize::MAX);
            let mut visible = [false; 2];
            while segments.peek().is_some_and(|(offset, _)| *offset < end) {
                check()?;
                let (offset, body) = segments.next().expect("peeked body segment");
                visible[0] |= body[0] || offset != heading;
                visible[1] |= body[1] || offset != heading;
            }
            self.bodies.push((heading, visible));
        }
        Ok(())
    }

    pub(crate) fn element(&self, line: usize) -> pere_core::mode::Element {
        self.lines
            .binary_search_by_key(&line, |(offset, _)| *offset)
            .ok()
            .map_or(pere_core::mode::Element::Text, |index| self.lines[index].1)
    }

    pub(crate) fn body(&self, heading: usize, show_drawers: bool) -> bool {
        self.bodies
            .binary_search_by_key(&heading, |(offset, _)| *offset)
            .ok()
            .is_some_and(|index| self.bodies[index].1[usize::from(show_drawers)])
    }

    pub(crate) fn items(&self, line: usize) -> &[ListItem] {
        let Ok(index) = self
            .items
            .items
            .binary_search_by_key(&line, |item| item.offset)
        else {
            return &[];
        };
        &self.items.items[index..self.items.descendants[index]]
    }
}

/// The shared generic drawer opener predicate; closure is established by
/// the scanner's buffered forward events before publishing a drawer.
fn drawer_name(line: &str) -> bool {
    let name = line.trim();
    name.len() > 2
        && name.starts_with(':')
        && name.ends_with(':')
        && name[1..name.len() - 1]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        && !trimmed_is(line, ":end:")
}

/// One survey question: a plain list item with a checkbox, as survey mode
/// answers it. Byte ranges address the whole source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SurveyQuestion {
    /// The first byte of the item's bullet line.
    pub(crate) start: usize,
    /// The end of the item's own text, before its sub-items, blank lines and
    /// trailing spaces: where an answer marker goes.
    pub(crate) own_end: usize,
    /// The checkbox, `[ ]`, `[X]`, `[x]` or `[-]`.
    pub(crate) checkbox: std::ops::Range<usize>,
    /// Whether the checkbox is ticked (`[X]` or `[x]`).
    pub(crate) checked: bool,
    /// The answer marker at the end of the item's own text, from the space
    /// before its arrow to `own_end` (` → yes`).
    pub(crate) answer: Option<std::ops::Range<usize>>,
    /// The first byte of the heading whose section holds the item.
    pub(crate) heading: Option<usize>,
}

/// A statistics cookie, `[n/m]` or `[n%]`, on a heading line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SurveyCookie {
    /// The first byte of the heading line.
    pub(crate) heading: usize,
    /// The cookie, brackets included.
    pub(crate) range: std::ops::Range<usize>,
    pub(crate) percent: bool,
}

/// The survey questions and heading cookies of Org text, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SurveyFacts {
    pub(crate) questions: Vec<SurveyQuestion>,
    pub(crate) cookies: Vec<SurveyCookie>,
}

/// The arrow that starts every answer marker.
pub(crate) const SURVEY_ARROW: &str = " → ";

/// The keyword that opens a file in survey mode: `#+pere_survey: t`.
const SURVEY_KEYWORD: &str = "#+pere_survey:";

/// Whether the text before the first heading has `#+pere_survey: t`.
pub(crate) fn survey_keyword(source: &str) -> bool {
    for line in structure(source) {
        match line.kind {
            LineKind::Heading(_) => return false,
            LineKind::Text => {
                let text = line.text.trim();
                if let Some(prefix) = text.get(..SURVEY_KEYWORD.len())
                    && prefix.eq_ignore_ascii_case(SURVEY_KEYWORD)
                {
                    return text[SURVEY_KEYWORD.len()..].trim() == "t";
                }
            }
            _ => {}
        }
    }
    false
}

/// Every plain list item with a checkbox in `source`, at any depth, and the
/// `[n/m]` or `[n%]` cookie of each heading line, by Org's list rules
/// ([`ListItemArena`]).
pub(crate) fn survey_facts(source: &str) -> SurveyFacts {
    let mut facts = SurveyFacts::default();
    let mut arena = ListItemArena::default();
    let mut heading = None;
    for line in structure(source) {
        match line.kind {
            LineKind::Heading(_) => {
                heading = Some(line.offset);
                if let Some(range) = statistics_cookie(line.text) {
                    facts.cookies.push(SurveyCookie {
                        heading: line.offset,
                        percent: line.text[range.clone()].ends_with("%]"),
                        range: line.offset + range.start..line.offset + range.end,
                    });
                }
            }
            LineKind::Text => {
                let Some(indent) = list_item_indent(line.text) else {
                    continue;
                };
                let Some(checkbox) = item_checkbox(&line.text[indent..]) else {
                    continue;
                };
                let items = arena.scan(source, line.offset);
                let Some(item) = items.first() else {
                    continue;
                };
                let own_limit = items
                    .get(1)
                    .filter(|sub| sub.depth == 2)
                    .map_or(item.end, |sub| sub.offset);
                let own_end = line.offset + source[line.offset..own_limit].trim_end().len();
                let last_line = source[..own_end].rfind('\n').map_or_default(|at| at + 1);
                let checkbox =
                    line.offset + indent + checkbox.start..line.offset + indent + checkbox.end;
                facts.questions.push(SurveyQuestion {
                    start: line.offset,
                    own_end,
                    checked: matches!(&source[checkbox.clone()], "[X]" | "[x]"),
                    answer: answer_marker(&source[last_line.max(checkbox.end)..own_end])
                        .map(|at| last_line.max(checkbox.end) + at..own_end),
                    checkbox,
                    heading,
                });
            }
            _ => {}
        }
    }
    facts
}

/// The checkbox right after a list item's bullet and its space, as a range
/// of `item` (the line from its bullet).
fn item_checkbox(item: &str) -> Option<std::ops::Range<usize>> {
    let bullet = item.find(' ')? + 1;
    let rest = &item[bullet..];
    let boxed = ["[ ]", "[X]", "[x]", "[-]"]
        .iter()
        .any(|checkbox| rest.starts_with(checkbox));
    let after = rest.as_bytes().get(3);
    (boxed && matches!(after, None | Some(b' ' | b'\t'))).then_some(bullet..bullet + 3)
}

/// Where an answer marker starts in an item's last own line: the first
/// arrow followed by `yes`, `no` or `other:` up to the line's end.
fn answer_marker(line: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(found) = line[from..].find(SURVEY_ARROW) {
        let at = from + found;
        let rest = &line[at + SURVEY_ARROW.len()..];
        if rest == "yes" || rest == "no" || rest.starts_with("other:") {
            return Some(at);
        }
        from = at + SURVEY_ARROW.len();
    }
    None
}

/// A heading's text as a link names it, as Emacs's
/// `org-link--normalize-string` makes it: statistics cookies (`[1/3]`,
/// `[50%]`) removed, runs of spaces, tabs and control characters made one
/// space, trimmed. Storing a heading link and following a `*Heading` link
/// both compare headings this way.
pub(crate) fn normalize_heading(title: &str) -> String {
    let mut spaced = String::with_capacity(title.len());
    let mut rest = title;
    while let Some(cookie) = statistics_cookie(rest) {
        spaced.push_str(&rest[..cookie.start]);
        spaced.push(' ');
        rest = &rest[cookie.end..];
    }
    spaced.push_str(rest);
    spaced
        .split(|ch: char| ch == ' ' || ch == '\t' || ch.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The first `[n/m]` or `[n%]` statistics cookie of a heading line, digits
/// optional, as Org writes an empty one (`[/]`, `[%]`).
fn statistics_cookie(line: &str) -> Option<std::ops::Range<usize>> {
    let bytes = line.as_bytes();
    let mut from = 0;
    while let Some(found) = line[from..].find('[') {
        let start = from + found;
        let mut at = start + 1;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        match bytes.get(at) {
            Some(b'%') if bytes.get(at + 1) == Some(&b']') => return Some(start..at + 2),
            Some(b'/') => {
                at += 1;
                while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                    at += 1;
                }
                if bytes.get(at) == Some(&b']') {
                    return Some(start..at + 1);
                }
            }
            _ => {}
        }
        from = start + 1;
    }
    None
}

/// Whether the entry of a heading shows any text below its heading line:
/// `entry` runs from the heading line to the next heading. Metadata such as
/// keyword lines (`#+caption:`) and drawers only show when `show_drawers`,
/// matching the renderer. Blank lines never count as entry text.
#[cfg(test)]
pub(crate) fn entry_shows_text(entry: &str, show_drawers: bool) -> bool {
    structure(entry)
        .skip(1)
        .any(|line| line_shows_text(line, show_drawers))
}

fn line_shows_text(line: OrgLine<'_>, show_drawers: bool) -> bool {
    match line.kind {
        LineKind::DrawerBegin
        | LineKind::Property { .. }
        | LineKind::DrawerEnd
        | LineKind::GenericDrawerBegin
        | LineKind::GenericDrawerLine
        | LineKind::GenericDrawerEnd => show_drawers,
        LineKind::Text => {
            let text = line.text.trim();
            !text.is_empty()
                && (show_drawers
                    || !text.strip_prefix("#+").is_some_and(|rest| {
                        rest.split_once(':')
                            .is_some_and(|(key, _)| !key.contains(char::is_whitespace))
                    })
                    || starts_ascii_ci(text, "#+results:"))
        }
        _ => true,
    }
}

fn line_element(line: OrgLine<'_>) -> pere_core::mode::Element {
    use pere_core::mode::Element;
    match line.kind {
        LineKind::Heading(_) => Element::Heading,
        LineKind::BlockBegin { .. } => Element::Block,
        LineKind::DrawerBegin | LineKind::GenericDrawerBegin => Element::Drawer,
        LineKind::Text if list_item_indent(line.text).is_some() => Element::Item,
        _ => Element::Text,
    }
}

/// The element at the line starting at byte `line` of `section`, text
/// from a heading line (or the start of the buffer) to the next heading,
/// by the scanner's rules: a heading line, a closed block's `#+begin_`
/// line, a drawer's opening line, a plain list item's first line, or text.
/// See [`crate::document::mode::Elements`].
#[cfg(test)]
pub(crate) fn element_at(section: &str, line: usize) -> pere_core::mode::Element {
    structure(section)
        .find(|scanned| scanned.offset >= line)
        .filter(|found| found.offset == line)
        .map_or(pere_core::mode::Element::Text, line_element)
}

/// What `fold` hides on the element whose first line starts at byte `line`
/// of `text`: for [`Fold::Block`] the lines after a closed block's
/// `#+begin_` line to its `#+end_` line, for [`Fold::Drawer`] the lines
/// after a drawer's `:NAME:` line to its `:END:` line, both end lines
/// included, as Org folds them; for an outline fold on a plain list item
/// the rest of the item ([`ListItem::hidden`]). `None` when the line starts
/// no such element (a heading's fold, which the parse hides) or it has
/// nothing to hide. The renderer hides these ranges, and search reveals a
/// match inside one by opening the element.
pub(crate) fn fold_hides(text: &str, line: usize, fold: Fold) -> Option<std::ops::Range<usize>> {
    let rest = text.get(line..)?;
    if line > 0 && !text[..line].ends_with('\n') {
        return None;
    }
    let line_end = |offset: usize| {
        text[offset..]
            .find('\n')
            .map_or(text.len(), |newline| offset + newline + 1)
    };
    let hidden = match fold {
        Fold::Block | Fold::Drawer => {
            let mut scanned = structure(rest);
            let first = scanned.next()?;
            let opens = matches!(
                (fold, first.kind),
                (Fold::Block, LineKind::BlockBegin { .. })
                    | (
                        Fold::Drawer,
                        LineKind::DrawerBegin | LineKind::GenericDrawerBegin
                    )
            );
            if !opens {
                return None;
            }
            // The scanner reads a property drawer's lines itself; any other
            // drawer ends at its first `:END:` line. A heading ends both.
            let end = scanned
                .take_while(|next| !matches!(next.kind, LineKind::Heading(_)))
                .find(|next| match (fold, next.kind) {
                    (Fold::Block, LineKind::BlockEnd { .. }) => true,
                    (Fold::Drawer, LineKind::DrawerEnd | LineKind::GenericDrawerEnd) => true,
                    (Fold::Drawer, LineKind::Text) => trimmed_is(next.text, ":end:"),
                    _ => false,
                })?;
            line_end(line)..line_end(line + end.offset)
        }
        // Fold offsets already identify canonical item starts. The same
        // reducer supplies extents without rescanning the section prefix.
        _ => ListItemArena::default()
            .scan(text, line)
            .first()?
            .hidden(text),
    };
    (!hidden.is_empty()).then_some(hidden)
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
pub(crate) mod tests;
