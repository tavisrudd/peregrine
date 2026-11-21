//! Generated-copy coordinates and placement in prepared text.

use std::ops::Range;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GeneratedRowKey(pub(crate) u8);

/// One copied row: where it sits in the prepared text, the body bytes it
/// copies, and its key and value in prepared coordinates (the state has an
/// empty key).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Copy {
    pub(crate) row: GeneratedRowKey,
    pub(crate) prepared: Range<usize>,
    pub(crate) body: Range<usize>,
    pub(crate) key: (usize, usize),
    pub(crate) value: (usize, usize),
}

/// A place on a generated row that survives a new preparation: the row and
/// the byte offset from its start, or from its value's start when `value`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Slot {
    row: GeneratedRowKey,
    value: bool,
    offset: usize,
}

/// The generated region of a prepared text: a newline the file does not
/// hold, then each copied row followed by a newline, in row order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Region {
    /// Where the region starts: the end of the file's bytes.
    pub(crate) start: usize,
    pub(crate) copies: Vec<Copy>,
}

impl Region {
    pub(crate) fn row(&self, row: GeneratedRowKey) -> Option<&Copy> {
        self.copies.iter().find(|copy| copy.row == row)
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
            let distance = |copy: &&Copy| (copy.row.0 as isize - slot.row.0 as isize).abs();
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
