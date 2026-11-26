//! A buffer's generated text: copies of file text that the buffer shows in
//! another place, such as an Org card's `Title:`, `Groups:` and
//! `Depends on:` rows (window plan, =decision-buffer-text=). The copies are
//! the buffer's own text, before the file's bytes in the prepared text, so a
//! position on a rendered row names that row and never the raw line it
//! copies. Each copy keeps the file position it came from as an origin, for
//! editor handoff only.

use super::OutlineDocument;
use super::generated_records::{self, Copy, GeneratedRowKey};
use super::structure::{PropertySpan, TitleSpan};
use crate::document::OrgCapabilities as _;
use crate::document::prepared_text::Projection;
use crate::resource::NavigationContext;
use std::sync::Arc;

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

/// Org interpretation of a prepared text's generated records.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Region<'a> {
    records: &'a generated_records::Region,
}

impl<'a> Region<'a> {
    pub(crate) fn new(records: &'a generated_records::Region) -> Self {
        Self { records }
    }

    /// The region of a prepared `document` whose structure is ready, with
    /// the text it adds before the body, or `None` when it shows no
    /// generated rows. An Org file's title shows
    /// unless the first heading already holds it (ignoring case); a card's
    /// state shows with the title, and its `GROUPS` and `DEPENDS_ON` rows
    /// show when present.
    pub(super) fn build(document: &OutlineDocument) -> Option<(generated_records::Region, String)> {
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
        let start = 0;
        let mut tail = String::from("\n");
        let mut copies = Vec::with_capacity(rows.len());
        for (row, from, key, value) in rows.into_iter().flatten() {
            let at = start + tail.len();
            tail.push_str(&body[from..value.1]);
            tail.push('\n');
            let shift = |(a, b): (usize, usize)| (a - from + at, b - from + at);
            copies.push(Copy {
                row: GeneratedRowKey(row as u8),
                prepared: at..at + value.1 - from,
                body: from..value.1,
                key: shift(key),
                value: shift(value),
            });
        }
        Some((
            generated_records::Region {
                range: start..tail.len(),
                copies,
            },
            tail,
        ))
    }

    pub(crate) fn body_byte(&self, byte: usize) -> Option<usize> {
        self.records.body_byte(byte)
    }

    fn row(&self, row: Row) -> Option<&Copy> {
        self.records.row(GeneratedRowKey(row as u8))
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
