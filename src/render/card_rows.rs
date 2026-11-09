//! A card document's `Groups:` and `Depends on:` rows, presented from the
//! meta drawer's own bytes: the label is the property key shown with
//! changed case and punctuation, one replacement run per changed character,
//! and the value is copied as typed, so every glyph on the rows is a stop
//! with an exact source byte. Only real card IDs are links. Both renderers
//! write the rows first, through [`write`], so plain output, the viewer and
//! the reference renderer share them.

use super::faces;
use super::provenance::{self, Kind, Run};
use super::Drawn;
use crate::document::structure::{is_card_id, CardMetadata, PropertySpan};
use unicode_width::UnicodeWidthChar;

/// The meta drawer properties a render presents as card rows, in row order
/// (`GROUPS`, then `DEPENDS_ON`). Byte ranges are in the rendered source.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CardRows {
    fields: [Option<PropertySpan>; 2],
}

impl CardRows {
    /// The rows of `card` for a render of `source_len` bytes that starts at
    /// the document's first byte, or `None` when it shows none.
    pub(crate) fn of(card: &CardMetadata<'_>, source_len: usize) -> Option<Self> {
        let inside = |span: &PropertySpan| span.key.0 > 0 && span.value.1 <= source_len;
        let rows = Self {
            fields: [
                card.groups_span.filter(inside),
                card.depends_on_span.filter(inside),
            ],
        };
        rows.fields.iter().any(Option::is_some).then_some(rows)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Plain,
    Label,
    Link,
}

/// Where a displayed glyph comes from.
#[derive(Clone, Copy)]
enum Map {
    /// The source byte it copies.
    Copy(usize),
    /// The source syntax it stands for.
    Replace(usize, usize),
}

impl Map {
    fn source(self, ch: char) -> (usize, usize) {
        match self {
            Self::Copy(at) => (at, at + ch.len_utf8()),
            Self::Replace(from, to) => (from, to),
        }
    }
}

#[derive(Clone, Copy)]
struct Glyph {
    ch: char,
    style: Style,
    map: Map,
    /// The card ID a link starts with at this glyph.
    link: Option<(usize, usize)>,
    /// Trailing whitespace of its atom, dropped at a row break.
    trailing: bool,
}

impl Glyph {
    fn width(self) -> usize {
        self.ch.width().unwrap_or(0)
    }
}

/// One unbreakable piece of a row: the label with the gap after it, or a
/// value word with the separator after it.
#[derive(Clone, Copy)]
enum Atom {
    Label {
        key: (usize, usize),
        gap: (usize, usize),
    },
    Word {
        word: (usize, usize),
        id: bool,
        separator: (usize, usize),
        /// Spaces between two card IDs, shown as `, `.
        list: bool,
    },
}

/// Copied text: tabs and control characters show as a space standing for
/// their byte. Glyphs from byte `trailing` on are trailing whitespace.
fn copied(
    source: &str,
    (start, end): (usize, usize),
    style: Style,
    trailing: usize,
    visit: &mut impl FnMut(Glyph),
) {
    for (offset, ch) in source[start..end].char_indices() {
        let at = start + offset;
        let (ch, map) = if ch == '\t' || ch.is_control() {
            (' ', Map::Replace(at, at + ch.len_utf8()))
        } else {
            (ch, Map::Copy(at))
        };
        visit(Glyph {
            ch,
            style,
            map,
            link: None,
            trailing: at >= trailing,
        });
    }
}

impl Atom {
    fn glyphs(self, source: &str, mut visit: impl FnMut(Glyph)) {
        let glyph = |ch, style, map, trailing| Glyph {
            ch,
            style,
            map,
            link: None,
            trailing,
        };
        match self {
            Self::Label { key, gap } => {
                for (offset, ch) in source[key.0..key.1].char_indices() {
                    let at = key.0 + offset;
                    let shown = match ch {
                        '_' => ' ',
                        _ if offset == 0 => ch.to_ascii_uppercase(),
                        _ => ch.to_ascii_lowercase(),
                    };
                    let map = if shown == ch {
                        Map::Copy(at)
                    } else {
                        Map::Replace(at, at + ch.len_utf8())
                    };
                    visit(glyph(shown, Style::Label, map, false));
                }
                visit(glyph(':', Style::Label, Map::Copy(key.1), false));
                let map = if &source[gap.0..gap.1] == " " {
                    Map::Copy(gap.0)
                } else {
                    Map::Replace(gap.0, gap.1)
                };
                visit(glyph(' ', Style::Plain, map, true));
            }
            Self::Word {
                word,
                id,
                separator,
                list,
            } => {
                let style = if id { Style::Link } else { Style::Plain };
                let mut first = id;
                copied(source, word, style, usize::MAX, &mut |mut glyph| {
                    if first {
                        glyph.link = Some(word);
                        first = false;
                    }
                    visit(glyph);
                });
                if list {
                    let map = Map::Replace(separator.0, separator.1);
                    visit(glyph(',', Style::Plain, map, false));
                    visit(glyph(' ', Style::Plain, map, true));
                } else {
                    let text = &source[separator.0..separator.1];
                    let trailing = separator.0 + text.trim_end().len();
                    copied(source, separator, Style::Plain, trailing, &mut visit);
                }
            }
        }
    }

    /// Columns of its glyphs before the trailing whitespace.
    fn width(self, source: &str) -> usize {
        let mut width = 0;
        self.glyphs(source, |glyph| {
            if !glyph.trailing {
                width += glyph.width();
            }
        });
        width
    }

    /// Columns of its trailing whitespace.
    fn trailing_width(self, source: &str) -> usize {
        let mut width = 0;
        self.glyphs(source, |glyph| {
            if glyph.trailing {
                width += glyph.width();
            }
        });
        width
    }
}

fn separator(ch: char) -> bool {
    ch == ',' || ch.is_whitespace()
}

/// The value words of a property, each with the separator after it.
struct Words<'a> {
    source: &'a str,
    at: usize,
    end: usize,
}

impl Iterator for Words<'_> {
    type Item = Atom;
    fn next(&mut self) -> Option<Atom> {
        if self.at >= self.end {
            return None;
        }
        let text = &self.source[..self.end];
        let word_end = text[self.at..]
            .find(separator)
            .map_or(self.end, |n| self.at + n);
        let next = text[word_end..]
            .find(|ch: char| !separator(ch))
            .map_or(self.end, |n| word_end + n);
        let next_end = text[next..].find(separator).map_or(self.end, |n| next + n);
        let id = is_card_id(&text[self.at..word_end]);
        let atom = Atom::Word {
            word: (self.at, word_end),
            id,
            separator: (word_end, next),
            list: id
                && next < next_end
                && is_card_id(&text[next..next_end])
                && !text[word_end..next].contains(','),
        };
        self.at = next;
        Some(atom)
    }
}

/// The output a row writer appends to, with the face escapes it writes.
struct Rows<'a, const MAPPED: bool> {
    text: &'a mut String,
    runs: &'a mut Vec<Run>,
    drawn: &'a mut Vec<Drawn>,
    color: bool,
    label: &'static str,
    link: &'static str,
    continuation: &'static str,
    style: Style,
    column: usize,
    rows: usize,
}

impl<const MAPPED: bool> Rows<'_, MAPPED> {
    fn escape(&mut self, sequence: &str) {
        provenance::appearance_if::<MAPPED>(self.text, self.runs, sequence);
    }
    fn set_style(&mut self, style: Style, link: Option<(usize, usize)>) {
        if !self.color || (style == self.style && link.is_none()) {
            return;
        }
        if self.style != Style::Plain {
            self.escape("\x1b[0m");
        }
        match (style, link) {
            (Style::Plain, _) => {}
            (Style::Label, _) => self.escape(self.label),
            (Style::Link, Some((start, end))) => {
                self.drawn.push(Drawn::card(start, end));
                self.escape(self.link);
            }
            // A link cut by a row break goes on in the continuation face.
            (Style::Link, None) => self.escape(self.continuation),
        }
        self.style = style;
    }
    fn glyph(&mut self, glyph: Glyph) {
        self.set_style(glyph.style, glyph.link);
        let start = self.text.len();
        self.text.push(glyph.ch);
        self.column += glyph.width();
        if !MAPPED {
            return;
        }
        let rendered = start..self.text.len();
        match glyph.map {
            Map::Copy(at) => provenance::push(
                self.runs,
                Run {
                    kind: Kind::Copied,
                    rendered,
                    source: at..at + glyph.ch.len_utf8(),
                },
            ),
            Map::Replace(from, to) => {
                // The glyphs of one multi-glyph replacement share one run.
                if let Some(last) = self.runs.last_mut().filter(|last| {
                    last.kind == Kind::Replacement
                        && last.source == (from..to)
                        && last.rendered.end == start
                }) {
                    last.rendered.end = rendered.end;
                } else {
                    self.runs.push(Run {
                        kind: Kind::Replacement,
                        rendered,
                        source: from..to,
                    });
                }
            }
        }
    }
    /// Trailing whitespace a row break drops: hidden syntax at the break.
    fn drop_glyph(&mut self, glyph: Glyph) {
        let (from, to) = glyph.map.source(glyph.ch);
        provenance::hidden_if::<MAPPED>(self.runs, self.text.len(), from..to);
    }
    /// Ends the row; a face cut by the break opens again with the next glyph.
    fn end_row(&mut self) {
        if self.color && self.style != Style::Plain {
            self.escape("\x1b[0m");
        }
        self.style = Style::Plain;
        self.text.push('\n');
        self.rows += 1;
        self.column = 0;
    }
    fn indent(&mut self, columns: usize) {
        provenance::decoration_spaces_if::<MAPPED>(self.text, self.runs, columns);
        self.column = columns;
    }
}

/// Writes the card rows of `card` at the start of a render of `source`,
/// wrapped to `width` columns, and returns how many rows it wrote, at most
/// `row_limit`. Coloured rows draw the label in the document keyword face
/// and each card ID as a link, pushing its [`Drawn`] entry. Allocates
/// nothing beyond the output's own growth.
#[allow(clippy::too_many_arguments)] // The rows' input and the three output arenas.
pub(super) fn write<const MAPPED: bool>(
    card: Option<CardRows>,
    source: &str,
    theme: &'static faces::ResolvedTheme,
    color: bool,
    width: usize,
    row_limit: Option<usize>,
    text: &mut String,
    runs: &mut Vec<Run>,
    drawn: &mut Vec<Drawn>,
) -> usize {
    let Some(card) = card else {
        return 0;
    };
    let mut out = Rows::<MAPPED> {
        text,
        runs,
        drawn,
        color,
        label: theme.face(faces::ORG_DOCUMENT_INFO_KEYWORD).ansi,
        link: theme.face(faces::LINK).ansi,
        continuation: theme.link_continuation(),
        style: Style::Plain,
        column: 0,
        rows: 0,
    };
    let full = |rows: usize| row_limit.is_some_and(|limit| rows >= limit);
    // Set once a break would pass the row limit: nothing more is written, so
    // no row runs past the width instead.
    let mut stopped = false;
    for span in card.fields.into_iter().flatten() {
        if stopped || full(out.rows) {
            break;
        }
        let label = Atom::Label {
            key: span.key,
            gap: (span.key.1 + 1, span.value.0),
        };
        // The key's leading colon is hidden syntax at the label's start.
        provenance::hidden_if::<MAPPED>(out.runs, out.text.len(), span.key.0 - 1..span.key.0);
        label.glyphs(source, |glyph| {
            if glyph.trailing || stopped {
                return;
            }
            // A label wider than the whole row breaks between glyphs.
            if out.column > 0 && out.column + glyph.width() > width {
                if full(out.rows + 1) {
                    stopped = true;
                    return;
                }
                out.end_row();
            }
            out.glyph(glyph);
        });
        // Continuation rows hang under the value when the label leaves room.
        let hang = label.width(source) + label.trailing_width(source);
        let hang = if hang * 2 <= width { hang } else { 0 };
        let mut pending = label;
        let words = Words {
            source,
            at: span.value.0,
            end: span.value.1,
        };
        for atom in words {
            if stopped {
                break;
            }
            let needed = pending.trailing_width(source) + atom.width(source);
            if out.column > hang && out.column + needed > width {
                if full(out.rows + 1) {
                    stopped = true;
                    break;
                }
                pending.glyphs(source, |glyph| {
                    if glyph.trailing {
                        out.drop_glyph(glyph);
                    }
                });
                out.end_row();
                out.indent(hang);
            } else {
                pending.glyphs(source, |glyph| {
                    if glyph.trailing {
                        out.glyph(glyph);
                    }
                });
            }
            atom.glyphs(source, |glyph| {
                if glyph.trailing || stopped {
                    return;
                }
                // A word wider than a whole row breaks between glyphs.
                if out.column > hang && out.column + glyph.width() > width {
                    if full(out.rows + 1) {
                        stopped = true;
                        return;
                    }
                    out.end_row();
                    out.indent(hang);
                }
                out.glyph(glyph);
            });
            pending = atom;
        }
        // The value is trimmed, so only an empty value leaves a label's gap.
        if !stopped {
            pending.glyphs(source, |glyph| {
                if glyph.trailing {
                    out.glyph(glyph);
                }
            });
        }
        out.end_row();
    }
    out.rows
}

#[cfg(test)]
mod tests;
