//! A buffer's generated text: copies of file text that the buffer shows in
//! another place, such as an Org card's `Title:`, `Groups:` and
//! `Depends on:` rows (window plan, =decision-buffer-text=). The copies are
//! the buffer's own text, after the file's bytes in the prepared text, so a
//! position on a rendered row names that row and never the raw line it
//! copies. Each copy keeps the file position it came from as an origin, for
//! editor handoff only.

use super::structure::{PropertySpan, TitleSpan};
use super::OutlineDocument;
use std::ops::Range;

/// One copied row: where it sits in the prepared text and the body bytes
/// it copies.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Copy {
    prepared: Range<usize>,
    body: Range<usize>,
}

/// Which generated row a byte is on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    Title,
    State,
    Groups,
    DependsOn,
}

/// A place on a generated row that survives a new preparation: the row and
/// the byte offset from its start, or from its value's start when `value`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Slot {
    row: Row,
    value: bool,
    offset: usize,
}

/// The generated region of a prepared text: a newline the file does not
/// hold, then each copied row followed by a newline.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Region {
    /// Where the region starts: the end of the file's bytes.
    start: usize,
    copies: Vec<Copy>,
    title: Option<TitleSpan>,
    state: Option<(usize, usize)>,
    groups: Option<PropertySpan>,
    depends_on: Option<PropertySpan>,
}

/// A region and the text it adds after the body.
pub(super) struct Built {
    pub(super) region: Region,
    pub(super) tail: String,
}

impl Region {
    /// The region of a prepared `document` whose structure is ready, or
    /// `None` when it shows no generated rows. An Org file's title shows
    /// unless the first heading already holds it (ignoring case); a card's
    /// state shows with the title, and its `GROUPS` and `DEPENDS_ON` rows
    /// show when present.
    pub(super) fn build(document: &OutlineDocument) -> Option<Built> {
        let card = document.card_metadata();
        let real = |span: &PropertySpan| span.key.0 > 0;
        let title = document
            .mode()
            .org_source()
            .then(|| document.structure().title_span())
            .flatten()
            .filter(|_| distinct(document));
        let state = title
            .and(card.and_then(|card| card.state_span))
            .filter(real);
        let groups = card.and_then(|card| card.groups_span).filter(real);
        let depends_on = card.and_then(|card| card.depends_on_span).filter(real);
        if title.is_none() && groups.is_none() && depends_on.is_none() {
            return None;
        }
        let body: &str = document;
        let start = body.len();
        let mut tail = String::from("\n");
        let mut region = Region {
            start,
            ..Region::default()
        };
        let mut copy = |from: usize, to: usize| {
            let at = start + tail.len();
            tail.push_str(&body[from..to]);
            tail.push('\n');
            region.copies.push(Copy {
                prepared: at..at + to - from,
                body: from..to,
            });
            at as isize - from as isize
        };
        let shift = |(from, to): (usize, usize), by: isize| {
            ((from as isize + by) as usize, (to as isize + by) as usize)
        };
        if let Some(span) = title {
            let by = copy(span.key.0 - 2, span.value.1);
            region.title = Some(TitleSpan {
                key: shift(span.key, by),
                value: shift(span.value, by),
            });
        }
        if let Some(span) = state {
            let by = copy(span.value.0, span.value.1);
            region.state = Some(shift(span.value, by));
        }
        let mut property = |span: PropertySpan| {
            let by = copy(span.key.0 - 1, span.value.1);
            PropertySpan {
                key: shift(span.key, by),
                value: shift(span.value, by),
            }
        };
        region.groups = groups.map(&mut property);
        region.depends_on = depends_on.map(&mut property);
        Some(Built { region, tail })
    }

    /// The prepared range of each copied row, with the body range it copies.
    pub(super) fn copies(&self) -> impl Iterator<Item = (Range<usize>, Range<usize>)> + '_ {
        self.copies
            .iter()
            .map(|copy| (copy.prepared.clone(), copy.body.clone()))
    }

    /// The title row's keyword and value, in prepared coordinates.
    pub(crate) fn title(&self) -> Option<TitleSpan> {
        self.title
    }
    /// The card state's value, shown on the title row.
    pub(crate) fn state(&self) -> Option<(usize, usize)> {
        self.state
    }
    /// The `GROUPS` row's key and value.
    pub(crate) fn groups(&self) -> Option<PropertySpan> {
        self.groups
    }
    /// The `DEPENDS_ON` row's key and value.
    pub(crate) fn depends_on(&self) -> Option<PropertySpan> {
        self.depends_on
    }

    /// Whether prepared `byte` lies in the region (its end included).
    pub(crate) fn contains(&self, byte: usize) -> bool {
        byte > self.start
    }

    /// The copy of body `byte` in the region: a byte inside a copied range,
    /// or its end with `after`.
    pub(crate) fn twin(&self, byte: usize, after: bool) -> Option<usize> {
        self.copies.iter().find_map(|copy| {
            (copy.body.contains(&byte) || (after && byte == copy.body.end))
                .then(|| copy.prepared.start + byte - copy.body.start)
        })
    }

    /// The body byte that region `byte` copies: inside a copied range or at
    /// its end.
    pub(crate) fn body_byte(&self, byte: usize) -> Option<usize> {
        self.copy_at(byte)
            .map(|copy| copy.body.start + byte - copy.prepared.start)
    }

    /// Each row's copied range and where its value starts.
    fn rows(&self) -> impl Iterator<Item = (Row, Range<usize>, usize)> {
        let title = self
            .title
            .map(|span| (Row::Title, span.key.0 - 2..span.value.1, span.value.0));
        let state = self.state.map(|(from, to)| (Row::State, from..to, from));
        let property = |row, span: Option<PropertySpan>| {
            span.map(|span| (row, span.key.0 - 1..span.value.1, span.value.0))
        };
        [
            title,
            state,
            property(Row::Groups, self.groups),
            property(Row::DependsOn, self.depends_on),
        ]
        .into_iter()
        .flatten()
    }

    /// Where region `byte` is on its row, to find the same place in another
    /// preparation's region.
    pub(crate) fn slot(&self, byte: usize) -> Option<Slot> {
        let (row, range, value) = self
            .rows()
            .find(|(_, range, _)| range.start <= byte && byte <= range.end)?;
        Some(if byte >= value {
            Slot {
                row,
                value: true,
                offset: byte - value,
            }
        } else {
            Slot {
                row,
                value: false,
                offset: byte - range.start,
            }
        })
    }

    /// The byte at `slot` on the same row of this region, clamped to the
    /// row's length and moved back to a character boundary of `text`, the
    /// prepared text holding this region.
    pub(crate) fn place(&self, slot: Slot, text: &str) -> Option<usize> {
        let (_, range, value) = self.rows().find(|(row, _, _)| *row == slot.row)?;
        let mut byte = if slot.value {
            value + slot.offset
        } else {
            range.start + slot.offset
        }
        .min(range.end);
        while !text.is_char_boundary(byte) {
            byte -= 1;
        }
        Some(byte)
    }

    fn copy_at(&self, byte: usize) -> Option<&Copy> {
        self.copies
            .iter()
            .find(|copy| copy.prepared.start <= byte && byte <= copy.prepared.end)
    }
}

/// Whether the document's title says something its first heading does not:
/// both in their display form, prepared once with the document's structure.
pub(crate) fn distinct(document: &OutlineDocument) -> bool {
    let structure = document.structure();
    let Some(title) = structure.title_label().filter(|title| !title.is_empty()) else {
        return false;
    };
    structure
        .headings
        .iter()
        .find(|heading| !heading.metadata)
        .is_none_or(|first| !first.title.to_lowercase().contains(&title.to_lowercase()))
}

#[cfg(test)]
mod tests;
