use super::*;

static FIRST: MinorMode = MinorMode {
    name: Name::core("first-mode"),
    ..MinorMode::BASE
};
static SAME_NAME: MinorMode = MinorMode {
    name: Name::core("first-mode"),
    ..MinorMode::BASE
};

#[test]
fn records_compare_by_identity_and_name_their_commands_by_stem() {
    assert_eq!(FIRST, FIRST);
    assert_ne!(FIRST, SAME_NAME);
    assert_eq!(FIRST.stem(), "first");
    assert_eq!(format!("{FIRST:?}"), "core/first-mode");
}
