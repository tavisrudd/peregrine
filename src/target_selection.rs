//! Immutable target queries over document text and mode-produced outlines.
//! Window adapters retain point, folds and scope application; ranges here never
//! manufacture physical source authority.
use crate::document::{OutlineDocument, PreparedRevision};
use crate::folds::Folds;
use crate::mode::MajorMode;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::org_scan::{id_source_section, property_source_section};
use crate::paths::display_home_path;
use crate::render::plain_title_text;
use crate::search_pattern::Orderless;
use crate::source_outline::{self, Symbol};
use regex::Regex;
use std::{io, ops::Range, path::Path};

#[derive(Clone, Copy)]
enum HeadingDepth {
    Exact(usize),
    Greater(usize),
    Less(usize),
}

impl HeadingDepth {
    fn accepts(self, level: usize) -> bool {
        match self {
            Self::Exact(depth) => level == depth,
            Self::Greater(depth) => level > depth,
            Self::Less(depth) => level < depth,
        }
    }
}

fn heading_target(query: &str) -> Result<(Option<HeadingDepth>, &str), String> {
    let query = query.trim();
    let (comparison, rest) = if let Some(rest) = query.strip_prefix('>') {
        ('>', rest)
    } else if let Some(rest) = query.strip_prefix('<') {
        ('<', rest)
    } else {
        ('=', query)
    };
    let stars = rest.bytes().take_while(|byte| *byte == b'*').count();
    if stars > 0 && rest[stars..].starts_with(char::is_whitespace) {
        let text = rest[stars..].trim();
        if text.is_empty() {
            return Err("heading depth selector needs text after the stars".to_owned());
        }
        let depth = match comparison {
            '>' => HeadingDepth::Greater(stars),
            '<' => HeadingDepth::Less(stars),
            _ => HeadingDepth::Exact(stars),
        };
        Ok((Some(depth), text))
    } else if query.is_empty() {
        Err("heading target needs text".to_owned())
    } else {
        Ok((None, query))
    }
}

/// One heading grammar and predicate, with caller-owned visibility and path facts.
pub(crate) struct HeadingQuery {
    depth: Option<HeadingDepth>,
    matcher: Orderless,
}
impl HeadingQuery {
    pub(crate) fn new(query: &str) -> Result<Self, String> {
        let (depth, text) = heading_target(query)?;
        Ok(Self {
            depth,
            matcher: Orderless::new(text),
        })
    }
    fn uses_depth(&self) -> bool {
        self.depth.is_some()
    }
    pub(crate) fn matches(
        &self,
        level: usize,
        title: &str,
        keyword: Option<&str>,
        path: &str,
    ) -> bool {
        if !self.depth.is_none_or(|depth| depth.accepts(level)) {
            return false;
        }
        if self.uses_depth() {
            let own = keyword.map_or_else(|| title.to_owned(), |word| format!("{title} {word}"));
            self.matcher.matches(&own)
        } else {
            self.matcher.matches(path)
        }
    }
}

/// A selection names canonical prepared bytes and retains their preparation.
/// It grants no physical coordinate or permission to mutate window state.
pub(crate) struct PreparedSelection {
    revision: PreparedRevision,
    canonical: Range<usize>,
}
impl PreparedSelection {
    pub(crate) fn local_range(&self, document: &OutlineDocument) -> Option<Range<usize>> {
        let scope = document.canonical_range();
        (self.revision == document.revision()
            && self.canonical.start >= scope.start
            && self.canonical.end <= scope.end)
            .then(|| self.canonical.start - scope.start..self.canonical.end - scope.start)
    }
}

pub(crate) fn select_prepared_section(
    document: &OutlineDocument,
    target: &InitialTarget,
) -> io::Result<PreparedSelection> {
    let section = zoom_source_section(document, target)?;
    let start = section.as_ptr() as usize - document.as_ptr() as usize;
    let base = document.canonical_range().start;
    Ok(PreparedSelection {
        revision: document.revision(),
        canonical: base + start..base + start + section.len(),
    })
}

pub(crate) fn select_prepared_id(
    document: &OutlineDocument,
    wanted: &str,
    scope: Range<usize>,
) -> Result<Option<(PreparedSelection, bool)>, String> {
    let end = scope.end;
    document
        .structure()
        .property_section(wanted, false, scope)
        .map(|selected| {
            selected.map(|(mut canonical, heading)| {
                canonical.end = canonical.end.min(end);
                (
                    PreparedSelection {
                        revision: document.revision(),
                        canonical,
                    },
                    heading,
                )
            })
        })
}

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

impl OutlineLevels for Vec<crate::render::HeadingRow> {
    fn entry_count(&self) -> usize {
        self.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self[entry].level
    }
}

impl OutlineLevels for Vec<crate::source_outline::Symbol> {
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
impl OutlineExtents for Vec<crate::source_outline::Symbol> {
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

/// A heading as narrowing selects it.
struct RawHeading {
    offset: usize,
    line: usize,
    level: usize,
}
impl OutlineLevels for Vec<RawHeading> {
    fn entry_count(&self) -> usize {
        self.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self[entry].level
    }
}
impl OutlineExtents for Vec<RawHeading> {
    fn entry_start(&self, entry: usize) -> usize {
        self[entry].line
    }
    /// A section ends before the next heading of its level or above. Only
    /// a selection's candidate and its ancestors ask, so the scan stays short.
    fn entry_end(&self, entry: usize) -> usize {
        self.get(self.subtree_end(entry))
            .map_or(usize::MAX, |heading| heading.line - 1)
    }
}

/// Whether a block of `kind` holds literal text, where `<<target>>` and
/// `\label{}` are code rather than targets.
fn literal_block(kind: &str) -> bool {
    ["src", "example", "export", "comment"]
        .iter()
        .any(|literal| kind.eq_ignore_ascii_case(literal))
}

/// The line of a `<<anchor>>` target, or else of a `\label{anchor}`, outside
/// literal blocks. `<<<radio>>>` targets and longer bracket runs do not count.
pub(crate) fn anchor_source_line(source: &str, anchor: &str) -> io::Result<usize> {
    let marker = format!("<<{anchor}>>");
    let latex_marker = format!("\\label{{{anchor}}}");
    let outside_literals = || {
        crate::org_scan::lines(source).filter(|line| {
            !matches!(
                line.kind,
                crate::org_scan::LineKind::BlockLine { kind } if literal_block(kind)
            )
        })
    };
    let target = |text: &str| {
        text.match_indices(&marker).any(|(at, _)| {
            !text[..at].ends_with('<') && !text[at + marker.len()..].starts_with('>')
        })
    };
    outside_literals()
        .find(|line| target(line.text))
        .or_else(|| outside_literals().find(|line| line.text.contains(&latex_marker)))
        .map(|line| line.number)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("anchor {marker:?} not found"),
            )
        })
}

pub(crate) fn coderef_source_line(source: &str, target: &str) -> Option<usize> {
    let name = target.strip_prefix('(')?.strip_suffix(')')?;
    if name.is_empty() {
        return None;
    }
    let marker = format!("(ref:{name})");
    crate::org_scan::lines(source)
        .find(|line| {
            matches!(
                line.kind,
                crate::org_scan::LineKind::BlockLine { kind }
                    if kind.eq_ignore_ascii_case("src") || kind.eq_ignore_ascii_case("example")
            ) && line.text.contains(&marker)
        })
        .map(|line| line.number)
}

pub(crate) enum InternalLink {
    Here(InitialTarget),
    IdElsewhere(String),
}

pub(crate) fn internal_link(
    source: &str,
    path: &Path,
    target: &str,
) -> io::Result<Option<InternalLink>> {
    let target = if let Some(file) = target.strip_prefix("file:") {
        let Some((filename, search)) = file.split_once("::") else {
            return Ok(None);
        };
        let candidate = path.parent().unwrap_or(Path::new(".")).join(filename);
        let same_file = filename.is_empty()
            || match (candidate.canonicalize(), path.canonicalize()) {
                (Ok(candidate), Ok(path)) => candidate == path,
                _ => candidate == path,
            };
        if !same_file {
            return Ok(None);
        }
        search
    } else {
        target
    };
    if let Some(id) = target.strip_prefix("id:") {
        if id.is_empty() {
            return Ok(None);
        }
        return Ok(Some(if id_source_section(source, id)?.is_some() {
            InternalLink::Here(InitialTarget::Jump(JumpTarget::Id(id.to_owned())))
        } else {
            InternalLink::IdElsewhere(id.to_owned())
        }));
    }
    if let Some(line) = target.strip_prefix("line:") {
        return match line.trim().parse::<usize>() {
            Ok(line) if line > 0 => Ok(Some(InternalLink::Here(InitialTarget::Jump(
                JumpTarget::Line(line),
            )))),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("line target {target:?} needs a positive line number"),
            )),
        };
    }
    if let Some(id) = target.strip_prefix('#') {
        let line = if let Some(section) = property_source_section(source, "CUSTOM_ID", id)? {
            source[..section.as_ptr() as usize - source.as_ptr() as usize]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                + 1
        } else {
            anchor_source_line(source, id).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("custom ID or anchor {id:?} not found"),
                )
            })?
        };
        return Ok(Some(InternalLink::Here(InitialTarget::Jump(
            JumpTarget::Line(line),
        ))));
    }
    if target.starts_with('(') && target.ends_with(')') {
        let line = coderef_source_line(source, target).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("code reference {target:?} not found"),
            )
        })?;
        return Ok(Some(InternalLink::Here(InitialTarget::Jump(
            JumpTarget::Line(line),
        ))));
    }
    if target.starts_with('*') {
        let title = target.trim_start_matches('*').trim();
        if title.is_empty() {
            return Ok(None);
        }
        let item = heading_named(source, title).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("heading {title:?} not found"),
            )
        })?;
        let line = source[..item].bytes().filter(|byte| *byte == b'\n').count() + 1;
        return Ok(Some(InternalLink::Here(InitialTarget::Jump(
            JumpTarget::Line(line),
        ))));
    }
    if let Ok(line) = anchor_source_line(source, target) {
        return Ok(Some(InternalLink::Here(InitialTarget::Jump(
            JumpTarget::Line(line),
        ))));
    }
    if target.contains(':') || target.contains('/') {
        return Ok(None);
    }
    Ok(heading_named(source, target).map(|item| {
        let line = source[..item].bytes().filter(|byte| *byte == b'\n').count() + 1;
        InternalLink::Here(InitialTarget::Jump(JumpTarget::Line(line)))
    }))
}

/// The first heading of `source` whose title is `title`, compared as Org
/// compares a link's heading: without statistics cookies or extra spaces.
fn heading_named(source: &str, title: &str) -> Option<usize> {
    let wanted = crate::org_scan::normalize_heading(title);
    if wanted.is_empty() {
        return None;
    }
    let structure = crate::render::visible_source(source, &Folds::new(), true);
    let mut excluded_cursor = 0;
    structure
        .headings
        .items
        .iter()
        .find(|heading| {
            let offset = heading.offset;
            if crate::render::excluded_overlaps(
                &structure.excluded,
                &mut excluded_cursor,
                offset,
                offset + 1,
            ) {
                return false;
            }
            let title = crate::render::title_label(
                structure.headings.title(heading),
                heading.title_range().start,
            )
            .0;
            crate::org_scan::normalize_heading(&title) == wanted
        })
        .map(|heading| heading.offset)
}

pub(crate) fn search_line_in_bytes(content: &[u8], search: &str) -> io::Result<usize> {
    if let Ok(line) = search.parse::<usize>() {
        if line > 0 {
            return Ok(line);
        }
    }
    let search = search.strip_prefix("line:").unwrap_or(search);
    if let Ok(line) = search.parse::<usize>() {
        if line > 0 {
            return Ok(line);
        }
    }
    let search = search
        .strip_prefix("<<")
        .and_then(|value| value.strip_suffix(">>"))
        .unwrap_or(search);
    let search = search.strip_prefix('#').unwrap_or(search);
    let search = search.trim_start_matches('*').trim();
    let expression = search
        .strip_prefix('/')
        .and_then(|value| value.strip_suffix('/'))
        .map(Regex::new)
        .transpose()
        .map_err(|error| {
            let detail = error.to_string();
            let reason = detail
                .lines()
                .last()
                .unwrap_or(&detail)
                .trim_start_matches("error: ");
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid link regular expression: {reason}"),
            )
        })?;
    let found = content
        .split(|byte| *byte == b'\n')
        .enumerate()
        .find(|(_, line)| {
            let line = String::from_utf8_lossy(line);
            expression
                .as_ref()
                .map_or_else(|| line.contains(search), |pattern| pattern.is_match(&line))
        });
    found.map(|(index, _)| index + 1).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("search target {search:?} not found"),
        )
    })
}

pub(crate) fn org_file_search_target(
    source: &str,
    path: &Path,
    search: &str,
) -> io::Result<InitialTarget> {
    if let Ok(line) = search.parse::<usize>() {
        if line > 0 {
            return Ok(InitialTarget::Jump(JumpTarget::Line(line)));
        }
    }
    let target = search
        .strip_prefix("<<")
        .and_then(|value| value.strip_suffix(">>"))
        .unwrap_or(search);
    match internal_link(source, path, target)? {
        Some(InternalLink::Here(target)) => Ok(target),
        Some(InternalLink::IdElsewhere(_)) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Org ID {target:?} not found in {}", display_home_path(path)),
        )),
        None => Ok(InitialTarget::Jump(JumpTarget::Line(search_line_in_bytes(
            source.as_bytes(),
            search,
        )?))),
    }
}

/// The subtree of the first heading matching `query`. Titles are split as
/// the renderer splits them (no keyword, priority cookie or tags), so this
/// fast text path selects the same heading as the interactive outline.
pub(crate) fn heading_source_section<'a>(source: &'a str, query: &str) -> io::Result<&'a str> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    let selector = HeadingQuery::new(query).map_err(invalid)?;
    let mut parents: Vec<(usize, std::borrow::Cow<'_, str>)> = Vec::new();
    let mut selected: Option<(usize, usize)> = None;
    for line in crate::org_scan::lines(source) {
        let crate::org_scan::LineKind::Heading(heading) = line.kind else {
            continue;
        };
        let level = heading.level;
        if let Some((start, selected_level)) = selected {
            if level <= selected_level {
                return Ok(&source[start..line.offset]);
            }
            continue;
        }
        while parents
            .last()
            .is_some_and(|(parent_level, _)| *parent_level >= level)
        {
            parents.pop();
        }
        let title = plain_title_text(heading.title);
        let path = if selector.uses_depth() {
            String::new()
        } else {
            let mut path = parents
                .iter()
                .map(|(_, parent)| parent.as_ref())
                .chain(std::iter::once(title.as_ref()))
                .collect::<Vec<_>>()
                .join(" / ");
            if let Some(word) = heading.keyword {
                path.push(' ');
                path.push_str(word);
            }
            path
        };
        if selector.matches(level, &title, heading.keyword, &path) {
            selected = Some((line.offset, level));
        }
        parents.push((level, title));
    }
    selected
        .map(|(start, _)| &source[start..])
        .ok_or_else(|| invalid(format!("no heading matches {query:?}")))
}

pub(crate) fn zoom_source_section<'a>(
    source: &'a str,
    target: &InitialTarget,
) -> io::Result<&'a str> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    if let InitialTarget::Jump(JumpTarget::Id(id)) = target {
        return id_source_section(source, id)?
            .ok_or_else(|| invalid(format!("Org ID {id:?} not found")));
    }
    if let InitialTarget::Jump(JumpTarget::Heading(query)) = target {
        return heading_source_section(source, query);
    }
    let headings: Vec<RawHeading> = crate::org_scan::lines(source)
        .filter_map(|line| match line.kind {
            crate::org_scan::LineKind::Heading(heading) => Some(RawHeading {
                offset: line.offset,
                line: line.number,
                level: heading.level,
            }),
            _ => None,
        })
        .collect();
    let selected = match target {
        InitialTarget::Jump(JumpTarget::Anchor(anchor)) => {
            let line = anchor_source_line(source, anchor)?;
            containing_entry(&headings, line).ok_or_else(|| {
                invalid(format!(
                    "anchor <<{anchor}>> on line {line} is inside no heading"
                ))
            })?
        }
        InitialTarget::Jump(JumpTarget::Line(line)) => {
            if *line == 0 || *line > source.lines().count() {
                return Err(invalid(format!("raw line {line} is outside the file")));
            }
            containing_entry(&headings, *line)
                .ok_or_else(|| invalid(format!("line {line} is inside no heading")))?
        }
        InitialTarget::Jump(JumpTarget::Id(_) | JumpTarget::Heading(_)) => unreachable!(),
        InitialTarget::Search(_) | InitialTarget::Source { .. } => {
            return Err(invalid("--zoom needs a jump target".to_owned()));
        }
    };
    let root = &headings[selected];
    let end = headings
        .get(headings.subtree_end(selected))
        .map_or(source.len(), |heading| heading.offset);
    Ok(&source[root.offset..end])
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
    target: &crate::navigation_target::JumpTarget,
    total_lines: usize,
) -> Result<usize, String> {
    if mode.symbols().is_none() {
        return Err("source narrowing is unavailable: this file type has no outline".to_owned());
    }
    let selected = match target {
        crate::navigation_target::JumpTarget::Line(line) => {
            if *line > total_lines {
                return Err(format!("raw line {line} is outside the file"));
            }
            containing_entry(symbols, *line)
                .filter(|index| !symbols[*index].preamble)
                .ok_or_else(|| format!("line {line} is inside no source symbol"))?
        }
        crate::navigation_target::JumpTarget::Heading(name) => {
            source_outline::resolve_symbol(symbols, &format!("heading:{name}"))?
                .filter(|index| !symbols[*index].preamble)
                .ok_or_else(|| format!("source symbol {name:?} not found"))?
        }
        crate::navigation_target::JumpTarget::Id(_)
        | crate::navigation_target::JumpTarget::Anchor(_) => {
            return Err("source files support line and heading jump targets".to_owned())
        }
    };
    Ok(selected)
}

/// [`select_symbol`] for a target in `source` whose outline is not parsed,
/// from only the items around a heading target's name
/// ([`source_outline::resolve_bounded`]): the symbols read and the selected
/// index among them, with the selection and errors the whole outline gives.
/// None when the target or the mode cannot be bounded.
pub(crate) fn select_bounded_symbol(
    mode: &'static MajorMode,
    source: &[u8],
    target: &crate::navigation_target::JumpTarget,
) -> Option<Result<(Vec<Symbol>, usize), String>> {
    let crate::navigation_target::JumpTarget::Heading(name) = target else {
        return None;
    };
    let source_outline::BoundedTarget { symbols, resolved } =
        source_outline::resolve_bounded(mode, source, &format!("heading:{name}"))?;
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
    target: &crate::navigation_target::JumpTarget,
    total_lines: usize,
) -> Result<(Vec<Symbol>, usize), String> {
    if let Some(selected) = select_bounded_symbol(mode, source, target) {
        return selected;
    }
    let symbols = source_outline::parse(mode, source);
    let index = select_symbol(mode, &symbols, target, total_lines)?;
    Ok((symbols, index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_selection_rebases_sections_and_rejects_replacement() {
        let text = "* Earlier\nBody.\n* Café\nText 🏳.\n** Child\nMore.\n* After\n";
        let document =
            OutlineDocument::from_source(&crate::mode::ORG_MODE, text, Path::new("n.org"));
        let target = InitialTarget::Jump(JumpTarget::Heading("Café".into()));
        let selected = select_prepared_section(&document, &target).unwrap();
        let range = selected.local_range(&document).unwrap();
        assert_eq!(
            &document[range.clone()],
            "* Café\nText 🏳.\n** Child\nMore.\n"
        );
        let section = document.section(range.clone());
        assert_eq!(selected.local_range(&section), Some(0..section.len()));
        let nested = select_prepared_section(
            &section,
            &InitialTarget::Jump(JumpTarget::Heading("Child".into())),
        )
        .unwrap();
        let local = nested.local_range(&section).unwrap();
        let canonical = nested.local_range(&document).unwrap();
        assert_eq!(canonical.start, range.start + local.start);
        assert_eq!(&section[local], &document[canonical]);
        let replacement =
            OutlineDocument::from_source(&crate::mode::ORG_MODE, text, Path::new("n.org"));
        assert!(selected.local_range(&replacement).is_none());
        assert!(selected
            .local_range(&document.section(0..range.start))
            .is_none());
    }

    #[test]
    fn prepared_id_retains_duplicate_errors_and_scoped_file_nodes() {
        let text = ":PROPERTIES:\n:ID: file-node\n:END:\n* Café\n:PROPERTIES:\n:ID: node\n:END:\nBody.\n* Other\n:PROPERTIES:\n:ID: node\n:END:\n";
        let document =
            OutlineDocument::from_source(&crate::mode::ORG_MODE, text, Path::new("n.org"));
        let (file, heading) =
            select_prepared_id(&document, "file-node", document.canonical_range())
                .unwrap()
                .unwrap();
        assert!(!heading);
        assert_eq!(file.local_range(&document), Some(0..document.len()));
        assert!(
            select_prepared_id(&document, "node", document.canonical_range())
                .err()
                .unwrap()
                .contains("more than once")
        );
        let end = document.find("* Other").unwrap();
        let scope = document.find("* Café").unwrap()..end;
        let section = document.section(scope.clone());
        let (node, heading) = select_prepared_id(&section, "node", scope)
            .unwrap()
            .unwrap();
        assert!(heading);
        assert_eq!(node.local_range(&section), Some(0..section.len()));
    }
}
