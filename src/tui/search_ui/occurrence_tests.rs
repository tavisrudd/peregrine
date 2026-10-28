use super::{OccurrenceResults, SearchOccurrence};

#[test]
fn occurrence_selection_rotates_from_the_origin_and_steps_in_reading_order() {
    let mut results = OccurrenceResults {
        occurrences: vec![
            SearchOccurrence {
                row: 1,
                start: 1,
                end: 3,
                paint_start: 0,
                paint_end: 0,
            },
            SearchOccurrence {
                row: 1,
                start: 5,
                end: 7,
                paint_start: 0,
                paint_end: 0,
            },
            SearchOccurrence {
                row: 2,
                start: 0,
                end: 2,
                paint_start: 0,
                paint_end: 0,
            },
        ],
        ..OccurrenceResults::default()
    };
    results.select_from(1, 4, false);
    assert_eq!(
        results.selected(),
        Some(SearchOccurrence {
            row: 1,
            start: 5,
            end: 7,
            paint_start: 0,
            paint_end: 0,
        })
    );
    assert!(results.step(1, false));
    assert_eq!(
        results.selected(),
        Some(SearchOccurrence {
            row: 2,
            start: 0,
            end: 2,
            paint_start: 0,
            paint_end: 0,
        })
    );
    assert!(results.step(1, true));
    assert_eq!(
        results.selected(),
        Some(SearchOccurrence {
            row: 1,
            start: 1,
            end: 3,
            paint_start: 0,
            paint_end: 0,
        })
    );

    results.select_from(1, 4, true);
    assert_eq!(
        results.selected(),
        Some(SearchOccurrence {
            row: 1,
            start: 1,
            end: 3,
            paint_start: 0,
            paint_end: 0,
        })
    );
    assert!(results.step(-1, true));
    assert_eq!(
        results.selected(),
        Some(SearchOccurrence {
            row: 2,
            start: 0,
            end: 2,
            paint_start: 0,
            paint_end: 0,
        })
    );
}

#[test]
fn occurrence_direction_switch_and_reverse_wrap_keep_same_row_boundaries() {
    let mut results = OccurrenceResults::default();
    results.append_row(4, "aa aa aa", &crate::tui::orderless::Orderless::new("aa"));
    results.select_from(4, 4, false);
    assert_eq!(results.selected().unwrap().start, 6);
    results.switch_direction(true);
    assert_eq!(results.selected().unwrap().start, 6);
    assert!(results.step(-1, true));
    assert_eq!(results.selected().unwrap().start, 3);
    assert!(results.step(-1, true));
    assert_eq!(results.selected().unwrap().start, 0);
    assert!(results.step(-1, true));
    assert_eq!(results.selected().unwrap().start, 6);
    results.rebase_if_wrapped(true);
    assert_eq!(results.selected().unwrap().start, 6);
    results.switch_direction(false);
    assert_eq!(results.selected().unwrap().start, 6);
    assert!(results.step(1, true));
    assert_eq!(results.selected().unwrap().start, 0);
}

#[test]
fn row_start_fallback_is_the_only_zero_width_stop() {
    let mut results = OccurrenceResults::default();
    results.append_row(
        2,
        "heading",
        &crate::tui::orderless::Orderless::new("!absent"),
    );
    assert_eq!(results.occurrences.len(), 1);
    assert_eq!(results.selected().unwrap().start, 0);
    assert_eq!(results.selected().unwrap().end, 0);
    results.clear();
    results.append_row(2, "heading", &crate::tui::orderless::Orderless::new("^"));
    assert_eq!(results.occurrences.len(), 1);
    assert_eq!(results.selected().unwrap().start, 0);
    assert_eq!(results.selected().unwrap().end, 0);
}
