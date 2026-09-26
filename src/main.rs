//! Read-only terminal preview for Org cards and linked documents.

use orgize::{
    ast::{Clock, Drawer, Headline, Keyword, PropertyDrawer},
    rowan::ast::AstNode,
    ParseConfig, SyntaxKind,
};
use std::io::{self, Write};
use std::{collections::BTreeMap, env, fs, process, time::Instant};

type Range = (usize, usize);
type Replacement = (usize, usize, String);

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
        "DONE" => "\x1b[1;38;2;34;139;34m",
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

fn visible_source(
    source: &str,
    color: bool,
) -> (
    Vec<Range>,
    BTreeMap<usize, (usize, String, Option<String>)>,
    Vec<Replacement>,
) {
    let config = ParseConfig {
        todo_keywords: (
            vec!["TODO".into(), "STARTED".into(), "WAITING".into()],
            vec!["DONE".into()],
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
                headings.insert(start, (headline.level(), title, keyword));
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
            let raw = node.to_string();
            let replacement = if node.kind() == SyntaxKind::LINK {
                link_labels(&raw, color)
            } else if raw.len() >= 2 {
                raw[1..raw.len() - 1].to_owned()
            } else {
                raw.clone()
            };
            if !raw.contains('\n') {
                inline.push((range.start().into(), range.end().into(), replacement));
            }
        }
    }
    excluded.sort_unstable();
    inline.sort_unstable_by_key(|(start, end, _)| (*start, usize::MAX - *end));
    (excluded, headings, inline)
}

fn link_labels(line: &str, color: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("]]") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let link = &after[..end];
        if let Some((target, label)) = link.split_once("][") {
            if color {
                out.push_str("\x1b[1;4;38;2;81;175;239m");
            }
            out.push_str(label);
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
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

fn inline_text(line: &str, offset: usize, replacements: &[Replacement]) -> String {
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    for (start, end, replacement) in replacements {
        if *start < offset + cursor || *end > offset + line.len() || *start < offset {
            continue;
        }
        out.push_str(&line[cursor..start - offset]);
        out.push_str(replacement);
        cursor = end - offset;
    }
    out.push_str(&line[cursor..]);
    out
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
            count += 1;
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
) {
    for piece in wrap_line(text, width, preserve) {
        if color && !style.is_empty() {
            out.push_str(style);
            out.push_str(&piece);
            out.push_str("\x1b[0m");
        } else {
            out.push_str(&piece);
        }
        out.push('\n');
    }
}

fn flush_paragraph(out: &mut String, paragraph: &mut String, width: usize) {
    if !paragraph.is_empty() {
        push_formatted(out, paragraph, width, false, false, "");
        paragraph.clear();
    }
}

fn render(source: &str, width: usize, color: bool) -> String {
    let (excluded, headings, inline) = visible_source(source, color);
    let mut out = String::new();
    let mut offset = 0;
    let mut blank_count = 0;
    let mut code = false;
    let mut paragraph = String::new();
    let mut current_level = 0;
    for raw in source.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let line_end = offset + raw.len();
        let hidden = excluded
            .iter()
            .any(|(start, end)| *start < line_end && *end > offset);
        if hidden {
            flush_paragraph(&mut out, &mut paragraph, width);
            offset = line_end;
            continue;
        }
        let mut style = "";
        let is_heading = headings.contains_key(&offset);
        let (text, preserve) = if let Some((level, title, keyword)) = headings.get(&offset) {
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
            headline.push_str(title);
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
                prettify_list_bullet(inline_text(line, offset, &inline), color),
                false,
            )
        };
        if text.trim().is_empty() {
            flush_paragraph(&mut out, &mut paragraph, width);
            blank_count += 1;
            if blank_count <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_count = 0;
            let normal_paragraph = style.is_empty()
                && !preserve
                && !text.starts_with(' ')
                && !text.starts_with("– ")
                && !text.starts_with("➤ ")
                && !text.starts_with("• ")
                && !text.starts_with('|');
            if normal_paragraph {
                if paragraph.is_empty() {
                    paragraph.push_str(&" ".repeat(current_level + 1));
                } else {
                    paragraph.push(' ');
                }
                paragraph.push_str(text.trim());
            } else {
                flush_paragraph(&mut out, &mut paragraph, width);
                let indented = if is_heading {
                    text
                } else {
                    " ".repeat(current_level + 1) + &text
                };
                push_formatted(&mut out, &indented, width, preserve, color, style);
            }
        }
        offset = line_end;
    }
    flush_paragraph(&mut out, &mut paragraph, width);
    out.trim_end_matches('\n').to_owned() + "\n"
}

fn main() {
    let mut args = env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: c-org-preview FILE [--width N] [--plain] [--bench N]");
        process::exit(2);
    };
    let mut width = env::var("FZF_PREVIEW_COLUMNS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map(|columns| columns.saturating_sub(4))
        .unwrap_or(76);
    let mut color = true;
    let mut bench = 0;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--width" => width = args.next().and_then(|n| n.parse().ok()).unwrap_or(76),
            "--plain" => color = false,
            "--bench" => bench = args.next().and_then(|n| n.parse().ok()).unwrap_or(1000),
            _ => {
                eprintln!("unknown argument: {arg}");
                process::exit(2);
            }
        }
    }
    width = width.clamp(40, 120);
    let source = fs::read_to_string(&path).unwrap_or_else(|error| {
        eprintln!("{path}: {error}");
        process::exit(1);
    });
    if bench > 0 {
        let start = Instant::now();
        for _ in 0..bench {
            let _ = render(&source, width, false);
        }
        eprintln!(
            "{} renders in {:.3} ms",
            bench,
            start.elapsed().as_secs_f64() * 1000.0
        );
    } else {
        if let Err(error) = io::stdout().write_all(render(&source, width, color).as_bytes()) {
            if error.kind() != io::ErrorKind::BrokenPipe {
                eprintln!("failed to write preview: {error}");
                process::exit(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::render;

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
}
