//! Experimental, read-only terminal preview. Not wired into `c`.

use orgize::{
    ast::{Clock, Drawer, Headline, Keyword, PropertyDrawer},
    rowan::ast::AstNode,
    ParseConfig, SyntaxKind,
};
use std::io::{self, Write};
use std::{collections::BTreeMap, env, fs, process, time::Instant};

type Range = (usize, usize);
type Replacement = (usize, usize, String);

fn visible_source(
    source: &str,
) -> (
    Vec<Range>,
    BTreeMap<usize, (usize, String)>,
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
            if headline.level() == 1 && headline.title_raw().trim() == "meta" {
                excluded.push((start, end));
            } else {
                let title = headline.title_raw().trim().to_owned();
                let keyword = headline.todo_keyword().map(|word| word.to_string());
                let display = keyword.map_or(title.clone(), |word| format!("{word} {title}"));
                headings.insert(start, (headline.level(), display));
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
                link_labels(&raw)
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

fn link_labels(line: &str) -> String {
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
            out.push_str(label);
            out.push_str(" (<");
            out.push_str(target);
            out.push_str(">)");
        } else {
            out.push_str(link);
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

fn wrap_line(line: &str, width: usize, preserve: bool) -> Vec<String> {
    if preserve || line.chars().count() <= width || line.trim_start().starts_with('|') {
        return vec![line.to_owned()];
    }
    let indent = line.chars().take_while(|c| *c == ' ').count();
    let hanging = if line.trim_start().starts_with("- ") {
        2
    } else {
        0
    };
    let prefix = " ".repeat((indent + hanging).min(width / 3));
    let mut out = Vec::new();
    let mut current = String::new();
    for word in line.split_whitespace() {
        if current.chars().count() + word.chars().count() + 1 > width && !current.is_empty() {
            out.push(current);
            current = prefix.clone();
        }
        if !current.is_empty() && current != prefix {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.trim().is_empty() {
        out.push(current);
    }
    out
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
    let (excluded, headings, inline) = visible_source(source);
    let mut out = String::new();
    let mut offset = 0;
    let mut blank_count = 0;
    let mut code = false;
    let mut paragraph = String::new();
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
        let (text, preserve) = if let Some((level, title)) = headings.get(&offset) {
            style = if *level == 1 {
                "\x1b[1;36m"
            } else {
                "\x1b[1;34m"
            };
            (
                format!("{}{}", "  ".repeat(level.saturating_sub(1)), title),
                true,
            )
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
            (inline_text(line, offset, &inline), false)
        };
        if text.trim_start().starts_with("- [") && style.is_empty() {
            style = if text.contains("[X]") {
                "\x1b[32m"
            } else {
                "\x1b[33m"
            };
        }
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
                && !text.starts_with("- ")
                && !text.starts_with("+ ")
                && !text.starts_with('|');
            if normal_paragraph {
                if !paragraph.is_empty() {
                    paragraph.push(' ');
                }
                paragraph.push_str(text.trim());
            } else {
                flush_paragraph(&mut out, &mut paragraph, width);
                push_formatted(&mut out, &text, width, preserve, color, style);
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
        eprintln!("usage: c-org-preview-spike FILE [--width N] [--plain] [--bench N]");
        process::exit(2);
    };
    let mut width = 76;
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
        assert!(preview.contains("- [ ] Keep checklist"));
        assert!(preview.contains("Bold claim and inline code."));
        assert!(preview.contains("linked note (<file-rev:abc:~/src/x.org>)"));
        assert!(preview.contains("  | :PROPERTIES:"));
        assert!(preview.contains("  | #+title: literal code"));
        assert!(!preview.contains("hidden-id"));
        assert!(!preview.contains("Secret bookkeeping"));
        assert!(!preview.contains("CLOCK:"));
        assert!(!preview.contains("Hidden title"));
    }
}
