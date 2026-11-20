use super::super::{highlight::highlight_lines, paint_syntax};
use super::*;
use crate::faces;
use crate::tui::canvas::Canvas;
use crate::tui::theme::parse_faces_file;
use std::path::Path;

fn highlight_chunk(source: &[u8], path: &Path, first: usize, last: usize) -> Option<SyntaxChunk> {
    let chunk = highlight_lines(source, path, first, last, true)?.typed?;
    // Rows of the chunk before `first` are not part of the request.
    let skip = (first - 1) % super::super::CHUNK;
    Some(SyntaxChunk {
        rows: chunk.rows[skip..skip + (last - first + 1)].to_vec(),
        ..chunk
    })
}
use bat::{
    Input, PrettyPrinter,
    line_range::{LineRange, LineRanges},
};

fn foregrounds(text: &str) -> Vec<Option<[u8; 3]>> {
    let mut result = Vec::new();
    let mut color = None;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            let mut codes = String::new();
            for code in chars.by_ref() {
                if code == 'm' {
                    break;
                }
                codes.push(code);
            }
            if codes.split(';').any(|part| part == "0") {
                color = None;
            }
            let parts: Vec<_> = codes.split(';').collect();
            for index in 0..parts.len().saturating_sub(4) {
                if parts[index] == "38" && parts[index + 1] == "2" {
                    color = Some([
                        parts[index + 2].parse().unwrap(),
                        parts[index + 3].parse().unwrap(),
                        parts[index + 4].parse().unwrap(),
                    ]);
                }
            }
        } else if ch != '\n' && ch != '\r' {
            result.push(color);
        }
    }
    result
}

#[test]
fn rust_chunk_has_source_byte_spans_and_state_from_earlier_lines() {
    let source = b"/* open\ncomment */ fn main() {\n    let answer = 42;\n}\n";
    let rows = highlight_chunk(source, Path::new("source.rs"), 2, 3).unwrap();
    assert_eq!(rows.rows.len(), 2);
    let second = rows.row(0).unwrap().runs;
    assert_eq!(second.first().unwrap().start, 0);
    assert_eq!(
        second.last().unwrap().end as usize,
        "comment */ fn main() {".len()
    );
    assert!(second.iter().any(|run| run.face != 0));
}

#[test]
fn unicode_row_preserves_syntax_state_but_uses_bat_styled_row() {
    let rows = highlight_chunk("// →\nfn main() {}\n".as_bytes(), Path::new("x.rs"), 1, 2).unwrap();
    assert!(rows.row(0).is_none());
    assert!(rows.row(1).is_some());
}

#[test]
fn rust_foregrounds_match_bats_ansi_reference() {
    let (themes, problems) = parse_faces_file("[themes.nord]\nsyntax-theme = \"Nord\"\n");
    assert!(problems.is_empty());
    faces::activate(&[&themes.themes["nord"]]);
    let source = b"let answer = 42;\n";
    let path = Path::new("source.rs");
    let typed = highlight_chunk(source, path, 1, 1).unwrap();
    let mut canvas = Canvas::new(80, 1);
    let end = canvas.text(0, 0, "let answer = 42;", 80);
    paint_syntax(&mut canvas, 0, end, typed.row(0).unwrap(), None);
    let mut encoded = Vec::new();
    canvas.encode(&canvas.row(0)[..end], &mut None, &mut encoded);
    let rendered = &String::from_utf8(encoded).unwrap();
    let mut bat = PrettyPrinter::new();
    bat.line_numbers(false)
        .grid(false)
        .header(false)
        .snip(false)
        .theme("Nord")
        .input(Input::from_bytes(source).name(path))
        .line_ranges(LineRanges::from(vec![LineRange::new(1, 1)]))
        .term_width(80);
    let mut bat_row = String::new();
    bat.print_with_writer(Some(&mut bat_row)).unwrap();
    assert_eq!(
        pere_text::strip_ansi(rendered),
        pere_text::strip_ansi(bat_row.trim_end_matches('\n'))
    );
    assert_eq!(foregrounds(rendered), foregrounds(&bat_row));
    faces::activate(&[]);
}
