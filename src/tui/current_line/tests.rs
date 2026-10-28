use super::*;

fn background(frame: CurrentLineFrame) -> Option<[u8; 3]> {
    frame.background()
}

#[test]
fn the_line_shows_once_point_moves_and_a_search_takes_the_option_face() {
    for options in [CurrentLineOptions::DOCUMENT, CurrentLineOptions::SOURCE] {
        let mut highlight = CurrentLineHighlight::new(options);
        let normal = LineContext::Normal;
        assert_eq!(background(highlight.frame(3, normal, false)), None);
        assert_eq!(background(highlight.frame(3, normal, false)), None);
        assert_eq!(
            background(highlight.frame(3, normal, true)),
            options.search_face.bg
        );
        assert_eq!(
            background(highlight.frame(4, normal, false)),
            faces::SELECTED_LINE.bg
        );
        // Once shown it stays shown, and the stand-in keeps it.
        assert_eq!(
            background(highlight.frame(3, normal, false)),
            faces::SELECTED_LINE.bg
        );
        assert_eq!(
            background(highlight.frame(9, LineContext::Standin, false)),
            faces::SELECTED_LINE.bg
        );
        assert_eq!(
            background(highlight.frame(3, LineContext::Hidden, false)),
            None
        );
    }
    assert_eq!(
        CurrentLineOptions::DOCUMENT.search_face.bg,
        faces::SEARCH_SELECTED_RESULT.bg
    );
    // One dark search line in every view (C60).
    assert_eq!(
        CurrentLineOptions::SOURCE.search_face.bg,
        CurrentLineOptions::DOCUMENT.search_face.bg
    );
}

#[test]
fn a_picker_preview_shows_the_line_only_when_the_picker_asks() {
    let mut highlight = CurrentLineHighlight::new(CurrentLineOptions::DOCUMENT);
    let picker = LineContext::Picker;
    assert_eq!(background(highlight.frame(0, picker, false)), None);
    highlight.set_picker(Some(PickerRows {
        contents_only: true,
        rows: 5,
        current_line: true,
    }));
    assert_eq!(
        background(highlight.frame(0, picker, false)),
        faces::SELECTED_LINE.bg
    );
    // The kept preview keeps the line.
    highlight.set_picker(None);
    assert_eq!(
        background(highlight.frame(0, LineContext::Normal, false)),
        faces::SELECTED_LINE.bg
    );
    let carried = highlight.carried_to(7);
    assert!(carried.activated);
}

#[test]
fn transfer_observes_movement_before_the_next_draw() {
    let mut initial = CurrentLineHighlight::new(CurrentLineOptions::DOCUMENT);
    assert_eq!(
        background(initial.frame(3, LineContext::Normal, false)),
        None
    );
    let mut moved = initial.observed_at(4, LineContext::Normal).carried_to(9);
    assert_eq!(
        background(moved.frame(9, LineContext::Normal, false)),
        faces::SELECTED_LINE.bg
    );
    for context in [
        LineContext::Standin,
        LineContext::Hidden,
        LineContext::Picker,
    ] {
        let mut suppressed = initial.observed_at(4, context).carried_to(9);
        assert_eq!(
            background(suppressed.frame(9, LineContext::Normal, false)),
            None
        );
    }
    let mut untouched = initial.observed_at(3, LineContext::Normal).carried_to(9);
    assert_eq!(
        background(untouched.frame(9, LineContext::Normal, false)),
        None
    );
}

#[test]
fn buffer_marker_fills_only_first_cell_and_keeps_its_extent_when_inactive() {
    for options in [CurrentLineOptions::DOCUMENT, CurrentLineOptions::SOURCE] {
        let mut highlight = CurrentLineHighlight::new(options);
        highlight.frame(0, LineContext::Normal, false);
        for active in [true, false] {
            let marker = highlight
                .frame(1, LineContext::Normal, false)
                .in_window(active);
            let expected = if active {
                faces::SELECTED_LINE.bg
            } else {
                faces::SELECTED_LINE_INACTIVE.bg
            };
            let mut canvas = Canvas::new(8, 1);
            canvas.text(0, 0, "first", 8);
            marker.draw(&mut canvas, 0, 0);
            assert_eq!(cell_background(&canvas, 0, 0), None);
            marker.draw(&mut canvas, 0, 8);
            assert_eq!(cell_background(&canvas, 0, 0), expected);
            for column in 1..8 {
                assert_eq!(cell_background(&canvas, 0, column), None);
            }
            assert_eq!(canvas.row_text(0).trim_end(), "first");
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    marker.draw(&mut canvas, 0, 8);
                }
            });
            assert_eq!(allocations, 0);
        }
        let search = highlight.frame(1, LineContext::Normal, true);
        let mut canvas = Canvas::new(8, 1);
        search.draw(&mut canvas, 0, 8);
        for column in 0..8 {
            assert_eq!(
                cell_background(&canvas, 0, column),
                faces::SEARCH_SELECTED_RESULT.bg
            );
        }
    }
}

#[test]
fn a_tree_row_is_always_drawn_and_fills_the_row() {
    let mut canvas = Canvas::new(10, 2);
    canvas.text(1, 0, "row", 10);
    CurrentLineFrame::always(CurrentLineOptions::TREE, false).draw(&mut canvas, 1, 8);
    let bg = |column: usize| canvas.palette.rgb_of(canvas.row(1)[column].bg);
    assert_eq!(bg(0), faces::SELECTED_LINE.bg);
    assert_eq!(bg(7), faces::SELECTED_LINE.bg);
    assert_eq!(bg(8), None);
    assert_eq!(
        CurrentLineFrame::always(CurrentLineOptions::TREE, true).background(),
        faces::SEARCH_SELECTED_RESULT.bg
    );
}
