//! Typed syntax runs produced off the interaction path. Bat and this adapter
//! use the same embedded syntax set and dark default theme; bat's ANSI rows
//! remain the display fallback until a row can be shaped into cells.

use std::{collections::HashMap, path::Path};

use bat::{assets::HighlightingAssets, SyntaxMapping};
use ov_render::Face;
use syntect::{easy::HighlightLines, highlighting::FontStyle};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub(super) struct SyntaxRun {
    pub start: u32,
    pub end: u32,
    pub face: u16,
}

#[derive(Clone, Copy)]
pub(super) struct SyntaxRow<'a> {
    pub runs: &'a [SyntaxRun],
    pub faces: &'a [Face],
    pub colors: &'a [[u8; 3]],
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct StyleKey {
    foreground: Option<[u8; 3]>,
    attrs: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RowRuns {
    first: u32,
    len: u32,
}

const _: () = assert!(std::mem::size_of::<SyntaxRun>() == 12);
const _: () = assert!(std::mem::size_of::<RowRuns>() == 8);

/// One dense run arena and a compact row index. A sentinel marks rows whose
/// display shaping still belongs to the legacy renderer.
#[derive(Debug)]
pub(super) struct SyntaxChunk {
    rows: Vec<RowRuns>,
    runs: Vec<SyntaxRun>,
    faces: Vec<Face>,
    colors: Vec<[u8; 3]>,
}

impl SyntaxChunk {
    pub(super) fn row(&self, offset: usize) -> Option<SyntaxRow<'_>> {
        let row = self.rows.get(offset)?;
        if row.len == u32::MAX {
            return None;
        }
        Some(SyntaxRow {
            runs: self
                .runs
                .get(row.first as usize..(row.first + row.len) as usize)?,
            faces: &self.faces,
            colors: &self.colors,
        })
    }
}

/// Return rows for one requested chunk. Earlier lines are parsed to retain
/// language state; their style runs are never allocated. The caller bounds
/// this work and catches syntax-engine panics in its background worker.
pub(super) fn highlight_chunk(
    source: &[u8],
    path: &Path,
    first: usize,
    last: usize,
) -> Option<SyntaxChunk> {
    // Bat's bundled JavaScript grammar has triggered an unsupported Oniguruma
    // subroutine-call panic for .mjs in this environment. Leave those rows on
    // the guarded ANSI/plain fallback until the grammar is replaced.
    if path.extension().is_some_and(|extension| extension == "mjs") {
        return None;
    }
    let assets = HighlightingAssets::from_binary();
    let syntax = assets
        .get_syntax_for_path(path, &SyntaxMapping::default())
        .ok()?;
    let theme = assets.get_theme("");
    let mut highlighter = HighlightLines::new(syntax.syntax, theme);
    let source = String::from_utf8_lossy(source);
    let mut rows = Vec::with_capacity(last.saturating_sub(first).saturating_add(1));
    let mut runs: Vec<SyntaxRun> = Vec::new();
    let mut faces = vec![Face {
        fg: Face::DEFAULT_COLOR,
        bg: Face::DEFAULT_COLOR,
        attrs: 0,
    }];
    let mut colors = vec![[0, 0, 0], [255, 255, 255]];
    let mut face_ids: HashMap<StyleKey, u16> = HashMap::new();
    for (index, line) in source.split_inclusive('\n').enumerate() {
        let number = index + 1;
        if number > last {
            break;
        }
        let too_long = line.len() > 16 * 1024;
        let highlighted = highlighter
            .highlight_line(if too_long { "\n" } else { line }, syntax.syntax_set)
            .ok()?;
        if number < first {
            continue;
        }
        let visible = line.trim_end_matches(['\r', '\n']);
        if too_long || !visible.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
            rows.push(RowRuns {
                first: 0,
                len: u32::MAX,
            });
            continue;
        }
        let first_run = runs.len();
        let mut start = 0;
        for (style, text) in highlighted {
            let end = (start + text.len()).min(visible.len());
            if start < end {
                let mut attrs = 0;
                if style.font_style.contains(FontStyle::BOLD) {
                    attrs |= Face::BOLD;
                }
                if style.font_style.contains(FontStyle::UNDERLINE) {
                    attrs |= Face::UNDERLINE;
                }
                let foreground = (style.foreground.a != 1).then_some([
                    style.foreground.r,
                    style.foreground.g,
                    style.foreground.b,
                ]);
                let key = StyleKey { foreground, attrs };
                let face = if let Some(&face) = face_ids.get(&key) {
                    face
                } else {
                    let face = u16::try_from(faces.len()).ok()?;
                    let fg = if let Some(color) = foreground {
                        let id = u16::try_from(colors.len()).ok()?;
                        colors.push(color);
                        id
                    } else {
                        Face::DEFAULT_COLOR
                    };
                    faces.push(Face {
                        fg,
                        bg: Face::DEFAULT_COLOR,
                        attrs,
                    });
                    face_ids.insert(key, face);
                    face
                };
                let run = SyntaxRun {
                    start: start as u32,
                    end: end as u32,
                    face,
                };
                let within_row = runs.len() > first_run;
                if let Some(previous) = runs.last_mut().filter(|previous| {
                    within_row && previous.end == run.start && previous.face == run.face
                }) {
                    previous.end = run.end;
                } else {
                    runs.push(run);
                }
            }
            start += text.len();
        }
        rows.push(RowRuns {
            first: first_run as u32,
            len: (runs.len() - first_run) as u32,
        });
    }
    Some(SyntaxChunk {
        rows,
        runs,
        faces,
        colors,
    })
}

#[cfg(test)]
mod tests {
    use super::super::cell_row::{CellRowScratch, RowEffects};
    use super::*;
    use bat::{
        line_range::{LineRange, LineRanges},
        Input, PrettyPrinter,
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
    fn unicode_row_preserves_syntax_state_but_uses_legacy_display() {
        let rows =
            highlight_chunk("// →\nfn main() {}\n".as_bytes(), Path::new("x.rs"), 1, 2).unwrap();
        assert!(rows.row(0).is_none());
        assert!(rows.row(1).is_some());
    }

    #[test]
    fn mjs_avoids_the_known_syntect_grammar_failure() {
        assert!(highlight_chunk(b"export const x = 1;\n", Path::new("x.mjs"), 1, 1).is_none());
    }

    #[test]
    fn rust_foregrounds_match_bats_ansi_reference() {
        let source = b"let answer = 42;\n";
        let path = Path::new("source.rs");
        let typed = highlight_chunk(source, path, 1, 1).unwrap();
        let mut cells = CellRowScratch::with_width(80);
        let rendered = cells
            .render(source, 80, RowEffects::default(), typed.row(0))
            .unwrap();
        let mut bat = PrettyPrinter::new();
        bat.line_numbers(false)
            .grid(false)
            .header(false)
            .snip(false)
            .input(Input::from_bytes(source).name(path))
            .line_ranges(LineRanges::from(vec![LineRange::new(1, 1)]))
            .term_width(80);
        let mut legacy = String::new();
        bat.print_with_writer(Some(&mut legacy)).unwrap();
        assert_eq!(
            crate::tui::strip_ansi(rendered),
            crate::tui::strip_ansi(legacy.trim_end_matches('\n'))
        );
        assert_eq!(foregrounds(rendered), foregrounds(&legacy));
    }
}
