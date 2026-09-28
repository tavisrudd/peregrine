//! Visible ASCII SourceView rows through ov-render, using prepared syntax
//! faces when available. Rows needing shaping or link effects retain the
//! guarded legacy display path.

use super::typed_syntax::SyntaxRow;
use ov_render::{
    BaseCell, Face, GlyphArenaId, OverlayLayer, OverlaySpan, PaintPlan, PaintScratch, StylePatch,
    StyledCell,
};

const FACES: [Face; 1] = [Face {
    fg: 0,
    bg: 0,
    attrs: 0,
}];
const SELECTED_BG: u16 = 1;
const SEARCH_SELECTED_BG: u16 = 2;
const MATCH_BG: u16 = 3;
const SELECTED_MATCH_BG: u16 = 4;
const WHITE: u16 = 1;

#[derive(Default)]
pub(super) struct CellRowScratch {
    base: Vec<BaseCell>,
    selected: Vec<OverlaySpan>,
    matches: Vec<OverlaySpan>,
    lower: Vec<u8>,
    needle: Vec<u8>,
    paint: PaintScratch,
    encoded: String,
}

impl CellRowScratch {
    pub(super) fn render(
        &mut self,
        raw: &[u8],
        width: usize,
        selected: bool,
        searching: bool,
        query: Option<&str>,
        syntax: Option<SyntaxRow<'_>>,
    ) -> Option<&str> {
        let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        // This adapter's glyph handle is a source-byte offset. Unicode,
        // tab expansion, and control replacement require a real shaped-row
        // map, so those inputs deliberately use the existing renderer.
        if !raw.iter().all(|byte| (b' '..=b'~').contains(byte))
            || query.is_some_and(|query| !query.is_ascii())
        {
            return None;
        }
        let shown = raw.len().min(width);
        let cells = if selected { width } else { shown };
        self.base.clear();
        if self.base.capacity() < cells {
            self.base.reserve(cells);
        }
        let mut run_index = 0;
        for index in 0..cells {
            if let Some(runs) = syntax.map(|row| row.runs) {
                while run_index < runs.len() && runs[run_index].end as usize <= index {
                    run_index += 1;
                }
            }
            let face = syntax
                .and_then(|row| row.runs.get(run_index))
                .filter(|run| run.start as usize <= index && index < run.end as usize)
                .map_or(0, |run| run.face);
            self.base.push(BaseCell {
                glyph: index as u32,
                arena: GlyphArenaId::from_parts(1, 1),
                face,
                flags: u16::from(index < shown),
            });
        }

        self.selected.clear();
        if selected && cells > 0 {
            self.selected.push(OverlaySpan {
                start: 0,
                end: cells as u32,
                style: StylePatch::background(if searching {
                    SEARCH_SELECTED_BG
                } else {
                    SELECTED_BG
                }),
            });
        }
        self.matches.clear();
        if let Some(query) = query.filter(|query| !query.is_empty()) {
            self.lower.clear();
            self.lower
                .extend(raw[..shown].iter().map(u8::to_ascii_lowercase));
            for token in query.split_whitespace() {
                self.needle.clear();
                self.needle
                    .extend(token.bytes().map(|byte| byte.to_ascii_lowercase()));
                if self.needle.is_empty() {
                    continue;
                }
                for (index, window) in self.lower.windows(self.needle.len()).enumerate() {
                    if window == self.needle {
                        self.matches.push(OverlaySpan {
                            start: index as u32,
                            end: (index + self.needle.len()) as u32,
                            style: StylePatch {
                                fg: WHITE,
                                bg: if selected {
                                    SELECTED_MATCH_BG
                                } else {
                                    MATCH_BG
                                },
                                mask: StylePatch::COLORS,
                                ..StylePatch::default()
                            },
                        });
                    }
                }
            }
            self.matches
                .sort_unstable_by_key(|span| (span.start, span.end));
            let mut write = 0;
            for read in 0..self.matches.len() {
                let span = self.matches[read];
                if write > 0 && span.start <= self.matches[write - 1].end {
                    self.matches[write - 1].end = self.matches[write - 1].end.max(span.end);
                } else {
                    self.matches[write] = span;
                    write += 1;
                }
            }
            self.matches.truncate(write);
        }

        let layers = [
            OverlayLayer {
                priority: 10,
                spans: &self.selected,
            },
            OverlayLayer {
                priority: 20,
                spans: &self.matches,
            },
        ];
        let faces = syntax.map_or(&FACES[..], |row| row.faces);
        let colors = syntax.map_or(&[[0, 0, 0], [255, 255, 255]][..], |row| row.colors);
        let plan = PaintPlan::new(&self.base, faces, &layers).ok()?;
        self.paint.prepare_capacity(cells, layers.len());
        let painted = self.paint.paint(&plan, 0..cells).ok()?;
        encode_row(raw, painted, colors, &mut self.encoded);
        Some(&self.encoded)
    }
}

fn encode_row(raw: &[u8], painted: &[StyledCell], colors: &[[u8; 3]], output: &mut String) {
    output.clear();
    let mut previous: Option<(u16, u16, u16)> = None;
    for cell in painted {
        let style = (cell.fg, cell.bg, cell.attrs);
        if previous != Some(style) {
            output.push_str("\x1b[0m");
            if cell.fg == WHITE {
                output.push_str("\x1b[38;2;255;255;255m");
            } else if let Some([r, g, b]) = colors
                .get(cell.fg as usize)
                .copied()
                .filter(|_| cell.fg > WHITE)
            {
                use std::fmt::Write as _;
                let _ = write!(output, "\x1b[38;2;{r};{g};{b}m");
            }
            if cell.attrs & 1 != 0 {
                output.push_str("\x1b[1m");
            }
            if cell.attrs & 2 != 0 {
                output.push_str("\x1b[4m");
            }
            match cell.bg {
                SELECTED_BG => output.push_str("\x1b[48;2;38;38;38m"),
                SEARCH_SELECTED_BG => output.push_str("\x1b[48;2;48;48;48m"),
                MATCH_BG => output.push_str("\x1b[48;2;54;54;54m"),
                SELECTED_MATCH_BG => output.push_str("\x1b[48;2;139;0;0m"),
                _ => {}
            }
            previous = Some(style);
        }
        output.push(if cell.flags & 1 != 0 {
            raw[cell.glyph as usize] as char
        } else {
            ' '
        });
    }
    output.push_str("\x1b[0m");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_plain_row_uses_cell_paint_and_keeps_selected_padding() {
        let mut row = CellRowScratch::default();
        let output = row
            .render(b"let apple = 1;\n", 20, true, false, None, None)
            .unwrap();
        assert!(output.contains("\x1b[48;2;38;38;38mlet apple = 1;"));
        assert_eq!(crate::tui::strip_ansi(output).len(), 20);
    }

    #[test]
    fn search_overlay_preserves_selected_background_outside_matches() {
        let mut row = CellRowScratch::default();
        let output = row
            .render(b"apple apple", 14, true, true, Some("apple"), None)
            .unwrap();
        assert_eq!(output.matches("\x1b[48;2;139;0;0m").count(), 2);
        assert!(output.contains("\x1b[48;2;48;48;48m"));
        assert_eq!(crate::tui::strip_ansi(output), "apple apple   ");
    }

    #[test]
    fn rows_needing_shaping_stay_on_legacy_path() {
        let mut row = CellRowScratch::default();
        assert!(row
            .render("a→b".as_bytes(), 20, false, false, None, None)
            .is_none());
        assert!(row.render(b"a\tb", 20, false, false, None, None).is_none());
    }
}
