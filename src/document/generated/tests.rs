use super::super::{Affinity, OutlineDocument};
use super::Region;
use crate::alloc_count::count_allocations;
use crate::test_fixtures::CATALOG;
use std::{path::Path, sync::Arc};

const CARD: &str = "#+title: A card title\n* COMMENT meta\n:PROPERTIES:\n\
:CARD_ID: C7\n:TODO_STATE: DONE\n:GROUPS: C3 C4\n:DEPENDS_ON: C5\n:END:\n* Body\nText\n";

fn org(text: &str) -> OutlineDocument {
    let path = Path::new("/notes/C7/index.org");
    OutlineDocument::from_source(CATALOG.mode_for(path), text, path)
}

#[test]
fn copies_precede_the_file_text_which_views_alone_show() {
    let document = org(CARD);
    assert_eq!(&*document, CARD);
    assert_eq!(&*document.whole(), CARD);
    assert_eq!(document.canonical_len(), CARD.len());
    assert_eq!(
        &document.prepared_text()[document.generated().unwrap().range.clone()],
        "\n#+title: A card title\nDONE\n:GROUPS: C3 C4\n:DEPENDS_ON: C5\n"
    );
    // Line facts and the structural scan stop at the file's end.
    assert_eq!(
        document.facts().source_line_offsets.len(),
        CARD.lines().count()
    );
    assert_eq!(document.structure().headings.len(), 2);
    let region = Region::new(document.generated().unwrap());
    let title = region.title().unwrap();
    assert_eq!(
        &document.prepared_text()[title.value.0..title.value.1],
        "A card title"
    );
    let groups = region.groups().unwrap();
    assert_eq!(
        &document.prepared_text()[groups.key.0..groups.key.1],
        "GROUPS"
    );
    let state = region.state().unwrap();
    assert_eq!(&document.prepared_text()[state.0..state.1], "DONE");
    assert!(document.copies_whole_resource(document.resource()));
}

#[test]
fn a_copy_resolves_to_its_file_byte_and_a_file_byte_to_the_raw_text() {
    let document = org(CARD);
    let copy = Region::new(document.generated().unwrap())
        .depends_on()
        .unwrap()
        .value
        .0;
    let raw = document.body_byte(copy);
    let source = CARD.find("C5").unwrap();
    assert!(document.generated().unwrap().contains(copy));
    let position = document.position(copy, Affinity::Before).unwrap();
    assert_eq!(position.copied_origin().unwrap().offset, source);
    let after = document.position(copy + 2, Affinity::After).unwrap();
    assert_eq!(after.copied_origin().unwrap().offset, source + 2);
    let origin = position.origin().unwrap();
    assert_eq!(document.origins().locate(&origin), Some(raw));
    // The file's end resolves to the file's end, not to the first copy.
    let end = document
        .position(document.body_range().end, Affinity::Before)
        .unwrap();
    assert_eq!(end.origin().unwrap().offset, CARD.len());
}

#[test]
fn a_title_the_first_heading_holds_generates_nothing() {
    let text = "#+title: Body\n* Body\nText\n";
    let document = org(text);
    assert!(document.generated().is_none());
    assert_eq!(document.prepared_text(), text);
}

#[test]
fn twins_pair_raw_and_generated_bytes() {
    let document = org(CARD);
    let copy = Region::new(document.generated().unwrap())
        .title()
        .unwrap()
        .value
        .0
        + "A ".len();
    let raw = document.body_range().start + CARD.find("card title").unwrap();
    let twin = document
        .generated_twin(&document.position(raw, Affinity::Before).unwrap())
        .unwrap();
    assert_eq!(twin.byte(), copy);
    assert_eq!(document.body_byte(copy), raw);
    assert_eq!(document.body_byte(raw), raw);
    // A value's end has a twin with either affinity: the end of the row.
    let end = raw + "card title".len();
    for affinity in [Affinity::Before, Affinity::After] {
        let twin = document
            .generated_twin(&document.position(end, affinity).unwrap())
            .unwrap();
        assert_eq!(twin.byte(), copy + "card title".len());
    }
}

#[test]
fn a_slot_lands_on_the_same_row_clamped() {
    let old = org(CARD);
    let new = org(&CARD.replace("A card title", "Short"));
    let old_title = Region::new(old.generated().unwrap()).title().unwrap();
    let byte = old_title.value.0 + "A card ".len() + 2;
    let slot = old.generated().unwrap().slot(byte).unwrap();
    let placed = new
        .generated()
        .unwrap()
        .place(slot, new.prepared_text())
        .unwrap();
    let title = Region::new(new.generated().unwrap()).title().unwrap();
    assert_eq!(placed, title.value.1);
    // A label byte keeps its place.
    let label = old_title.key.0 + 1;
    let slot = old.generated().unwrap().slot(label).unwrap();
    assert_eq!(
        new.generated()
            .unwrap()
            .place(slot, new.prepared_text())
            .unwrap(),
        title.key.0 + 1
    );
}

#[test]
fn missing_middle_row_ties_choose_first_and_old_positions_keep_records() {
    let old = org(CARD);
    let state = Region::new(old.generated().unwrap()).state().unwrap();
    let position = old.position(state.0, Affinity::Before).unwrap();
    let source = position.copied_origin().unwrap();
    drop(old);
    let target = org(&CARD.replace(":TODO_STATE: DONE\n", ""));
    let records = target.generated().unwrap();
    let old_records = position.revision().generated().unwrap();
    let (placed, allocations) = count_allocations(|| {
        records.place(
            old_records.slot(position.byte()).unwrap(),
            target.prepared_text(),
        )
    });
    let title = Region::new(records).title().unwrap();
    assert_eq!(placed, Some(title.key.0 - 2));
    assert_eq!(allocations, 0);
    let retained = position.copied_origin().unwrap();
    assert_eq!(retained.offset, source.offset);
    assert!(Arc::ptr_eq(&retained.source, &source.source));
}

#[test]
fn generated_value_clamps_to_utf8_boundary() {
    let old = org(&CARD.replace("A card title", "AB"));
    let new = org(&CARD.replace("A card title", "é"));
    let old_title = Region::new(old.generated().unwrap()).title().unwrap();
    let new_title = Region::new(new.generated().unwrap()).title().unwrap();
    let slot = old
        .generated()
        .unwrap()
        .slot(old_title.value.0 + 1)
        .unwrap();
    assert_eq!(
        new.generated().unwrap().place(slot, new.prepared_text()),
        Some(new_title.value.0)
    );
}
