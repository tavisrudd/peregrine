//! Typed syntax runs produced off the interaction path. Bat and this adapter
//! use the same embedded syntax set and dark default theme. Printable ASCII
//! rows are drawn from these runs; other rows are drawn from bat's styled
//! rows, which the canvas decodes.

use std::collections::HashMap;

use ov_render::Face;
use syntect::highlighting::{FontStyle, Style};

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

/// One dense run arena and a compact row index. A sentinel marks rows drawn
/// from bat's styled rows instead.
#[derive(Debug)]
pub(super) struct SyntaxChunk {
    rows: Vec<RowRuns>,
    runs: Vec<SyntaxRun>,
    faces: Vec<Face>,
    colors: Vec<[u8; 3]>,
}

impl SyntaxChunk {
    /// Preserve typed readiness whenever partial ANSI chunk coverage is merged.
    pub(super) fn merge_rows(
        previous: Option<&Self>,
        next: Option<&Self>,
        offsets: &[usize],
        rows: usize,
    ) -> Self {
        let mut builder = TypedChunkBuilder::new(rows);
        for offset in 0..rows {
            let row = if offsets.contains(&offset) {
                next.and_then(|chunk| chunk.row(offset))
            } else {
                previous.and_then(|chunk| chunk.row(offset))
            };
            if let Some(row) = row {
                builder.push_prepared(row);
            } else {
                builder.skip_row();
            }
        }
        builder.finish()
    }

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

/// Collects the typed rows of one chunk from the syntect regions the
/// highlight worker already computed for its ANSI rows, so both displays
/// always agree.
pub(super) struct TypedChunkBuilder {
    rows: Vec<RowRuns>,
    runs: Vec<SyntaxRun>,
    faces: Vec<Face>,
    colors: Vec<[u8; 3]>,
    face_ids: HashMap<StyleKey, u16>,
    failed: bool,
}

impl TypedChunkBuilder {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            rows: Vec::with_capacity(capacity),
            runs: Vec::new(),
            faces: vec![Face {
                fg: Face::DEFAULT_COLOR,
                bg: Face::DEFAULT_COLOR,
                attrs: 0,
            }],
            colors: vec![[0, 0, 0], [255, 255, 255]],
            face_ids: HashMap::new(),
            failed: false,
        }
    }

    fn styled_row(&mut self) {
        self.rows.push(RowRuns {
            first: 0,
            len: u32::MAX,
        });
    }

    /// A row outside a requested viewport has no typed runs yet.
    pub(super) fn skip_row(&mut self) {
        self.styled_row();
    }

    /// Add one source line. Rows that are too long for highlighting or not
    /// printable ASCII show bat's styled rows instead.
    pub(super) fn push_line(&mut self, line: &str, regions: &[(Style, &str)], too_long: bool) {
        let visible = line.trim_end_matches(['\r', '\n']);
        if self.failed || too_long || !visible.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
            self.styled_row();
            return;
        }
        let first_run = self.runs.len();
        let mut start = 0;
        for (style, text) in regions {
            let end = (start + text.len()).min(visible.len());
            if start < end {
                let Some(face) = self.face(*style) else {
                    self.failed = true;
                    self.runs.truncate(first_run);
                    self.styled_row();
                    return;
                };
                let run = SyntaxRun {
                    start: start as u32,
                    end: end as u32,
                    face,
                };
                let within_row = self.runs.len() > first_run;
                if let Some(previous) = self.runs.last_mut().filter(|previous| {
                    within_row && previous.end == run.start && previous.face == run.face
                }) {
                    previous.end = run.end;
                } else {
                    self.runs.push(run);
                }
            }
            start += text.len();
        }
        self.rows.push(RowRuns {
            first: first_run as u32,
            len: (self.runs.len() - first_run) as u32,
        });
    }

    fn face(&mut self, style: Style) -> Option<u16> {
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
        self.insert_face(StyleKey { foreground, attrs })
    }

    fn insert_face(&mut self, key: StyleKey) -> Option<u16> {
        let StyleKey { foreground, attrs } = key;
        if let Some(&face) = self.face_ids.get(&key) {
            return Some(face);
        }
        let face = u16::try_from(self.faces.len()).ok()?;
        let fg = if let Some(color) = foreground {
            let id = u16::try_from(self.colors.len()).ok()?;
            self.colors.push(color);
            id
        } else {
            Face::DEFAULT_COLOR
        };
        self.faces.push(Face {
            fg,
            bg: Face::DEFAULT_COLOR,
            attrs,
        });
        self.face_ids.insert(key, face);
        Some(face)
    }

    fn push_prepared(&mut self, row: SyntaxRow<'_>) {
        let first = self.runs.len();
        for run in row.runs {
            let face = row.faces[run.face as usize];
            let foreground = (face.fg != Face::DEFAULT_COLOR).then(|| row.colors[face.fg as usize]);
            let Some(id) = self.insert_face(StyleKey {
                foreground,
                attrs: face.attrs,
            }) else {
                self.runs.truncate(first);
                self.skip_row();
                return;
            };
            self.runs.push(SyntaxRun { face: id, ..*run });
        }
        self.rows.push(RowRuns {
            first: first as u32,
            len: (self.runs.len() - first) as u32,
        });
    }

    pub(super) fn finish(self) -> SyntaxChunk {
        SyntaxChunk {
            rows: self.rows,
            runs: self.runs,
            faces: self.faces,
            colors: self.colors,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::highlight::highlight_lines;
    use super::*;
    use std::path::Path;

    fn highlight_chunk(
        source: &[u8],
        path: &Path,
        first: usize,
        last: usize,
    ) -> Option<SyntaxChunk> {
        let chunk = highlight_lines(source, path, first, last, true)?.typed?;
        // Rows of the chunk before `first` are not part of the request.
        let skip = (first - 1) % super::super::CHUNK;
        Some(SyntaxChunk {
            rows: chunk.rows[skip..skip + (last - first + 1)].to_vec(),
            ..chunk
        })
    }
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
    fn unicode_row_preserves_syntax_state_but_uses_bat_styled_row() {
        let rows =
            highlight_chunk("// →\nfn main() {}\n".as_bytes(), Path::new("x.rs"), 1, 2).unwrap();
        assert!(rows.row(0).is_none());
        assert!(rows.row(1).is_some());
    }

    #[test]
    fn rust_foregrounds_match_bats_ansi_reference() {
        let source = b"let answer = 42;\n";
        let path = Path::new("source.rs");
        let typed = highlight_chunk(source, path, 1, 1).unwrap();
        let mut canvas = crate::tui::canvas::Canvas::new(80, 1);
        let end = canvas.text(0, 0, "let answer = 42;", 80);
        super::super::paint_syntax(&mut canvas, 0, end, typed.row(0).unwrap(), None);
        let mut encoded = Vec::new();
        canvas.encode(&canvas.row(0)[..end], &mut None, &mut encoded);
        let rendered = &String::from_utf8(encoded).unwrap();
        let mut bat = PrettyPrinter::new();
        bat.line_numbers(false)
            .grid(false)
            .header(false)
            .snip(false)
            .input(Input::from_bytes(source).name(path))
            .line_ranges(LineRanges::from(vec![LineRange::new(1, 1)]))
            .term_width(80);
        let mut bat_row = String::new();
        bat.print_with_writer(Some(&mut bat_row)).unwrap();
        assert_eq!(
            crate::text::strip_ansi(rendered),
            crate::text::strip_ansi(bat_row.trim_end_matches('\n'))
        );
        assert_eq!(foregrounds(rendered), foregrounds(&bat_row));
    }
}
