//! A buffer's generated text: copies of file text that the buffer shows in
//! another place, such as an Org card's `Title:`, `Groups:` and
//! `Depends on:` rows (window plan, =decision-buffer-text=). The copies are
//! the buffer's own text, after the file's bytes in the prepared text, so a
//! position on a rendered row names that row and never the raw line it
//! copies. Each copy keeps the file position it came from as an origin, for
//! editor handoff only.

use super::structure::{PropertySpan, TitleSpan};
use super::{OutlineDocument, Projection};
use crate::document::OrgCapabilities as _;
use crate::resource::NavigationContext;
use std::{ops::Range, sync::Arc};

/// Immutable generated text and its optional filesystem navigation policy.
#[derive(Clone)]
pub(crate) struct GeneratedContent {
    pub(crate) projection: Projection<'static>,
    pub(crate) navigation: Option<Arc<NavigationContext>>,
}

impl From<Projection<'static>> for GeneratedContent {
    fn from(projection: Projection<'static>) -> Self {
        Self {
            projection,
            navigation: None,
        }
    }
}

/// Which generated row a copy feeds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    /// The `#+title:` line from its `#+`.
    Title,
    /// The card's `TODO_STATE` value, shown on the title row.
    State,
    /// The `:GROUPS:` line from its leading colon.
    Groups,
    /// The `:DEPENDS_ON:` line from its leading colon.
    DependsOn,
}

/// One copied row: where it sits in the prepared text, the body bytes it
/// copies, and its key and value in prepared coordinates (the state has an
/// empty key).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Copy {
    row: Row,
    pub(super) prepared: Range<usize>,
    pub(super) body: Range<usize>,
    key: (usize, usize),
    value: (usize, usize),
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
/// hold, then each copied row followed by a newline, in row order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Region {
    /// Where the region starts: the end of the file's bytes.
    start: usize,
    pub(super) copies: Vec<Copy>,
}

impl Region {
    /// The region of a prepared `document` whose structure is ready, with
    /// the text it adds after the body, or `None` when it shows no
    /// generated rows. An Org file's title shows
    /// unless the first heading already holds it (ignoring case); a card's
    /// state shows with the title, and its `GROUPS` and `DEPENDS_ON` rows
    /// show when present.
    pub(super) fn build(document: &OutlineDocument) -> Option<(Region, String)> {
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
        // Each row from its hidden syntax (`#+`, the key's colon) to its
        // value's end.
        let rows = [
            title.map(|span| (Row::Title, span.key.0 - 2, span.key, span.value)),
            state.map(|span| {
                (
                    Row::State,
                    span.value.0,
                    (span.value.0, span.value.0),
                    span.value,
                )
            }),
            groups.map(|span| (Row::Groups, span.key.0 - 1, span.key, span.value)),
            depends_on.map(|span| (Row::DependsOn, span.key.0 - 1, span.key, span.value)),
        ];
        if rows.iter().all(Option::is_none) {
            return None;
        }
        let body: &str = document;
        let start = body.len();
        let mut tail = String::from("\n");
        let mut copies = Vec::with_capacity(rows.len());
        for (row, from, key, value) in rows.into_iter().flatten() {
            let at = start + tail.len();
            tail.push_str(&body[from..value.1]);
            tail.push('\n');
            let shift = |(a, b): (usize, usize)| (a - from + at, b - from + at);
            copies.push(Copy {
                row,
                prepared: at..at + value.1 - from,
                body: from..value.1,
                key: shift(key),
                value: shift(value),
            });
        }
        Some((Region { start, copies }, tail))
    }

    fn row(&self, row: Row) -> Option<&Copy> {
        self.copies.iter().find(|copy| copy.row == row)
    }
    fn property(&self, row: Row) -> Option<PropertySpan> {
        self.row(row).map(|copy| PropertySpan {
            key: copy.key,
            value: copy.value,
        })
    }

    /// The title row's keyword and value, in prepared coordinates.
    pub(crate) fn title(&self) -> Option<TitleSpan> {
        self.row(Row::Title).map(|copy| TitleSpan {
            key: copy.key,
            value: copy.value,
        })
    }
    /// The card state's value, shown on the title row.
    pub(crate) fn state(&self) -> Option<(usize, usize)> {
        self.row(Row::State).map(|copy| copy.value)
    }
    /// The `GROUPS` row's key and value.
    pub(crate) fn groups(&self) -> Option<PropertySpan> {
        self.property(Row::Groups)
    }
    /// The `DEPENDS_ON` row's key and value.
    pub(crate) fn depends_on(&self) -> Option<PropertySpan> {
        self.property(Row::DependsOn)
    }

    /// Whether prepared `byte` lies in the region (its end included).
    pub(crate) fn contains(&self, byte: usize) -> bool {
        byte > self.start
    }

    /// The copy of body `byte` in the region: a byte of a copied range or
    /// its end.
    pub(crate) fn twin(&self, byte: usize) -> Option<usize> {
        self.copies.iter().find_map(|copy| {
            (copy.body.start <= byte && byte <= copy.body.end)
                .then(|| copy.prepared.start + byte - copy.body.start)
        })
    }

    /// The body byte that region `byte` copies: inside a copied range or at
    /// its end.
    pub(crate) fn body_byte(&self, byte: usize) -> Option<usize> {
        self.copy_at(byte)
            .map(|copy| copy.body.start + byte - copy.prepared.start)
    }

    /// Where region `byte` is on its row, to find the same place in another
    /// preparation's region.
    pub(crate) fn slot(&self, byte: usize) -> Option<Slot> {
        let copy = self.copy_at(byte)?;
        let value = byte >= copy.value.0;
        Some(Slot {
            row: copy.row,
            value,
            offset: byte
                - if value {
                    copy.value.0
                } else {
                    copy.prepared.start
                },
        })
    }

    /// The byte at `slot` on the same row of this region, clamped to the
    /// row's length and moved back to a character boundary of `text`, the
    /// prepared text holding this region. When that row is gone, the start
    /// of the nearest remaining row; `None` only for an empty region.
    pub(crate) fn place(&self, slot: Slot, text: &str) -> Option<usize> {
        let Some(copy) = self.row(slot.row) else {
            let distance = |copy: &&Copy| (copy.row as isize - slot.row as isize).abs();
            return self
                .copies
                .iter()
                .min_by_key(distance)
                .map(|copy| copy.prepared.start);
        };
        let from = if slot.value {
            copy.value.0
        } else {
            copy.prepared.start
        };
        let mut byte = (from + slot.offset).min(copy.prepared.end);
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
