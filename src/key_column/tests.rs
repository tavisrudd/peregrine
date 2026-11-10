use super::*;

/// The shared key-column rule: the key column shrinks to the cells the
/// text beside it leaves, and below its minimum `M-x` drops it while
/// `*help*` keeps it at the minimum.
#[test]
fn key_column_rule_shrinks_then_drops_or_keeps() {
    let rule = |floor| KeyColumnRule {
        reserved: 30,
        min_cells: 12,
        floor,
    };
    for floor in [KeyColumnFloor::Drop, KeyColumnFloor::Keep] {
        assert_eq!(key_column_cells(90, 25, rule(floor)), 25);
        assert_eq!(key_column_cells(44, 25, rule(floor)), 14);
        // A key column already narrower than its minimum stays whole.
        assert_eq!(key_column_cells(90, 5, rule(floor)), 5);
    }
    assert_eq!(key_column_cells(36, 25, rule(KeyColumnFloor::Drop)), 0);
    assert_eq!(key_column_cells(36, 25, rule(KeyColumnFloor::Keep)), 12);
}
