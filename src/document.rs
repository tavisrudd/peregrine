//! File-type adapters for the shared outline and terminal renderer.
//!
//! Outline backends project source into a line-preserving view document. The
//! TUI owns navigation and search; each backend can override static rendering
//! without changing that interaction model. Source files use a separate
//! tree-sitter outline and bat renderer, selected by `ViewKind` in the CLI.

use crate::render::StableHashMap;
use pulldown_cmark::{CodeBlockKind, Event, MetadataBlockKind, Options, Parser, Tag, TagEnd};
use std::{
    borrow::Cow,
    ops::{Deref, Range},
    path::{Path, PathBuf},
};

/// Text that has passed the file-type adapter and is safe for the shared
/// outline renderer. A raw Markdown string cannot be passed to `App`.
#[derive(Clone)]
pub(crate) struct OutlineDocument<'a> {
    text: Cow<'a, str>,
}

impl<'a> OutlineDocument<'a> {
    pub(crate) fn from_source(kind: ViewKind, source: &'a str, path: &Path) -> Self {
        Self {
            text: crate::input_safety::sanitize_text(kind.prepare_with_path(source, path)),
        }
    }

    pub(crate) fn section(&self, range: Range<usize>) -> OutlineDocument<'_> {
        OutlineDocument {
            text: Cow::Borrowed(&self.text[range]),
        }
    }

    pub(crate) fn into_owned(self) -> OutlineDocument<'static> {
        OutlineDocument {
            text: Cow::Owned(self.text.into_owned()),
        }
    }
}

impl Deref for OutlineDocument<'_> {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.text
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ViewKind {
    Org,
    Markdown,
    Source,
    Directory,
}

impl ViewKind {
    pub(crate) fn of(path: &Path) -> Self {
        if path.is_dir() {
            return Self::Directory;
        }
        match path.extension().and_then(|extension| extension.to_str()) {
            Some(extension)
                if extension.eq_ignore_ascii_case("org")
                    || extension.eq_ignore_ascii_case("org_archive") =>
            {
                Self::Org
            }
            Some(extension)
                if extension.eq_ignore_ascii_case("md")
                    || extension.eq_ignore_ascii_case("markdown") =>
            {
                Self::Markdown
            }
            _ => Self::Source,
        }
    }

    pub(crate) fn is_outline(self) -> bool {
        matches!(self, Self::Org | Self::Markdown)
    }

    pub(crate) fn prepare<'a>(self, source: &'a str) -> Cow<'a, str> {
        self.outline_backend()
            .map_or(Cow::Borrowed(source), |backend| backend.prepare(source))
    }

    pub(crate) fn prepare_with_path<'a>(self, source: &'a str, path: &Path) -> Cow<'a, str> {
        match self {
            Self::Markdown => Cow::Owned(markdown_outline_source_with_path(source, Some(path))),
            _ => self.prepare(source),
        }
    }

    pub(crate) fn render_preview(
        self,
        source: &str,
        path: &Path,
        width: usize,
        color: bool,
    ) -> String {
        self.outline_backend()
            .expect("outline file required")
            .render(source, path, width, color)
    }

    fn outline_backend(self) -> Option<&'static dyn DocumentBackend> {
        static ORG: OrgBackend = OrgBackend;
        static MARKDOWN: MarkdownBackend = MarkdownBackend;
        match self {
            Self::Org => Some(&ORG),
            Self::Markdown => Some(&MARKDOWN),
            Self::Source | Self::Directory => None,
        }
    }
}

/// Project a format into the shared outline document and render it for static
/// previews. A backend may replace either operation independently.
trait DocumentBackend {
    fn prepare<'a>(&self, source: &'a str) -> Cow<'a, str>;

    fn render(&self, source: &str, path: &Path, width: usize, color: bool) -> String {
        crate::render::render_document(source, path, width, color)
    }
}

struct OrgBackend;
struct MarkdownBackend;

impl DocumentBackend for OrgBackend {
    fn prepare<'a>(&self, source: &'a str) -> Cow<'a, str> {
        Cow::Borrowed(source)
    }
}

impl DocumentBackend for MarkdownBackend {
    fn prepare<'a>(&self, source: &'a str) -> Cow<'a, str> {
        Cow::Owned(markdown_outline_source(source))
    }
}

fn markdown_outline_source(source: &str) -> String {
    markdown_outline_source_with_path(source, None)
}

/// Markdown extensions the projection understands. `markdown_anchor_line`
/// uses the same set, so both see the same headings.
fn markdown_options() -> Options {
    Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_TABLES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS
}

/// Prefix that stops Org from reading a projected prose line as Org syntax.
/// Org's own escape for markup is a zero-width space; the renderer drops it.
pub(crate) const MARKDOWN_PROSE_ESCAPE: char = '\u{200B}';

/// Quote a literal line for an Org block the way Org does: a line starting
/// with `*` or `#+`, after optional commas and indentation, gets one more
/// comma. The renderer removes it again.
fn comma_escape(line: &mut String) {
    let indent = line.len() - line.trim_start().len();
    let rest = line[indent..].trim_start_matches(',');
    if rest.starts_with('*') || rest.starts_with("#+") {
        line.insert(indent, ',');
    }
}

/// Protect a Markdown prose line that Org would read as a keyword, fixed-width
/// line or drawer marker, all of which are plain text in Markdown.
fn escape_org_prose(line: &mut String) {
    let indent = line.len() - line.trim_start().len();
    let rest = line[indent..].trim_end();
    let drawer = rest.len() > 1
        && rest.starts_with(':')
        && rest.ends_with(':')
        && !rest.contains(char::is_whitespace);
    if rest.starts_with("#+") || rest == ":" || rest.starts_with(": ") || drawer {
        line.insert(indent, MARKDOWN_PROSE_ESCAPE);
    }
}

/// Protect a literal line that could not be wrapped in an Org block.
fn escape_literal_line(line: &mut String) {
    let rest = line.trim_start();
    if rest.starts_with(['*', '-', '+', '|', ':', '#']) {
        let indent = line.len() - rest.len();
        line.insert(indent, MARKDOWN_PROSE_ESCAPE);
    }
}

/// Rewrite a GitHub table row so it starts and ends with a pipe, as Org needs.
fn org_table_row(line: &str) -> String {
    let trimmed = line.trim();
    let mut row = String::with_capacity(trimmed.len() + 4);
    if !trimmed.starts_with('|') {
        row.push_str("| ");
    }
    row.push_str(trimmed);
    if !trimmed.ends_with('|') || trimmed.ends_with("\\|") || trimmed == "|" {
        row.push_str(" |");
    }
    row
}

/// Rewrite a GitHub delimiter row such as `| --- | :-: |` as an Org rule.
fn org_table_rule(line: &str) -> String {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let cells: Vec<_> = inner
        .split('|')
        .map(|cell| "-".repeat(cell.trim().len().max(3)))
        .collect();
    format!("|{}|", cells.join("+"))
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Whether `line` closes a fence opened with `marker` repeated `len` times.
fn closes_fence(line: &str, marker: char, len: usize) -> bool {
    let trimmed = line.trim_start();
    let run = trimmed.chars().take_while(|ch| *ch == marker).count();
    run >= len && trimmed[run * marker.len_utf8()..].trim().is_empty()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Prose,
    Heading,
    /// Inside a projected block or otherwise literal; not rewritten.
    Literal,
    Table,
}

fn markdown_outline_source_with_path(source: &str, path: Option<&Path>) -> String {
    let raw_lines: Vec<_> = source.split_inclusive('\n').collect();
    let mut lines: Vec<String> = raw_lines
        .iter()
        .map(|raw| raw.trim_end_matches(['\r', '\n']).to_owned())
        .collect();
    let mut starts = Vec::with_capacity(raw_lines.len());
    let mut offset = 0;
    for raw in &raw_lines {
        starts.push(offset);
        offset += raw.len();
    }
    let line_at = |offset: usize| {
        starts
            .partition_point(|start| *start <= offset)
            .saturating_sub(1)
    };

    let mut heading: Option<(usize, usize, String, Option<String>)> = None;
    let mut link: Option<(usize, usize, String, String)> = None;
    let mut links = Vec::new();
    let mut code_spans = Vec::new();
    let mut escapes: Vec<(usize, usize, String)> = Vec::new();
    let mut code_block: Option<(usize, Option<String>)> = None;
    let mut item_depth = 0_usize;
    let mut quote_depth = 0_usize;
    let mut kinds = vec![LineKind::Prose; lines.len()];
    let mut append_end = false;
    let mut headings = Vec::new();
    let parser = Parser::new_ext(source, markdown_options()).into_offset_iter();
    for (event, range) in parser {
        match event {
            Event::Start(Tag::Item) => item_depth += 1,
            Event::Start(Tag::BlockQuote(_)) => quote_depth += 1,
            Event::End(TagEnd::BlockQuote(_)) => quote_depth = quote_depth.saturating_sub(1),
            Event::End(TagEnd::Item) => item_depth = item_depth.saturating_sub(1),
            Event::Start(Tag::Heading { level, id, .. }) => {
                heading = Some((
                    line_at(range.start),
                    level as usize,
                    String::new(),
                    id.map(|id| id.into_string()),
                ));
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                link = Some((
                    range.start,
                    range.end,
                    dest_url.into_string(),
                    String::new(),
                ));
            }
            Event::Code(text) if heading.is_none() && link.is_none() => {
                code_spans.push((range.start, range.end, text.into_string()));
            }
            Event::Text(text) | Event::Code(text) if heading.is_some() => {
                heading.as_mut().unwrap().2.push_str(&text);
                if let Some(link) = &mut link {
                    link.3.push_str(&text);
                }
            }
            Event::Text(text) | Event::Code(text) if link.is_some() => {
                link.as_mut().unwrap().3.push_str(&text);
            }
            Event::Text(_) if code_block.is_none() => {
                // The parser starts the text after an escaping backslash,
                // which is one preceded by an even run of backslashes.
                let bytes = source.as_bytes();
                let run = bytes[..range.start]
                    .iter()
                    .rev()
                    .take_while(|byte| **byte == b'\\')
                    .count();
                if run % 2 == 1 {
                    let at = range.start - 1;
                    match bytes.get(range.start) {
                        // An escaped bracket or parenthesis is literal in
                        // Markdown; left in place, Org would read `\[` as math.
                        Some(b'[' | b']' | b'(' | b')') => {
                            escapes.push((at, at + 1, String::new()))
                        }
                        // An escaped backslash shows as one backslash; a
                        // zero-width space keeps it from opening math.
                        Some(b'\\') => {
                            let guard = matches!(bytes.get(range.start + 1), Some(b'[' | b'('));
                            escapes.push((
                                at,
                                at + 2,
                                if guard { "\\\u{200b}" } else { "\\" }.to_owned(),
                            ));
                        }
                        _ => {}
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak if heading.is_some() => {
                heading.as_mut().unwrap().2.push(' ');
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((start, level, title, id)) = heading.take() {
                    let end = line_at(range.end.saturating_sub(1));
                    headings.push((start, end, level, title.trim().to_owned(), id));
                }
            }
            Event::End(TagEnd::Link) => {
                if let Some(link) = link.take() {
                    links.push(link);
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let language = match kind {
                    CodeBlockKind::Fenced(language) => Some(
                        language
                            .split_whitespace()
                            .next()
                            .unwrap_or("text")
                            .to_owned(),
                    ),
                    CodeBlockKind::Indented => None,
                };
                code_block = Some((line_at(range.start), language));
            }
            Event::End(TagEnd::CodeBlock) => {
                let Some((start, language)) = code_block.take() else {
                    continue;
                };
                let mut end = line_at(range.end.saturating_sub(1));
                let (open, close, content) = match &language {
                    Some(language) => {
                        let opener = lines[start].trim_start();
                        let marker = opener.chars().next().unwrap_or('`');
                        let len = opener.chars().take_while(|ch| *ch == marker).count();
                        let closed = end > start && closes_fence(&lines[end], marker, len);
                        while !closed && end > start && is_blank(&lines[end]) {
                            end -= 1;
                        }
                        let close = if closed {
                            Some(end)
                        } else if lines.get(end + 1).is_some_and(|line| is_blank(line)) {
                            Some(end + 1)
                        } else if end + 1 == lines.len() && !append_end {
                            append_end = true;
                            Some(end + 1)
                        } else {
                            None
                        };
                        let content_end = if close == Some(end) { end } else { end + 1 };
                        (
                            close.map(|_| (start, format!("#+begin_src {language}"))),
                            close,
                            start + 1..content_end,
                        )
                    }
                    None => {
                        while end > start && is_blank(&lines[end]) {
                            end -= 1;
                        }
                        let wrap = item_depth == 0
                            && start > 0
                            && is_blank(&lines[start - 1])
                            && kinds[start - 1] == LineKind::Prose
                            && lines.get(end + 1).is_some_and(|line| is_blank(line));
                        (
                            wrap.then(|| (start - 1, "#+begin_example".to_owned())),
                            wrap.then_some(end + 1),
                            start..end + 1,
                        )
                    }
                };
                for line in content.clone() {
                    kinds[line] = LineKind::Literal;
                }
                if let (Some((open_line, begin)), Some(close)) = (open, close) {
                    lines[open_line] = begin;
                    kinds[open_line] = LineKind::Literal;
                    let end_marker = if language.is_some() {
                        "#+end_src"
                    } else {
                        "#+end_example"
                    };
                    if close < lines.len() {
                        lines[close] = end_marker.to_owned();
                        kinds[close] = LineKind::Literal;
                    }
                    for line in content {
                        if language.is_none() {
                            let indent = lines[line]
                                .bytes()
                                .take(4)
                                .take_while(|b| *b == b' ')
                                .count();
                            lines[line].drain(..indent);
                        }
                        comma_escape(&mut lines[line]);
                    }
                } else {
                    kinds[start] = LineKind::Literal;
                    for line in content {
                        escape_literal_line(&mut lines[line]);
                    }
                }
            }
            Event::Start(Tag::MetadataBlock(kind)) => {
                let start = line_at(range.start);
                let end = line_at(range.end.saturating_sub(1));
                let end = if closes_fence(&lines[end], '-', 3)
                    || closes_fence(&lines[end], '+', 3)
                    || lines[end].trim() == "..."
                {
                    end
                } else {
                    end + 1
                };
                let language = match kind {
                    MetadataBlockKind::YamlStyle => "yaml",
                    MetadataBlockKind::PlusesStyle => "toml",
                };
                lines[start] = format!("#+begin_src {language}");
                for line in start..end.min(lines.len()) {
                    kinds[line] = LineKind::Literal;
                    if line > start {
                        comma_escape(&mut lines[line]);
                    }
                }
                if end < lines.len() {
                    lines[end] = "#+end_src".to_owned();
                    kinds[end] = LineKind::Literal;
                }
            }
            // A table in a block quote keeps its `>` markers and shows as
            // quote text; Org has no quoted tables.
            Event::Start(Tag::Table(_)) if quote_depth == 0 => {
                let start = line_at(range.start);
                let end = line_at(range.end.saturating_sub(1));
                for kind in kinds.iter_mut().take(end + 1).skip(start) {
                    *kind = LineKind::Table;
                }
                if start < end {
                    // The delimiter row becomes an Org rule line.
                    kinds[start + 1] = LineKind::Literal;
                    lines[start + 1] = org_table_rule(&lines[start + 1]);
                }
            }
            _ => {}
        }
    }
    let mut heading_targets = StableHashMap::default();
    let mut slugs = StableHashMap::default();
    for (_, _, _, title, id) in &headings {
        heading_targets.insert(unique_slug(&mut slugs, title), title.clone());
        if let Some(id) = id {
            heading_targets.insert(id.to_owned(), title.clone());
        }
    }
    if let Some(path) = path {
        let mut resolved = StableHashMap::default();
        let commit_root = project_root(path);
        for (start, end, label) in code_spans {
            let line_index = line_at(start);
            if line_index >= lines.len()
                || line_at(end.saturating_sub(1)) != line_index
                || kinds[line_index] == LineKind::Literal
                || label.contains(char::is_whitespace)
            {
                continue;
            }
            let target = resolved.entry(label.clone()).or_insert_with(|| {
                markdown_code_file_target(path, commit_root.as_deref(), &label).or_else(|| {
                    commit_root
                        .as_ref()
                        .filter(|_| looks_like_commit(&label))
                        .map(|root| git_show_virtual_path(root, &label))
                })
            });
            if let Some(target) = target {
                links.push((start, end, format!("file:{}", target.display()), label));
            }
        }
    }
    let mut edits: Vec<(usize, usize, String)> = links
        .into_iter()
        .map(|(start, end, destination, label)| {
            // A target of only dots names no file worth opening: keep the label as text.
            if is_dot_path(&destination) {
                return (start, end, label);
            }
            let target = markdown_link_target(&destination, &heading_targets);
            (start, end, format!("[[{target}][{label}]]"))
        })
        .collect();
    edits.sort_unstable_by_key(|edit| edit.0);
    for escape in escapes {
        let inside = edits
            .partition_point(|edit| edit.0 <= escape.0)
            .checked_sub(1)
            .is_some_and(|index| escape.0 < edits[index].1);
        if !inside {
            edits.push(escape);
        }
    }
    edits.sort_unstable_by_key(|edit| std::cmp::Reverse(edit.0));
    for (start, end, replacement) in edits {
        let line_index = line_at(start);
        if line_index >= lines.len()
            || line_at(end.saturating_sub(1)) != line_index
            || kinds[line_index] == LineKind::Literal
        {
            continue;
        }
        let from = start - starts[line_index];
        let to = end - starts[line_index];
        if from <= to && to <= lines[line_index].len() {
            lines[line_index].replace_range(from..to, &replacement);
        }
    }
    for (start, end, level, title, _) in headings {
        if start >= lines.len() {
            continue;
        }
        kinds[start] = LineKind::Heading;
        lines[start] = format!("{} {title}", "*".repeat(level));
        for line in start + 1..=end.min(lines.len().saturating_sub(1)) {
            lines[line].clear();
            kinds[line] = LineKind::Heading;
        }
    }
    for (line, kind) in lines.iter_mut().zip(&kinds) {
        match kind {
            LineKind::Prose => {
                let indent = line.bytes().take_while(|byte| *byte == b' ').count();
                if line[indent..].starts_with("* ") {
                    line.replace_range(indent..indent + 1, "-");
                }
                escape_org_prose(line);
            }
            LineKind::Table => {
                let trimmed = line.trim();
                if !(trimmed.len() > 1
                    && trimmed.starts_with('|')
                    && trimmed.ends_with('|')
                    && !trimmed.ends_with("\\|"))
                {
                    *line = org_table_row(line);
                }
            }
            LineKind::Heading | LineKind::Literal => {}
        }
    }

    let mut prepared = String::with_capacity(source.len());
    for (raw, line) in raw_lines.into_iter().zip(lines) {
        prepared.push_str(&line);
        if raw.ends_with('\n') {
            prepared.push('\n');
        }
    }
    if append_end {
        if !prepared.ends_with('\n') {
            prepared.push('\n');
        }
        prepared.push_str("#+end_src\n");
    }
    prepared
}

/// A backticked word that reads as an abbreviated commit hash: 7 to 40
/// lowercase hex characters with at least one digit and one letter, so dates
/// such as `20260928` and words such as `deadbeef` or `facade` stay text.
/// Whether the commit exists is only checked when the link is followed, so
/// loading a file never runs Git.
fn looks_like_commit(label: &str) -> bool {
    (7..=40).contains(&label.len())
        && label
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && label.bytes().any(|byte| byte.is_ascii_digit())
        && label.bytes().any(|byte| byte.is_ascii_alphabetic())
}

pub(crate) fn git_show_virtual_path(root: &Path, sha: &str) -> PathBuf {
    root.join(".git").join("org-view-commit").join(sha)
}

pub(crate) fn git_show_location(path: &Path) -> Option<(&Path, &str)> {
    let sha = path.file_name()?.to_str()?;
    if !(7..=40).contains(&sha.len())
        || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        || path.parent()?.file_name()? != "org-view-commit"
        || path.parent()?.parent()?.file_name()? != ".git"
    {
        return None;
    }
    Some((path.parent()?.parent()?.parent()?, sha))
}

pub(crate) fn project_root(path: &Path) -> Option<PathBuf> {
    let mut ancestor = path.parent()?;
    loop {
        if ancestor.join(".git").exists() {
            return Some(ancestor.to_owned());
        }
        ancestor = ancestor.parent()?;
    }
}

/// `.`, `..`, `...` and longer runs of dots, with optional surrounding
/// whitespace and trailing `/`: text that never makes a useful file link.
fn is_dot_path(text: &str) -> bool {
    let dots = text.trim().trim_end_matches('/');
    !dots.is_empty() && dots.bytes().all(|byte| byte == b'.')
}

fn markdown_code_file_target(
    current: &Path,
    root: Option<&Path>,
    label: &str,
) -> Option<std::path::PathBuf> {
    let clean = label.trim_matches('`');
    if clean.is_empty()
        || is_dot_path(clean)
        || clean.contains("::")
        || clean.contains('[')
        || clean.contains(']')
    {
        return None;
    }
    let candidate = if let Some(rest) = clean.strip_prefix("~/") {
        std::env::var_os("HOME")
            .map(std::path::PathBuf::from)?
            .join(rest)
    } else if Path::new(clean).is_absolute() {
        std::path::PathBuf::from(clean)
    } else {
        let parent = current.parent().unwrap_or(Path::new("."));
        let beside = parent.join(clean);
        if beside.is_file() {
            beside
        } else {
            root?.join(clean)
        }
    };
    candidate.is_file().then_some(candidate)
}

/// GitHub's heading anchor: lowercase letters and digits, `-` and `_` kept,
/// each space a `-`, other punctuation dropped.
fn markdown_slug(title: &str) -> String {
    let mut slug = String::with_capacity(title.len());
    for ch in title.trim().chars() {
        if ch.is_alphanumeric() {
            slug.extend(ch.to_lowercase());
        } else if ch == '-' || ch == '_' {
            slug.push(ch);
        } else if ch == ' ' {
            slug.push('-');
        }
    }
    slug
}

/// GitHub numbers repeated anchors `intro`, `intro-1`, `intro-2`, the way
/// github-slugger does. `seen` holds every anchor handed out so far.
fn unique_slug(seen: &mut StableHashMap<String, usize>, title: &str) -> String {
    let original = markdown_slug(title);
    let mut result = original.clone();
    while seen.contains_key(&result) {
        let count = seen.entry(original.clone()).or_insert(0);
        *count += 1;
        result = format!("{original}-{count}");
    }
    seen.insert(result.clone(), 0);
    result
}

fn markdown_link_target(destination: &str, headings: &StableHashMap<String, String>) -> String {
    if let Some(anchor) = destination.strip_prefix('#') {
        return headings
            .get(anchor)
            .map_or_else(|| format!("#{anchor}"), |heading| format!("*{heading}"));
    }
    if let Some((path, anchor)) = destination.split_once('#') {
        if !path.is_empty() && !anchor.is_empty() {
            return format!("file:{path}::#{anchor}");
        }
    }
    if destination.contains(':') {
        destination.to_owned()
    } else {
        format!("file:{destination}")
    }
}

pub(crate) fn markdown_anchor_line(source: &str, anchor: &str) -> Option<usize> {
    let wanted = anchor.strip_prefix('#').unwrap_or(anchor);
    let mut title = String::new();
    let mut start_line = None;
    let mut explicit_id = None;
    let mut slugs = StableHashMap::default();
    // Count newlines incrementally: headings arrive in source order.
    let mut counted = 0;
    let mut line = 1;
    for (event, range) in Parser::new_ext(source, markdown_options()).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { id, .. }) => {
                line += source.as_bytes()[counted..range.start]
                    .iter()
                    .filter(|byte| **byte == b'\n')
                    .count();
                counted = range.start;
                start_line = Some(line);
                title.clear();
                explicit_id = id.map(|id| id.into_string());
            }
            Event::Text(text) | Event::Code(text) if start_line.is_some() => title.push_str(&text),
            Event::End(TagEnd::Heading(_)) => {
                let slug = unique_slug(&mut slugs, &title);
                if (slug == wanted || explicit_id.as_deref() == Some(wanted))
                    && start_line.is_some()
                {
                    return start_line;
                }
                start_line = None;
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{markdown_outline_source, ViewKind};
    use crate::render::StableHashMap;
    use std::path::Path;

    #[test]
    fn markdown_print_is_deterministic() {
        // Repeated titles exercise the slug map, anchors and explicit IDs the
        // heading target map, and code spans the resolved-target map.
        let mut source = String::new();
        for index in 0..40 {
            source.push_str(&format!(
                "# Intro\n## Part {index} {{#part-{index}}}\nSee [intro](#intro-{index}), \
                 [part](#part-{index}) and `src/main.rs`.\n\n"
            ));
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md");
        let render = || {
            let org = ViewKind::Markdown.prepare_with_path(&source, &path);
            crate::render::render_document(&org, &path, 80, false)
        };
        let first = render();
        assert!(first.contains("Part 39"), "{first}");
        assert_eq!(first, render());
    }

    #[test]
    fn stable_hash_map_orders_keys_the_same_in_every_map() {
        // With the default randomly seeded hasher each new map gets fresh
        // keys, so two maps holding the same keys iterate in different
        // orders; that seeding is what made instruction counts vary.
        let build = || {
            let mut map = StableHashMap::default();
            for index in 0..64 {
                map.insert(format!("heading-{index}"), index);
            }
            map.into_keys().collect::<Vec<_>>()
        };
        assert_eq!(build(), build());
    }

    #[test]
    fn markdown_headings_fences_and_lists_keep_source_lines() {
        let source =
            "# Top\nbody\n\nChild\n-----\n* item\n```rust\n# not a heading\n```\n## Last\n";
        let view = markdown_outline_source(source);
        assert_eq!(view.lines().count(), source.lines().count());
        assert_eq!(view.lines().next(), Some("* Top"));
        assert_eq!(view.lines().nth(3), Some("** Child"));
        assert_eq!(view.lines().nth(4), Some(""));
        assert_eq!(view.lines().nth(5), Some("- item"));
        assert_eq!(view.lines().nth(6), Some("#+begin_src rust"));
        assert_eq!(view.lines().nth(7), Some("# not a heading"));
        assert_eq!(view.lines().nth(8), Some("#+end_src"));
        assert_eq!(view.lines().nth(9), Some("** Last"));
    }

    #[test]
    fn markdown_literals_are_not_parsed_as_org() {
        let source = "---\ntitle: T\n---\n# Doc\n```org\n* fake\n#+end_src\n```\n#+TITLE stays\n: not fixed\nIndex foo\\[0] and \\(x\\).\n\nA | B\n--|--\n1 | 2\n\nCode:\n\n    * literal\n\nEnd.\n";
        let view = markdown_outline_source(source);
        let lines: Vec<_> = view.lines().collect();
        assert_eq!(lines.len(), source.lines().count());
        assert_eq!(lines[0], "#+begin_src yaml");
        assert_eq!(lines[2], "#+end_src");
        assert_eq!(lines[3], "* Doc");
        assert_eq!(lines[4], "#+begin_src org");
        assert_eq!(lines[5], ",* fake");
        assert_eq!(lines[6], ",#+end_src");
        assert_eq!(lines[7], "#+end_src");
        assert_eq!(lines[8], "\u{200B}#+TITLE stays");
        assert_eq!(lines[9], "\u{200B}: not fixed");
        assert_eq!(lines[10], "Index foo[0] and (x).");
        assert_eq!(lines[12], "| A | B |");
        assert_eq!(lines[13], "|---+---|");
        assert_eq!(lines[17], "#+begin_example");
        assert_eq!(lines[18], ",* literal");
        assert_eq!(lines[19], "#+end_example");
    }

    #[test]
    fn unterminated_fences_keep_their_content() {
        let at_end = markdown_outline_source("text\n```sh\necho last\n");
        assert_eq!(at_end, "text\n#+begin_src sh\necho last\n#+end_src\n");
        let before_blank = markdown_outline_source("- item\n  ```sh\n  echo in\n\nAfter.\n");
        assert!(
            before_blank.contains("  echo in\n#+end_src\nAfter."),
            "{before_blank}"
        );
        let in_list = markdown_outline_source("- item\n  ```sh\n  echo in\n- next\n");
        assert!(in_list.contains("  echo in\n"), "{in_list}");
        assert!(!in_list.contains("#+end_src"), "{in_list}");
    }

    #[test]
    fn markdown_slugs_match_github() {
        assert_eq!(
            super::markdown_slug("snake_case  and -- dashes!"),
            "snake_case--and----dashes"
        );
        let source = "# Intro\n# Intro\n# Intro 1\n[a](#intro-1)\n";
        assert_eq!(super::markdown_anchor_line(source, "#intro-1"), Some(2));
        assert_eq!(super::markdown_anchor_line(source, "#intro-1-1"), Some(3));
        let view = markdown_outline_source("# A_b\n[x](#a_b)\n");
        assert!(view.contains("[[*A_b][x]]"), "{view}");
    }

    #[test]
    fn quoted_markdown_tables_stay_quote_text() {
        let view = markdown_outline_source("> | a | b |\n> |---|---|\n> | 1 | 2 |\n");
        assert_eq!(view, "> | a | b |\n> |---|---|\n> | 1 | 2 |\n");
    }

    #[test]
    fn markdown_backslash_escapes_keep_literal_backslashes() {
        assert_eq!(markdown_outline_source("a \\[0] b\n"), "a [0] b\n");
        assert_eq!(
            markdown_outline_source("a \\\\[0] b\n"),
            "a \\\u{200b}[0] b\n"
        );
        assert_eq!(markdown_outline_source("a \\\\\\[0] b\n"), "a \\[0] b\n");
        assert_eq!(markdown_outline_source("path \\\\ end\n"), "path \\ end\n");
    }

    #[test]
    fn dispatch_distinguishes_document_source_and_directory() {
        assert_eq!(ViewKind::of(Path::new("note.org")), ViewKind::Org);
        assert_eq!(ViewKind::of(Path::new("note.md")), ViewKind::Markdown);
        assert_eq!(ViewKind::of(Path::new("note.markdown")), ViewKind::Markdown);
        assert_eq!(ViewKind::of(Path::new("main.rs")), ViewKind::Source);
        assert!(ViewKind::Markdown.is_outline());
        assert!(!ViewKind::Source.is_outline());
    }

    #[test]
    fn markdown_links_become_shared_navigation_targets() {
        let source = "# Local Target\n[jump](#local-target) [other](other.md#remote-heading) [code](main.rs)\n";
        let view = markdown_outline_source(source);
        assert!(view.contains("[[*Local Target][jump]]"));
        assert!(view.contains("[[file:other.md::#remote-heading][other]]"));
        assert!(view.contains("[[file:main.rs][code]]"));
        assert_eq!(
            super::markdown_anchor_line("# Remote Heading\n", "#remote-heading"),
            Some(1)
        );
    }

    #[test]
    fn markdown_dot_only_link_targets_stay_plain_text() {
        let source = "[a](.) [b](..) [c](...) [d](./) [e](../) [f](....) [g](< .. >)\n\
                      [x](./x.md) [y](../y.org) [z](../..)\n";
        let view = markdown_outline_source(source);
        let first = view.lines().next().unwrap();
        assert_eq!(first, "a b c d e f g");
        assert!(view.contains("[[file:./x.md][x]]"));
        assert!(view.contains("[[file:../y.org][y]]"));
        assert!(view.contains("[[file:../..][z]]"));
    }

    #[test]
    fn markdown_dot_only_prose_and_backticks_are_not_links() {
        let root = std::env::temp_dir().join(format!("ov-md-dots-{}", std::process::id()));
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        // A file literally named `...` must still not turn `...` into a link.
        std::fs::write(sub.join("..."), "dots\n").unwrap();
        std::fs::write(sub.join("x.md"), "# x\n").unwrap();
        std::fs::write(root.join("y.org"), "* y\n").unwrap();
        let note = sub.join("note.md");
        let source = "Prose . and .. and ... and wait.... end.\n\
                      `.` `..` `...` `./` `../` `x.md` `../y.org`\n";
        let view = ViewKind::Markdown
            .prepare_with_path(source, &note)
            .into_owned();
        assert!(view.starts_with("Prose . and .. and ... and wait.... end.\n"));
        assert_eq!(view.matches("[[").count(), 2, "{view}");
        assert!(view.contains("`.` `..` `...` `./` `../` [[file:"));
        assert!(view.contains("x.md][x.md]]"));
        assert!(view.contains("y.org][../y.org]]"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn markdown_backticks_link_only_existing_files() {
        let root = std::env::temp_dir().join(format!("ov-md-links-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let note = root.join("note.md");
        std::fs::write(root.join("source.rs"), "fn main() {}\n").unwrap();
        let source = "`source.rs` and `missing.rs` and `let x = 1`\n```rust\n`source.rs`\n```\n";
        let view = ViewKind::Markdown
            .prepare_with_path(source, &note)
            .into_owned();
        assert_eq!(view.matches("[[file:").count(), 1);
        assert!(view.contains("[source.rs]]"));
        assert!(view.contains("`missing.rs`"));
        assert!(view.contains("`let x = 1`"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn markdown_backtick_commit_resolves_once_to_embedded_target() {
        use std::process::Command;
        let root = std::env::temp_dir().join(format!("ov-md-commit-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success());
        std::fs::write(root.join("note.md"), "test\n").unwrap();
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["add", "note.md"])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "sample"
            ])
            .status()
            .unwrap()
            .success());
        let head = || {
            let output = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["rev-parse", "--short", "HEAD"])
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let mut sha = head();
        // A hash with no digit or no letter is not linked; commit again until
        // this repository has one that is.
        while !super::looks_like_commit(&sha) {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&root)
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "again"
                ])
                .status()
                .unwrap()
                .success());
            sha = head();
        }
        let source = format!("`{sha}` and `{sha}` and `not-a-sha` and `20260928`\n");
        let view = ViewKind::Markdown
            .prepare_with_path(&source, &root.join("note.md"))
            .into_owned();
        assert_eq!(view.matches("[[file:").count(), 2);
        assert!(view.contains(&format!("org-view-commit/{sha}")));
        assert!(view.contains("`not-a-sha`"));
        assert!(view.contains("`20260928`"));
        assert!(!super::looks_like_commit("deadbeef"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
