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
//!   it; elsewhere under a heading the line is plain text. A drawer before
//!   the first heading holds the file's own properties.

use crate::folds::{DepthText, Fold, Folds};
use crate::render::{starts_ascii_ci, TodoKeywords};
use std::borrow::Cow;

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
                if let Some((_, level, end)) = &mut selected {
                    if end.is_none() && heading.level <= *level {
                        *end = Some(line.offset);
                    }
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
    if bytes.get(at) == Some(&b'[') && bytes.get(at + 1) == Some(&b'#') {
        if let Some(ch) = line[at + 2..].chars().next() {
            if bytes.get(at + 2 + ch.len_utf8()) == Some(&b']') {
                priority_range = Some(at..at + 3 + ch.len_utf8());
                at = skip_heading_space::<CHECKED>(bytes, at + 3 + ch.len_utf8(), check)?;
            }
        }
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
            let start = tags.as_ptr() as usize - line.as_ptr() as usize;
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
        let offset = self.offset;
        self.offset += raw.len();
        self.number += 1;
        let text = raw.trim_end_matches(['\r', '\n']);
        // Only lines that start with `*`, `#` or `:` (after blanks) can
        // change state, so most lines stop at this byte check.
        let lead = text.trim_start().as_bytes().first().copied();
        let after_heading = std::mem::take(&mut self.after_heading);
        let drawer_allowed = std::mem::replace(&mut self.drawer_allowed, !self.seen_heading);
        let kind = if let Some(level) = heading_level(text) {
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

/// How a buffer first shows: its folds and whether drawers are open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StartupVisibility {
    pub(crate) folds: Folds,
    pub(crate) show_drawers: bool,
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

/// The indent of a plain list item's first line (`- `, `+ `, an indented
/// `* `, `1.` or `1)` then a space), or `None` for any other line.
pub(crate) fn list_item_indent(line: &str) -> Option<usize> {
    let indent = line
        .bytes()
        .take_while(|byte| *byte == b' ' || *byte == b'\t')
        .count();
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

/// A plain list item as `org-cycle` folds it, found by [`list_items`].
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
pub(crate) fn list_items(text: &str, line: usize) -> Vec<ListItem> {
    let mut arena = ListItemArena::default();
    arena.scan(text, line);
    arena.items
}

/// Reusable list extent scan storage; semantics are shared with `list_items`.
#[derive(Default)]
pub(crate) struct ListItemArena {
    items: Vec<ListItem>,
    open: Vec<(usize, usize)>,
}

impl ListItemArena {
    pub(crate) fn scan(&mut self, text: &str, line: usize) -> &[ListItem] {
        self.items.clear();
        self.open.clear();
        let Some(rest) = text.get(line..) else {
            return &self.items;
        };
        if line > 0 && !text[..line].ends_with('\n') {
            return &self.items;
        }
        let items = &mut self.items;
        // The open items: index into `items` and bullet indent, innermost last.
        let open = &mut self.open;
        // The end of the last line with text, which ends every item it closes.
        let mut last_text_end = line;
        let mut blank_run = 0;
        for scanned in structure(rest) {
            let offset = line + scanned.offset;
            let line_end = text[offset..]
                .find('\n')
                .map_or(text.len(), |newline| offset + newline + 1);
            let in_block = matches!(
                scanned.kind,
                LineKind::BlockLine { .. } | LineKind::BlockEnd { .. }
            );
            if matches!(scanned.kind, LineKind::Heading(_)) {
                break;
            }
            if scanned.text.trim().is_empty() && !in_block {
                blank_run += 1;
                if blank_run >= 2 {
                    break;
                }
                continue;
            }
            blank_run = 0;
            if !in_block {
                let indent = scanned
                    .text
                    .bytes()
                    .take_while(|byte| *byte == b' ' || *byte == b'\t')
                    .count();
                while open.last().is_some_and(|(_, bullet)| *bullet >= indent) {
                    let (index, _) = open.pop().unwrap();
                    items[index].end = last_text_end;
                }
                let item = (scanned.kind == LineKind::Text)
                    .then(|| list_item_indent(scanned.text))
                    .flatten();
                match (item, open.last()) {
                    (Some(bullet), _) if items.is_empty() || !open.is_empty() => {
                        items.push(ListItem {
                            offset,
                            depth: open.len() + 1,
                            end: line_end,
                            body: false,
                        });
                        open.push((items.len() - 1, bullet));
                    }
                    (None, Some((index, _))) => items[*index].body = true,
                    _ => break,
                }
            } else if let Some((index, _)) = open.last() {
                items[*index].body = true;
            }
            last_text_end = line_end;
        }
        for (index, _) in open.drain(..) {
            items[index].end = last_text_end;
        }
        &self.items
    }
}

/// Whether `line` opens a drawer other than the property drawer: a
/// `:NAME:` line (letters, digits, `-` and `_`) whose `:END:` line comes
/// later in `rest`, the section after it, as Org's drawer rule reads it.
fn opens_drawer(line: &str, rest: &str) -> bool {
    let name = line.trim();
    name.len() > 2
        && name.starts_with(':')
        && name.ends_with(':')
        && name[1..name.len() - 1]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        && !trimmed_is(line, ":end:")
        && rest.lines().any(|line| trimmed_is(line, ":end:"))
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

/// Whether the text before the first heading has `#+ov_survey: t`.
pub(crate) fn survey_keyword(source: &str) -> bool {
    for line in structure(source) {
        match line.kind {
            LineKind::Heading(_) => return false,
            LineKind::Text => {
                let text = line.text.trim();
                if let Some(prefix) = text.get(..12) {
                    if prefix.eq_ignore_ascii_case("#+ov_survey:") {
                        return text[12..].trim() == "t";
                    }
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
                let last_line = source[..own_end].rfind('\n').map_or(0, |at| at + 1);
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
pub(crate) fn entry_shows_text(entry: &str, show_drawers: bool) -> bool {
    let mut in_drawer = false;
    for line in structure(entry).skip(1) {
        let text = line.text.trim();
        let rest = &entry[(line.offset + line.text.len()).min(entry.len())..];
        let hidden = match line.kind {
            LineKind::DrawerBegin | LineKind::Property { .. } | LineKind::DrawerEnd => {
                !show_drawers
            }
            LineKind::Text if in_drawer => {
                in_drawer = !trimmed_is(text, ":end:");
                true
            }
            LineKind::Text if !show_drawers && opens_drawer(text, rest) => {
                in_drawer = true;
                true
            }
            LineKind::Text => {
                text.is_empty()
                    || !show_drawers
                        && text.starts_with("#+")
                        && text[2..]
                            .split_once(':')
                            .is_some_and(|(key, _)| !key.contains(char::is_whitespace))
                        && !starts_ascii_ci(text, "#+results:")
            }
            _ => false,
        };
        if !hidden {
            return true;
        }
    }
    false
}

/// The element at the line starting at byte `line` of `section`, text
/// from a heading line (or the start of the buffer) to the next heading,
/// by the scanner's rules: a heading line, a closed block's `#+begin_`
/// line, a drawer's opening line, a plain list item's first line, or text.
/// See [`crate::mode::Elements`].
pub(crate) fn element_at(section: &str, line: usize) -> crate::mode::Element {
    use crate::mode::Element;
    let Some(found) = structure(section).find(|scanned| scanned.offset >= line) else {
        return Element::Text;
    };
    if found.offset != line {
        return Element::Text;
    }
    let rest = &section[(found.offset + found.text.len()).min(section.len())..];
    match found.kind {
        LineKind::Heading(_) => Element::Heading,
        LineKind::BlockBegin { .. } => Element::Block,
        LineKind::DrawerBegin => Element::Drawer,
        LineKind::Text if opens_drawer(found.text, rest) => Element::Drawer,
        LineKind::Text if list_item_indent(found.text).is_some() => Element::Item,
        _ => Element::Text,
    }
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
            let opens = match (fold, first.kind) {
                (Fold::Block, LineKind::BlockBegin { .. }) => true,
                (Fold::Drawer, LineKind::DrawerBegin) => true,
                (Fold::Drawer, LineKind::Text) => {
                    opens_drawer(first.text, &rest[first.text.len().min(rest.len())..])
                }
                _ => false,
            };
            if !opens {
                return None;
            }
            // The scanner reads a property drawer's lines itself; any other
            // drawer ends at its first `:END:` line. A heading ends both.
            let end = scanned
                .take_while(|next| !matches!(next.kind, LineKind::Heading(_)))
                .find(|next| match (fold, next.kind) {
                    (Fold::Block, LineKind::BlockEnd { .. }) => true,
                    (Fold::Drawer, LineKind::DrawerEnd) => true,
                    (Fold::Drawer, LineKind::Text) => trimmed_is(next.text, ":end:"),
                    _ => false,
                })?;
            line_end(line)..line_end(line + end.offset)
        }
        _ => list_items(text, line).first()?.hidden(text),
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
mod tests {
    use super::{
        element_at, entry_shows_text, fold_hides, heading_main_part, id_source_section,
        is_comment_title, lines, list_items, startup_visibility, Heading, LineKind, ListItem,
    };
    use crate::folds::Fold;
    use crate::mode::Element;

    fn kinds(source: &str) -> Vec<LineKind<'_>> {
        lines(source).map(|line| line.kind).collect()
    }

    #[test]
    fn comment_title_marker_is_exact_and_case_sensitive() {
        for title in ["COMMENT", "COMMENT label", "COMMENT  spaced label"] {
            assert!(is_comment_title(title), "{title}");
        }
        for title in [
            "",
            "COMMENTARY",
            "comment",
            "Comment label",
            "COMMENT\tlabel",
        ] {
            assert!(!is_comment_title(title), "{title}");
        }
    }

    #[test]
    fn property_sections_preserve_file_nodes_and_unicode_subtree_boundaries() {
        let source = ":PROPERTIES:\n:id: file-node\n:END:\n* Café\n:PROPERTIES:\n:CUSTOM_ID: café\n:END:\nBody.\n** Child\nText.\n* After\n";
        assert_eq!(
            id_source_section(source, "file-node").unwrap(),
            Some(source)
        );
        assert_eq!(
            super::property_source_section(source, "custom_id", "café").unwrap(),
            Some("* Café\n:PROPERTIES:\n:CUSTOM_ID: café\n:END:\nBody.\n** Child\nText.\n")
        );
        let duplicate = format!("{source}:PROPERTIES:\n:ID: file-node\n:END:\n");
        assert_eq!(
            super::org_id_in_file(&duplicate, "file-node")
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn fast_id_lookup_uses_properties_and_rejects_duplicate_ids() {
        let source = "* Literal\n#+begin_src org\n:PROPERTIES:\n:ID: org:wanted\n:END:\n#+end_src  \n* Real\n:PROPERTIES:\n:ID: org:wanted\n:END:  \nBody.\n* Later\nOther.\n";
        let section = id_source_section(source, "org:wanted").unwrap().unwrap();
        assert_eq!(
            section,
            "* Real\n:PROPERTIES:\n:ID: org:wanted\n:END:  \nBody.\n"
        );
        assert!(id_source_section(source, "org:missing").unwrap().is_none());
        let duplicate = format!("{source}* Duplicate\n:PROPERTIES:\n:ID: org:wanted\n:END:\n");
        assert!(id_source_section(&duplicate, "org:wanted")
            .unwrap_err()
            .to_string()
            .contains("more than once"));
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

    /// Each heading's title and fold, in document order, and whether
    /// drawers start open.
    fn startup(source: &str) -> (Vec<(&str, Option<Fold>)>, bool) {
        let visibility = startup_visibility(source);
        let headings = lines(source)
            .filter_map(|line| match line.kind {
                LineKind::Heading(heading) => {
                    Some((heading.title, visibility.folds.get(line.offset)))
                }
                _ => None,
            })
            .collect();
        (headings, visibility.show_drawers)
    }

    const LEVELS: &str = "* A\n** B\n*** C\n**** D\n***** E\n****** F\n* G\n";

    #[test]
    fn startup_keyword_sets_the_files_folds() {
        const S: Option<Fold> = Some(Fold::Subtree);
        const B: Option<Fold> = Some(Fold::Body);
        let titles = ["A", "B", "C", "D", "E", "F", "G"];
        let case = |keyword: &str, folds: [Option<Fold>; 7], drawers: bool| {
            let source = format!("#+STARTUP: {keyword}\n{LEVELS}");
            let expected: Vec<_> = titles.into_iter().zip(folds).collect();
            assert_eq!(startup(&source), (expected, drawers), "{keyword}");
        };
        case("overview", [S, S, S, S, S, S, S], false);
        case("fold", [S, S, S, S, S, S, S], false);
        case("content", [B, B, B, B, B, B, B], false);
        case("show2levels", [B, S, S, S, S, S, B], false);
        case("show3levels", [B, B, S, S, S, S, B], false);
        case("show4levels", [B, B, B, S, S, S, B], false);
        case("SHOW5LEVELS", [B, B, B, B, S, S, B], false);
        case("showall", [None; 7], false);
        case("nofold", [None; 7], false);
        case("showeverything", [None; 7], true);
        // The last visibility word wins; other words are ignored.
        case("overview indent content", [B; 7], false);
        case("showeverything overview", [S; 7], false);
        // No word, or a keyword after the first heading: nothing folded.
        assert_eq!(startup(LEVELS).0, titles.map(|title| (title, None)));
        assert_eq!(startup("* A\n#+STARTUP: overview\n").0, [("A", None)]);
    }

    #[test]
    fn visibility_property_sets_a_headings_folds() {
        let drawer = |value: &str| format!(":PROPERTIES:\n:VISIBILITY: {value}\n:END:\n");
        let source = format!(
            "* Folded\n{}body\n** F1\n* Children\n{}body\n** C1\n*** C2\n\
             * Content\n{}body\n** N1\n*** N2\n* All\n{}** A1\n*** A2\n* Plain\n",
            drawer("folded"),
            drawer("children"),
            drawer("content"),
            drawer("all"),
        );
        const S: Option<Fold> = Some(Fold::Subtree);
        const B: Option<Fold> = Some(Fold::Body);
        let expected = |plain: Option<Fold>, below_all: Option<Fold>| {
            vec![
                ("Folded", S),
                ("F1", plain),
                ("Children", None),
                ("C1", S),
                ("C2", S),
                ("Content", B),
                ("N1", B),
                ("N2", B),
                ("All", None),
                ("A1", below_all),
                ("A2", below_all),
                ("Plain", plain),
            ]
        };
        assert_eq!(startup(&source), (expected(None, None), false));
        // Properties apply over the file's word, except `showeverything`.
        assert_eq!(
            startup(&format!("#+STARTUP: overview\n{source}")),
            (expected(S, None), false)
        );
        let everything = format!("#+STARTUP: showeverything\n{source}");
        let (headings, drawers) = startup(&everything);
        assert!(drawers);
        assert!(headings.iter().all(|(_, fold)| fold.is_none()));
        // A nested property applies after its parent's.
        let nested = format!("* P\n{}** Q\n{}*** R\n", drawer("folded"), drawer("all"));
        assert_eq!(
            startup(&format!("#+STARTUP: content\n{nested}")).0,
            [("P", S), ("Q", None), ("R", None)]
        );
    }

    #[test]
    fn a_property_drawer_must_follow_its_heading() {
        // Directly after the heading, or after its planning line.
        let source = "* A\nSCHEDULED: <2026-09-29>\n:PROPERTIES:\n:VISIBILITY: folded\n:END:\n\
                      * B\nbody first\n:PROPERTIES:\n:VISIBILITY: folded\n:END:\n\
                      * C\n\n:PROPERTIES:\n:VISIBILITY: folded\n:END:\n";
        assert_eq!(
            startup(source).0,
            [("A", Some(Fold::Subtree)), ("B", None), ("C", None)]
        );
        let kinds: Vec<_> = lines(source).map(|line| line.kind).collect();
        assert_eq!(kinds[2], LineKind::DrawerBegin);
        assert_eq!(kinds[7], LineKind::Text);
        assert_eq!(kinds[8], LineKind::Text);
        // Before the first heading, the file's drawer may follow keywords.
        let file = "#+title: T\n:PROPERTIES:\n:ID: x\n:END:\n* A\n";
        assert_eq!(
            lines(file).nth(2).map(|line| line.kind),
            Some(LineKind::Property {
                key: "ID",
                value: "x"
            })
        );
    }

    #[test]
    fn heading_text_drops_cookies_and_extra_spaces_only() {
        assert_eq!(
            super::normalize_heading("  A [1/2]\tb [%] [33%] c[] "),
            "A b c[]"
        );
        assert_eq!(super::normalize_heading("x [1/ y"), "x [1/ y");
        assert_eq!(super::normalize_heading("[/]"), "");
        assert_eq!(super::normalize_heading("a\u{1b}b"), "a b");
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

    #[test]
    fn element_at_names_the_element_of_each_line() {
        let section = "* Top\n:PROPERTIES:\n:ID: x\n:END:\ntext\n- item\n  more\n  - sub\n\
                       #+begin_src sh\necho\n#+end_src\n:LOGBOOK:\n- note\n:END:\n\
                       | a | b |\n#+begin_unclosed\n";
        let at = |needle: &str| {
            let line = section.find(needle).unwrap();
            element_at(section, line)
        };
        assert_eq!(at("* Top"), Element::Heading);
        assert_eq!(at(":PROPERTIES:"), Element::Drawer);
        assert_eq!(at(":ID:"), Element::Text);
        assert_eq!(at("text"), Element::Text);
        assert_eq!(at("- item"), Element::Item);
        assert_eq!(at("  more"), Element::Text);
        assert_eq!(at("  - sub"), Element::Item);
        // A block is its `#+begin_` line; `org-cycle` folds it there.
        assert_eq!(at("#+begin_src"), Element::Block);
        for line in ["echo", "#+end_src"] {
            assert_eq!(at(line), Element::Text, "{line}");
        }
        assert_eq!(at(":LOGBOOK:"), Element::Drawer);
        // A table is text: its fields are read-only here.
        assert_eq!(at("| a"), Element::Text);
        // A block with no end is text.
        assert_eq!(at("#+begin_unclosed"), Element::Text);
    }

    #[test]
    fn fold_hides_the_rest_of_a_block_drawer_or_item() {
        let text = "* Top\n:PROPERTIES:\n:ID: x\n:END:\n- item\n  more\n\
                    #+begin_src sh\n:END:\necho\n#+end_src\nafter\n\
                    :LOGBOOK:\n#+begin_example\n#+end_example\n- note\n:END:\n\
                    :OPEN:\n* Next\n:END:\n";
        let at = |needle: &str| text.find(needle).unwrap();
        let through = |needle: &str| at(needle) + needle.len() + 1;
        let hides = |needle: &str, fold| fold_hides(text, at(needle), fold);
        assert_eq!(
            hides(":PROPERTIES:", Fold::Drawer),
            Some(at(":ID:")..at("- item"))
        );
        // A block hides through its end line; an `:END:` inside it is text.
        assert_eq!(
            hides("#+begin_src", Fold::Block),
            Some(at(":END:\necho")..through("#+end_src"))
        );
        // A drawer ends at its own `:END:`, past a block's end line.
        assert_eq!(
            hides(":LOGBOOK:", Fold::Drawer),
            Some(at("#+begin_example")..at(":OPEN:"))
        );
        assert_eq!(
            hides("- item", Fold::Subtree),
            Some(at("  more")..at("#+begin_src"))
        );
        // A drawer whose `:END:` is past the next heading does not close,
        // a fold of the wrong kind hides nothing, and neither does a
        // heading's fold, which the parse hides.
        assert_eq!(hides(":OPEN:", Fold::Drawer), None);
        assert_eq!(hides("#+begin_src", Fold::Drawer), None);
        assert_eq!(hides(":LOGBOOK:", Fold::Block), None);
        assert_eq!(hides("* Top", Fold::Subtree), None);
        // Not at a line start.
        assert_eq!(fold_hides(text, at(":PROPERTIES:") + 1, Fold::Drawer), None);
    }

    #[test]
    fn list_items_follow_orgs_list_rules() {
        let text = "- a\n  a text\n  - b\n    #+begin_src sh\necho\n    #+end_src\n\n\
                    \x20 - c\n\n  after c\n- d\n";
        let at = |needle: &str| text.find(needle).unwrap();
        let items = list_items(text, 0);
        let offsets: Vec<(usize, usize, bool)> = items
            .iter()
            .map(|item| (item.offset, item.depth, item.body))
            .collect();
        // `- a` has text of its own before and after its sub-items; `- b`
        // holds a block whose lines sit at column 0; `- c` is one line.
        assert_eq!(
            offsets,
            [
                (0, 1, true),
                (at("  - b"), 2, true),
                (at("  - c"), 2, false)
            ]
        );
        // Each ends before the blank lines after it; `- a` at `- d`.
        let end_of = |needle: &str| at(needle) + needle.len() + 1;
        assert_eq!(items[0].end, end_of("  after c"));
        assert_eq!(items[1].end, end_of("    #+end_src"));
        assert_eq!(items[2].end, end_of("  - c"));
        assert_eq!(items[0].hidden(text), at("  a text")..end_of("  after c"));
        assert!(items[2].hidden(text).is_empty());
        // A heading or two blank lines end the list.
        let ends = |text: &str| list_items(text, 0)[0].end;
        assert_eq!(ends("- a\n  more\n* H\n  more\n"), 11);
        assert_eq!(ends("- a\n\n\n  more\n"), 4);
        // Not an item: a paragraph, a heading, the middle of a line.
        assert_eq!(list_items("text\n- a\n", 0), Vec::<ListItem>::new());
        assert!(list_items("* H\n", 0).is_empty());
        assert!(list_items("- a\n", 1).is_empty());
        assert!(list_items("- a\n", 9).is_empty());
    }

    #[test]
    fn entry_shows_text_skips_blank_lines_keywords_and_hidden_drawers() {
        let drawer = "* A\n:PROPERTIES:\n:ID: x\n:END:\n\n";
        assert!(!entry_shows_text(drawer, false));
        assert!(entry_shows_text(drawer, true));
        let logbook = "* A\n:LOGBOOK:\n- note\n:END:\n#+caption: c\n";
        assert!(!entry_shows_text(logbook, false));
        assert!(entry_shows_text(logbook, true));
        assert!(entry_shows_text("* A\n:PROPERTIES:\n:END:\nbody\n", false));
        assert!(entry_shows_text("* A\n#+results:\n: 1\n", false));
        assert!(!entry_shows_text("* A\n#+caption: metadata\n", false));
        assert!(entry_shows_text("* A\n#+caption: metadata\n", true));
        assert!(!entry_shows_text("* A\n", false));
        assert!(!entry_shows_text("* A", false));
    }

    #[test]
    fn heading_main_part_splits_at_the_first_top_level_separator() {
        fn main(title: &str) -> Option<&str> {
            heading_main_part(title, |_| false, &mut || Ok(()))
                .unwrap()
                .map(|len| &title[..len])
        }
        for (title, expected) in [
            ("Alpha :: beta gamma", Some("Alpha")),
            ("Alpha   ::  beta", Some("Alpha")),
            ("Alpha\t::\tbeta", Some("Alpha")),
            ("Alpha ::", Some("Alpha")),
            ("A :: b :: c", Some("A")),
            ("main part :: sub [[file:x::y][link]]", Some("main part")),
            // No separator: `::` needs space or a title edge on both sides.
            ("Rust std::fs notes", None),
            ("Alpha ::beta", None),
            ("Alpha:: beta", None),
            ("Plain", None),
            ("", None),
            // An empty main part keeps the whole title.
            (":: notes", None),
            ("   :: notes", None),
            // Links and verbatim or code spans do not split.
            ("[[file:x :: y]] rest", None),
            (
                "[[file:x :: y][x :: y]] :: tail",
                Some("[[file:x :: y][x :: y]]"),
            ),
            ("=a :: b= after", None),
            ("~a :: b~ :: tail", Some("~a :: b~")),
            ("x =a :: b= :: tail", Some("x =a :: b=")),
            // An unclosed span is plain text.
            ("=open :: tail", Some("=open")),
            ("[[open :: tail", Some("[[open")),
            ("é :: ü", Some("é")),
        ] {
            assert_eq!(main(title), expected, "{title:?}");
        }
        // A separator inside a span the caller reports as literal stays.
        let title = "a :: b :: c";
        let literal = |range: std::ops::Range<usize>| range.start == 2;
        assert_eq!(
            heading_main_part(title, literal, &mut || Ok(())).unwrap(),
            Some("a :: b".len())
        );
    }
}
