//! File-type adapters for the shared outline and terminal renderer.
//!
//! Outline backends project source into a line-preserving view document. The
//! TUI owns navigation and search; each backend can override static rendering
//! without changing that interaction model. Source files use a separate
//! tree-sitter outline and bat renderer, selected by `ViewKind` in the CLI.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::{
    borrow::Cow,
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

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
        crate::render_document(source, path, width, color)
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
    let mut fence: Option<(usize, String)> = None;
    let mut fenced_lines = vec![false; lines.len()];
    let mut heading_lines = vec![false; lines.len()];
    let mut headings = Vec::new();
    let parser = Parser::new_ext(source, Options::ENABLE_HEADING_ATTRIBUTES).into_offset_iter();
    for (event, range) in parser {
        match event {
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
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(language))) => {
                let start = line_at(range.start);
                let language = language.split_whitespace().next().unwrap_or("text");
                fence = Some((start, language.to_owned()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((start, language)) = fence.take() {
                    let end = line_at(range.end.saturating_sub(1));
                    for fenced in fenced_lines
                        .iter_mut()
                        .take(end.saturating_add(1))
                        .skip(start)
                    {
                        *fenced = true;
                    }
                    lines[start] = format!("#+begin_src {language}");
                    if end > start {
                        lines[end] = "#+end_src".to_owned();
                    }
                }
            }
            _ => {}
        }
    }
    let mut heading_targets = HashMap::new();
    for (_, _, _, title, id) in &headings {
        heading_targets.insert(markdown_slug(title), title.clone());
        if let Some(id) = id {
            heading_targets.insert(id.to_owned(), title.clone());
        }
    }
    if let Some(path) = path {
        let mut resolved = HashMap::new();
        let commit_root = project_root(path);
        let commit_candidates: Vec<String> = code_spans
            .iter()
            .map(|(_, _, label)| label)
            .filter(|label| {
                (7..=40).contains(&label.len())
                    && label.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .cloned()
            .collect();
        let commits = commit_root
            .as_deref()
            .map(|root| existing_commits(root, &commit_candidates))
            .unwrap_or_default();
        for (start, end, label) in code_spans {
            let line_index = line_at(start);
            if line_index >= lines.len()
                || line_at(end.saturating_sub(1)) != line_index
                || fenced_lines[line_index]
                || label.contains(char::is_whitespace)
            {
                continue;
            }
            let target = resolved.entry(label.clone()).or_insert_with(|| {
                markdown_code_file_target(path, commit_root.as_deref(), &label).or_else(|| {
                    commit_root
                        .as_ref()
                        .filter(|_| commits.contains(&label))
                        .map(|root| git_show_virtual_path(root, &label))
                })
            });
            if let Some(target) = target {
                links.push((start, end, format!("file:{}", target.display()), label));
            }
        }
    }
    links.sort_unstable_by_key(|link| std::cmp::Reverse(link.0));
    for (start, end, destination, label) in links {
        let line_index = line_at(start);
        if line_index >= lines.len()
            || line_at(end.saturating_sub(1)) != line_index
            || fenced_lines[line_index]
        {
            continue;
        }
        let from = start - starts[line_index];
        let to = end - starts[line_index];
        let target = markdown_link_target(&destination, &heading_targets);
        if from <= to && to <= lines[line_index].len() {
            lines[line_index].replace_range(from..to, &format!("[[{target}][{label}]]"));
        }
    }
    for (start, end, level, title, _) in headings {
        if start >= lines.len() {
            continue;
        }
        heading_lines[start] = true;
        lines[start] = format!("{} {title}", "*".repeat(level));
        for line in start + 1..=end.min(lines.len().saturating_sub(1)) {
            lines[line].clear();
        }
    }
    for ((line, fenced), heading) in lines.iter_mut().zip(fenced_lines).zip(heading_lines) {
        if !fenced && !heading {
            let indent = line.bytes().take_while(|byte| *byte == b' ').count();
            if line[indent..].starts_with("* ") {
                line.replace_range(indent..indent + 1, "-");
            }
        }
    }

    let mut prepared = String::with_capacity(source.len());
    for (raw, line) in raw_lines.into_iter().zip(lines) {
        prepared.push_str(&line);
        if raw.ends_with('\n') {
            prepared.push('\n');
        }
    }
    prepared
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

fn existing_commits(root: &Path, candidates: &[String]) -> std::collections::HashSet<String> {
    let unique: std::collections::BTreeSet<_> = candidates.iter().collect();
    if unique.is_empty() {
        return Default::default();
    }
    let mut child = match Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "--batch-check=%(objecttype)"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return Default::default(),
    };
    if let Some(mut input) = child.stdin.take() {
        for sha in &unique {
            if writeln!(input, "{sha}^{{commit}}").is_err() {
                return Default::default();
            }
        }
    }
    let Ok(output) = child.wait_with_output() else {
        return Default::default();
    };
    if !output.status.success() {
        return Default::default();
    }
    unique
        .into_iter()
        .zip(String::from_utf8_lossy(&output.stdout).lines())
        .filter_map(|(sha, kind)| (kind == "commit").then(|| sha.clone()))
        .collect()
}

fn markdown_code_file_target(
    current: &Path,
    root: Option<&Path>,
    label: &str,
) -> Option<std::path::PathBuf> {
    let clean = label.trim_matches('`');
    if clean.is_empty() || clean.contains("::") || clean.contains('[') || clean.contains(']') {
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

fn markdown_slug(title: &str) -> String {
    let mut slug = String::new();
    for ch in title.chars() {
        if ch.is_alphanumeric() {
            slug.extend(ch.to_lowercase());
        } else if (ch.is_whitespace() || ch == '-') && !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-').to_owned()
}

fn markdown_link_target(destination: &str, headings: &HashMap<String, String>) -> String {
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
    for (event, range) in
        Parser::new_ext(source, Options::ENABLE_HEADING_ATTRIBUTES).into_offset_iter()
    {
        match event {
            Event::Start(Tag::Heading { id, .. }) => {
                start_line = Some(
                    source[..range.start]
                        .bytes()
                        .filter(|byte| *byte == b'\n')
                        .count()
                        + 1,
                );
                title.clear();
                explicit_id = id.map(|id| id.into_string());
            }
            Event::Text(text) | Event::Code(text) if start_line.is_some() => title.push_str(&text),
            Event::End(TagEnd::Heading(_)) => {
                if (markdown_slug(&title) == wanted || explicit_id.as_deref() == Some(wanted))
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
    use std::path::Path;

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
        let output = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "--short", "HEAD"])
            .output()
            .unwrap();
        let sha = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        let source = format!("`{sha}` and `{sha}` and `deadbee`\n");
        let view = ViewKind::Markdown
            .prepare_with_path(&source, &root.join("note.md"))
            .into_owned();
        assert_eq!(view.matches("[[file:").count(), 2);
        assert!(view.contains(&format!("org-view-commit/{sha}")));
        assert!(view.contains("`deadbee`"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
