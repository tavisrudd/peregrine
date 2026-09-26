//! Read-only terminal preview for Org cards and linked documents.

mod tui;

use orgize::{
    ast::{Clock, Drawer, Headline, Keyword, PropertyDrawer},
    rowan::ast::AstNode,
    ParseConfig, SyntaxKind,
};
use std::io::{self, Write};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    path::Path,
    process,
    time::Instant,
};
use unicode_width::UnicodeWidthChar;

type Range = (usize, usize);
type InlineSpan = (usize, usize, SyntaxKind);
type SourceView = (
    Vec<Range>,
    BTreeMap<usize, (usize, String, Option<String>, usize, bool)>,
    Vec<InlineSpan>,
);

#[derive(Clone, Debug)]
struct HeadingRow {
    row: usize,
    offset: usize,
    level: usize,
    title: String,
}

struct RenderOutput {
    text: String,
    headings: Vec<HeadingRow>,
    source_lines: Vec<Option<usize>>,
}

// Match doom-vibrant's outline palette, including the local outline-2 override.
fn heading_style(level: usize, done: bool) -> &'static str {
    if done {
        return "\x1b[38;2;153;153;153m"; // org-headline-done: gray60
    }
    match level {
        1 => "\x1b[1;38;2;81;175;239m",  // blue
        2 => "\x1b[38;2;197;123;219m",   // local outline-2: #C57BDB, normal
        3 => "\x1b[1;38;2;169;145;241m", // violet
        4 => "\x1b[1;38;2;124;195;243m", // blue lightened 25%
        5 => "\x1b[1;38;2;211;156;228m", // magenta lightened 25%
        6 => "\x1b[1;38;2;168;215;247m", // blue lightened 50%
        7 => "\x1b[1;38;2;226;189;237m", // magenta lightened 50%
        _ => "\x1b[1;38;2;220;239;251m", // blue lightened 80%
    }
}

fn todo_style(keyword: &str) -> &'static str {
    match keyword {
        "TODO" => "\x1b[1;38;2;0;95;255m",
        "DONE" | "CANCELLED" => "\x1b[1;38;2;34;139;34m",
        "STARTED" | "WAITING" => "\x1b[1;38;2;255;165;0m",
        _ => "",
    }
}

fn heading_bullet(level: usize, keyword: Option<&str>) -> &'static str {
    match keyword {
        Some("TODO") => "⌖",
        Some("DONE") => "✔",
        _ => match level {
            1 => "◉",
            2 => "◈", // terminal fallback for the composed ⬖ bullet
            3 => "○",
            _ => "▷",
        },
    }
}

fn visible_source(source: &str, folded: &HashSet<usize>) -> SourceView {
    let config = ParseConfig {
        todo_keywords: (
            vec!["TODO".into(), "STARTED".into(), "WAITING".into()],
            vec!["DONE".into(), "CANCELLED".into()],
        ),
        ..Default::default()
    };
    let org = config.parse(source);
    let mut excluded = Vec::new();
    let mut headings = BTreeMap::new();
    let mut inline = Vec::new();
    for node in org.document().syntax().descendants() {
        if let Some(headline) = Headline::cast(node.clone()) {
            let start: usize = headline.syntax().text_range().start().into();
            let end: usize = headline.syntax().text_range().end().into();
            if headline.level() == 1
                && matches!(headline.title_raw().trim(), "meta" | "COMMENT meta")
            {
                excluded.push((start, end));
            } else {
                let title = headline.title_raw().trim().to_owned();
                let keyword = headline.todo_keyword().map(|word| word.to_string());
                let line_end = source[start..]
                    .find('\n')
                    .map_or(source.len(), |n| start + n);
                let title_start = source[start..line_end]
                    .find(&title)
                    .map_or(start, |n| start + n);
                let is_folded = folded.contains(&start);
                if is_folded {
                    let body_start = source[start..end].find('\n').map_or(end, |n| start + n + 1);
                    excluded.push((body_start, end));
                }
                headings.insert(
                    start,
                    (headline.level(), title, keyword, title_start, is_folded),
                );
            }
        }
        if PropertyDrawer::can_cast(node.kind())
            || Drawer::can_cast(node.kind())
            || Clock::can_cast(node.kind())
        {
            let range = node.text_range();
            excluded.push((range.start().into(), range.end().into()));
        }
        if Keyword::can_cast(node.kind()) {
            let range = node.text_range();
            excluded.push((range.start().into(), range.end().into()));
        }
        if matches!(
            node.kind(),
            SyntaxKind::CODE
                | SyntaxKind::VERBATIM
                | SyntaxKind::BOLD
                | SyntaxKind::ITALIC
                | SyntaxKind::UNDERLINE
                | SyntaxKind::STRIKE
                | SyntaxKind::LINK
        ) {
            let range = node.text_range();
            if !node.to_string().contains('\n') {
                inline.push((range.start().into(), range.end().into(), node.kind()));
            }
        }
    }
    excluded.sort_unstable();
    inline.sort_unstable_by_key(|(start, end, _)| (*start, usize::MAX - *end));
    (excluded, headings, inline)
}

fn link_labels(line: &str, offset: usize, spans: &[InlineSpan], color: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let mut rest_offset = offset;
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let link = &after[..end];
        if let Some((target, label)) = link.split_once("][") {
            let label_offset = rest_offset + start + 4 + target.len();
            if color {
                out.push_str("\x1b[1;4;38;2;81;175;239m");
            }
            out.push_str(&inline_text(label, label_offset, spans, false));
            if color {
                out.push_str("\x1b[0m\x1b[2m");
            }
            out.push_str(" (<");
            out.push_str(target);
            out.push_str(">)");
            if color {
                out.push_str("\x1b[0m");
            }
        } else {
            if color {
                out.push_str("\x1b[1;4;38;2;81;175;239m");
            }
            out.push_str(link);
            if color {
                out.push_str("\x1b[0m");
            }
        }
        rest_offset += start + 2 + end + 2;
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn inline_style(kind: SyntaxKind) -> &'static str {
    match kind {
        SyntaxKind::CODE => "\x1b[38;2;255;211;155m", // org-code: burlywood1
        SyntaxKind::VERBATIM => "\x1b[38;2;123;194;117m", // org-verbatim: green
        SyntaxKind::BOLD => "\x1b[1m",
        SyntaxKind::ITALIC => "\x1b[3m",
        SyntaxKind::UNDERLINE => "\x1b[4m",
        SyntaxKind::STRIKE => "\x1b[9m",
        _ => "",
    }
}

fn inline_text(line: &str, offset: usize, spans: &[InlineSpan], color: bool) -> String {
    fn render_range(
        line: &str,
        base: usize,
        start: usize,
        end: usize,
        spans: &[InlineSpan],
        color: bool,
        parent_style: &str,
    ) -> String {
        let mut out = String::new();
        let mut cursor = start;
        for (span_start, span_end, kind) in spans {
            if *span_start < cursor || *span_end > end || *span_start < start {
                continue;
            }
            out.push_str(&line[cursor - base..span_start - base]);
            if *kind == SyntaxKind::LINK {
                out.push_str(&link_labels(
                    &line[span_start - base..span_end - base],
                    *span_start,
                    spans,
                    color,
                ));
                if color {
                    out.push_str(parent_style);
                }
            } else if span_end - span_start >= 2 {
                let style = inline_style(*kind);
                if color {
                    out.push_str(style);
                }
                let nested_style = format!("{parent_style}{style}");
                out.push_str(&render_range(
                    line,
                    base,
                    span_start + 1,
                    span_end - 1,
                    spans,
                    color,
                    &nested_style,
                ));
                if color {
                    out.push_str("\x1b[0m");
                    out.push_str(parent_style);
                }
            }
            cursor = *span_end;
        }
        out.push_str(&line[cursor - base..end - base]);
        out
    }
    render_range(line, offset, offset, offset + line.len(), spans, color, "")
}

fn prettify_list_bullet(line: String, color: bool) -> String {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    let (bullet, rest) = if let Some(rest) = trimmed.strip_prefix("- ") {
        ("–", rest)
    } else if let Some(rest) = trimmed.strip_prefix("+ ") {
        ("➤", rest)
    } else if let Some(rest) = trimmed.strip_prefix("* ") {
        ("•", rest)
    } else {
        return line;
    };
    let rest = if color
        && (rest.starts_with("[ ]") || rest.starts_with("[X]") || rest.starts_with("[-]"))
    {
        format!(
            "\x1b[1;38;2;123;194;117m{}\x1b[0m{}",
            &rest[..3],
            &rest[3..]
        )
    } else {
        rest.to_owned()
    };
    format!("{}{} {}", " ".repeat(indent), bullet, rest)
}

fn wrap_line(line: &str, width: usize, preserve: bool) -> Vec<String> {
    if preserve || visible_width(line) <= width || line.trim_start().starts_with('|') {
        return vec![line.to_owned()];
    }
    let indent = line.chars().take_while(|c| *c == ' ').count();
    let hanging = if ["– ", "➤ ", "• "]
        .iter()
        .any(|marker| line.trim_start().starts_with(marker))
    {
        2
    } else {
        0
    };
    let prefix = " ".repeat((indent + hanging).min(width / 3));
    let mut out = Vec::new();
    let mut current = " ".repeat(indent);
    for word in line.split_whitespace() {
        let separator = usize::from(!current.trim().is_empty());
        if visible_width(&current) + visible_width(word) + separator > width
            && !current.trim().is_empty()
        {
            out.push(current);
            current = prefix.clone();
        }
        if !current.trim().is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.trim().is_empty() {
        out.push(current);
    }
    out
}

fn visible_width(text: &str) -> usize {
    let mut count = 0;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.next() == Some('[') {
            for code in chars.by_ref() {
                if code == 'm' {
                    break;
                }
            }
        } else {
            count += ch.width().unwrap_or(0);
        }
    }
    count
}

fn push_formatted(
    out: &mut String,
    text: &str,
    width: usize,
    preserve: bool,
    color: bool,
    style: &str,
) -> usize {
    let pieces = wrap_line(text, width, preserve);
    let count = pieces.len();
    for piece in pieces {
        if color && !style.is_empty() {
            out.push_str(style);
            out.push_str(&piece);
            out.push_str("\x1b[0m");
        } else {
            out.push_str(&piece);
        }
        out.push('\n');
    }
    count
}

fn flush_paragraph(out: &mut String, paragraph: &mut String, width: usize) -> usize {
    if !paragraph.is_empty() {
        let count = push_formatted(out, paragraph, width, false, false, "");
        paragraph.clear();
        return count;
    }
    0
}

fn render_view(
    source: &str,
    width: usize,
    color: bool,
    folded: &HashSet<usize>,
    preserve_source_lines: bool,
) -> RenderOutput {
    let (excluded, headings, inline) = visible_source(source, folded);
    let mut out = String::new();
    let mut rendered_headings = Vec::new();
    let mut source_lines = Vec::new();
    let mut row = 0;
    let mut offset = 0;
    let mut blank_count = 0;
    let mut code = false;
    let mut paragraph = String::new();
    let mut paragraph_start = None;
    let mut current_level = 0;
    for (source_index, raw) in source.split_inclusive('\n').enumerate() {
        let source_line = source_index + 1;
        let line = raw.trim_end_matches(['\r', '\n']);
        let line_end = offset + raw.len();
        let hidden = excluded
            .iter()
            .any(|(start, end)| *start < line_end && *end > offset);
        if hidden {
            let count = flush_paragraph(&mut out, &mut paragraph, width);
            source_lines.extend(std::iter::repeat_n(paragraph_start.take(), count));
            row += count;
            offset = line_end;
            continue;
        }
        let mut style = "";
        let is_heading = headings.contains_key(&offset);
        let (text, preserve) =
            if let Some((level, title, keyword, title_start, is_folded)) = headings.get(&offset) {
                current_level = *level;
                style = heading_style(*level, keyword.as_deref() == Some("DONE"));
                let mut headline = format!(
                    "{}{} ",
                    " ".repeat(level.saturating_sub(1)),
                    heading_bullet(*level, keyword.as_deref())
                );
                if let Some(word) = keyword {
                    if color {
                        headline.push_str(todo_style(word));
                    }
                    headline.push_str(word);
                    if color {
                        headline.push_str("\x1b[0m");
                        headline.push_str(style);
                    }
                    headline.push(' ');
                }
                headline.push_str(&inline_text(title, *title_start, &inline, color));
                if *is_folded {
                    headline.push_str(" ⤷");
                }
                (headline, true)
            } else if line.to_ascii_lowercase().starts_with("#+end_src") {
                code = false;
                style = "\x1b[2m";
                ("  `----".to_owned(), true)
            } else if code {
                style = "\x1b[2m";
                (format!("  | {line}"), true)
            } else if line.to_ascii_lowercase().starts_with("#+begin_src") {
                code = true;
                style = "\x1b[2m";
                (
                    format!("  ,---- {}", line.trim_start_matches("#+begin_src").trim()),
                    true,
                )
            } else if line.starts_with("#+") {
                offset = line_end;
                continue;
            } else {
                (
                    prettify_list_bullet(inline_text(line, offset, &inline, color), color),
                    false,
                )
            };
        if text.trim().is_empty() {
            let count = flush_paragraph(&mut out, &mut paragraph, width);
            source_lines.extend(std::iter::repeat_n(paragraph_start.take(), count));
            row += count;
            blank_count += 1;
            if blank_count <= 1 && !out.is_empty() {
                out.push('\n');
                source_lines.push(Some(source_line));
                row += 1;
            }
        } else {
            blank_count = 0;
            let normal_paragraph = !preserve_source_lines
                && style.is_empty()
                && !preserve
                && !text.starts_with(' ')
                && !text.starts_with("– ")
                && !text.starts_with("➤ ")
                && !text.starts_with("• ")
                && !text.starts_with('|');
            if normal_paragraph {
                if paragraph.is_empty() {
                    paragraph_start = Some(source_line);
                    paragraph.push_str(&" ".repeat(current_level + 1));
                } else {
                    paragraph.push(' ');
                }
                paragraph.push_str(text.trim());
            } else {
                let count = flush_paragraph(&mut out, &mut paragraph, width);
                source_lines.extend(std::iter::repeat_n(paragraph_start.take(), count));
                row += count;
                if let Some((level, title, _, _, _)) = headings.get(&offset) {
                    rendered_headings.push(HeadingRow {
                        row,
                        offset,
                        level: *level,
                        title: title.clone(),
                    });
                }
                let indented = if is_heading {
                    text
                } else {
                    " ".repeat(current_level + 1) + &text
                };
                let count = push_formatted(&mut out, &indented, width, preserve, color, style);
                source_lines.extend(std::iter::repeat_n(Some(source_line), count));
                row += count;
            }
        }
        offset = line_end;
    }
    let count = flush_paragraph(&mut out, &mut paragraph, width);
    source_lines.extend(std::iter::repeat_n(paragraph_start.take(), count));
    let text = out.trim_end_matches('\n').to_owned() + "\n";
    source_lines.resize(text.lines().count(), None);
    source_lines.truncate(text.lines().count());
    RenderOutput {
        text,
        headings: rendered_headings,
        source_lines,
    }
}

fn render(source: &str, width: usize, color: bool) -> String {
    render_view(source, width, color, &HashSet::new(), false).text
}

fn document_title(source: &str, path: &Path) -> String {
    let mut in_block = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.to_ascii_lowercase().starts_with("#+begin_") {
            in_block = true;
        } else if trimmed.to_ascii_lowercase().starts_with("#+end_") {
            in_block = false;
        } else if !in_block {
            if let Some((keyword, value)) = trimmed.split_once(':') {
                if keyword.eq_ignore_ascii_case("#+title") && !value.trim().is_empty() {
                    return value.trim().to_owned();
                }
            }
        }
    }
    let (_, headings, inline) = visible_source(source, &HashSet::new());
    if let Some((_, title, _, title_start, _)) = headings.values().next() {
        return inline_text(title, *title_start, &inline, false);
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Org document")
        .to_owned()
}

fn render_document(source: &str, path: &Path, width: usize, color: bool) -> String {
    let title = document_title(source, path);
    let filename = path.display();
    if color {
        format!(
            "\x1b[1;38;2;197;123;219m{title}\x1b[0m\n\x1b[2m{filename}\x1b[0m\n\n{}",
            render(source, width, true)
        )
    } else {
        format!("{title}\n{filename}\n\n{}", render(source, width, false))
    }
}

fn main() {
    let mut args = env::args().skip(1);
    let mut path = None;
    let mut width = env::var("FZF_PREVIEW_COLUMNS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map(|columns| columns.saturating_sub(4))
        .unwrap_or(76);
    let mut color = true;
    let mut bench = 0;
    let mut interactive = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--width" => width = args.next().and_then(|n| n.parse().ok()).unwrap_or(76),
            "--plain" => color = false,
            "--bench" => bench = args.next().and_then(|n| n.parse().ok()).unwrap_or(1000),
            "--tui" => interactive = true,
            _ if path.is_none() && !arg.starts_with('-') => path = Some(arg),
            _ => {
                eprintln!("unknown argument: {arg}");
                process::exit(2);
            }
        }
    }
    let Some(path) = path else {
        eprintln!("usage: c-org-preview [--tui] FILE [--width N] [--plain] [--bench N]");
        process::exit(2);
    };
    width = width.clamp(40, 120);
    let source = fs::read_to_string(&path).unwrap_or_else(|error| {
        eprintln!("{path}: {error}");
        process::exit(1);
    });
    if interactive {
        if let Err(error) = tui::run(&source, Path::new(&path)) {
            eprintln!("c-org-preview: {error}");
            process::exit(1);
        }
    } else if bench > 0 {
        let start = Instant::now();
        for _ in 0..bench {
            let _ = render(&source, width, false);
        }
        eprintln!(
            "{} renders in {:.3} ms",
            bench,
            start.elapsed().as_secs_f64() * 1000.0
        );
    } else if let Err(error) =
        io::stdout().write_all(render_document(&source, Path::new(&path), width, color).as_bytes())
    {
        if error.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("failed to write preview: {error}");
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{render, render_document, render_view, visible_width};
    use std::collections::HashSet;
    use std::path::Path;

    #[test]
    fn terminal_width_counts_wide_and_combining_characters() {
        assert_eq!(visible_width("A界e\u{301}"), 4);
        assert_eq!(visible_width("\x1b[1m界\x1b[0m"), 2);
    }

    #[test]
    fn hides_org_metadata_without_eating_source_block_text() {
        let source = "#+title: Hidden title\n* TODO C7 — A card\n:PROPERTIES:\n:ID: hidden-id\n:END:\n:LOGBOOK:\nCLOCK: [2026-09-25 Fri]\n:END:\n*Bold claim* and =inline code=.\n- [ ] Keep checklist\n[[file-rev:abc:~/src/x.org][linked note]]\n#+begin_src sh\n:PROPERTIES:\n#+title: literal code\n#+end_src\n* meta\n:PROPERTIES:\n:CARD_ID: C7\n:END:\nSecret bookkeeping\n";
        let preview = render(source, 76, false);
        assert!(preview.contains("TODO C7 — A card"));
        assert!(preview.contains("– [ ] Keep checklist"));
        assert!(preview.contains("Bold claim and inline code."));
        assert!(preview.contains("linked note (<file-rev:abc:~/src/x.org>)"));
        assert!(preview.contains("  | :PROPERTIES:"));
        assert!(preview.contains("  | #+title: literal code"));
        assert!(!preview.contains("hidden-id"));
        assert!(!preview.contains("Secret bookkeeping"));
        assert!(!preview.contains("CLOCK:"));
        assert!(!preview.contains("Hidden title"));
    }

    #[test]
    fn hides_top_comment_meta_with_file_keywords() {
        let source = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C7\n:END:\n#+title: Hidden title\n#+TODO: TODO STARTED WAITING | DONE\nSecret bookkeeping\n* TODO C7 — A card\nVisible body\n";
        let preview = render(source, 76, false);
        assert!(preview.contains("TODO C7 — A card"));
        assert!(preview.contains("Visible body"));
        assert!(!preview.contains("COMMENT meta"));
        assert!(!preview.contains("Secret bookkeeping"));
        assert!(!preview.contains("Hidden title"));
    }

    #[test]
    fn indents_entry_bodies_at_their_outline_depth() {
        let source = "* Parent\nParent body with enough words to wrap on a narrow preview window.\n- [ ] Parent task with enough words to wrap.\n** Child\nChild body with enough words to wrap on a narrow preview window.\n#+begin_src sh\necho child\n#+end_src\n* Sibling\nSibling body.\n";
        let preview = render(source, 40, false);
        assert!(preview.contains("◉ Parent\n  Parent body"));
        assert!(preview.contains("  – [ ] Parent task"));
        assert!(preview.contains(" ◈ Child\n   Child body"));
        assert!(preview.contains("     | echo child"));
        assert!(preview.contains("◉ Sibling\n  Sibling body."));
    }

    #[test]
    fn colors_headings_states_and_link_labels_like_org_faces() {
        let source = "* TODO Open\n[[file:here.org][A link]]\n** DONE Closed\nBody.\n";
        let preview = render(source, 60, true);
        assert!(preview.contains("\x1b[1;38;2;81;175;239m⌖ "));
        assert!(preview.contains("\x1b[1;38;2;0;95;255mTODO"));
        assert!(preview.contains("\x1b[1;4;38;2;81;175;239mA link"));
        assert!(preview.contains("\x1b[38;2;153;153;153m ✔ "));
        assert!(preview.contains("\x1b[1;38;2;34;139;34mDONE"));
    }

    #[test]
    fn colors_inline_org_emphasis_and_keeps_literal_source() {
        let source = "* Styled\n=code= ~verbatim~ *bold* /italic/ _under_ +strike+\n#+begin_src sh\nprintf '=literal= *literal*'\n#+end_src\n";
        let preview = render(source, 100, true);
        assert!(preview.contains("\x1b[38;2;123;194;117mcode\x1b[0m"));
        assert!(preview.contains("\x1b[38;2;255;211;155mverbatim\x1b[0m"));
        assert!(preview.contains("\x1b[1mbold\x1b[0m"));
        assert!(preview.contains("\x1b[3mitalic\x1b[0m"));
        assert!(preview.contains("\x1b[4munder\x1b[0m"));
        assert!(preview.contains("\x1b[9mstrike\x1b[0m"));
        assert!(preview.contains("=literal= *literal*"));
    }

    #[test]
    fn cli_header_uses_title_under_comment_meta_and_path() {
        let source = "* COMMENT meta\n#+title: Visible document title\n* Body\nDetails.\n";
        let preview = render_document(source, Path::new("/tmp/example.org"), 76, false);
        assert!(preview.starts_with("Visible document title\n/tmp/example.org\n\n"));
        assert!(!preview.contains("COMMENT meta"));
    }

    #[test]
    fn link_descriptions_render_inline_markup_before_link_color() {
        let source = "* Test\n[[file:x][=Readout::decode=]]\n";
        let preview = render(source, 80, true);
        assert!(preview.contains("\x1b[1;4;38;2;81;175;239mReadout::decode\x1b[0m"));
        assert!(!preview.contains("=Readout::decode="));
    }

    #[test]
    fn folding_hides_only_the_selected_outline_subtree() {
        let source = "* First\nFirst body.\n** Child\nChild body.\n* Second\nSecond body.\n";
        let folded = HashSet::from([0]);
        let view = render_view(source, 76, false, &folded, false);
        assert!(view.text.contains("◉ First ⤷"));
        assert!(!view.text.contains("First body."));
        assert!(!view.text.contains("Child body."));
        assert!(view.text.contains("◉ Second"));
        assert_eq!(view.headings.len(), 2);
        assert_eq!(view.headings[0].offset, 0);
        assert_eq!(view.headings[1].title, "Second");
    }

    #[test]
    fn interactive_rows_keep_source_lines_through_wrapping_and_hidden_metadata() {
        let source = "* Parent\n#+title: hidden\nA long line with enough words to wrap across several display rows.\n** Child\nBody.\n\n";
        let view = render_view(source, 24, false, &HashSet::new(), true);
        let rows: Vec<_> = view.text.lines().collect();
        assert_eq!(view.source_lines.len(), rows.len());
        let child = view
            .headings
            .iter()
            .find(|heading| heading.title == "Child")
            .unwrap();
        assert_eq!(view.source_lines[child.row], Some(4));
        let wrapped = view
            .source_lines
            .iter()
            .filter(|line| **line == Some(3))
            .count();
        assert!(wrapped > 1);
        assert!(!view.source_lines.contains(&Some(2)));
    }
}
