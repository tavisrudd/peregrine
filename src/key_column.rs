//! The key-column rule shared by `M-x` and `*help*`: a column of key
//! sequences yields its width to the text it describes on narrow frames.
//! The frame policy applies it to `M-x` rows and the Org table layout to
//! tables marked as key tables, so it lives outside both.

/// What a key column does when even its narrowest width does not fit
/// beside the text it yields to ([`key_column_cells`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KeyColumnFloor {
    /// Drop the column: `M-x`, whose keys are a convenience beside names.
    Drop,
    /// Keep the column at its narrowest; its keys wrap: `*help*`, which
    /// must list every key.
    Keep,
}

/// The options of the shared key-column rule ([`key_column_cells`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct KeyColumnRule {
    /// Cells the text beside the keys keeps first, separators included.
    pub reserved: usize,
    /// The narrowest key column worth showing.
    pub min_cells: usize,
    pub floor: KeyColumnFloor,
}

/// Cells of a key column in a row `row_cells` wide whose widest key is
/// `key_cells`: the text beside it keeps `rule.reserved` cells, the key
/// column shrinks to the cells left, and below `rule.min_cells` it follows
/// `rule.floor`. The one key-column rule of `M-x` and `*help*`.
pub(crate) fn key_column_cells(row_cells: usize, key_cells: usize, rule: KeyColumnRule) -> usize {
    let key = key_cells.min(row_cells.saturating_sub(rule.reserved));
    let narrowest = key_cells.min(rule.min_cells);
    if key >= narrowest {
        key
    } else {
        match rule.floor {
            KeyColumnFloor::Drop => 0,
            KeyColumnFloor::Keep => narrowest,
        }
    }
}

#[cfg(test)]
mod tests;
