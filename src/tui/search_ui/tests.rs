/// Existing menu fixtures enter through the shipped map, just as the runner
/// does. Tests of unbound/rebound input call the resolved adapter directly.
pub(in crate::tui) fn menu_test_command(
    mode: crate::tui::keymap::Mode,
    event: &crossterm::event::Event,
) -> Option<crate::tui::keymap::Command> {
    use crate::tui::keymap::{Keymap, Mode, Resolution};
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&crate::document::mode::ORG_MODE, &[Mode::Minibuffer, mode]);
    let resolution = match event {
        crossterm::event::Event::Key(key)
            if key.kind != crossterm::event::KeyEventKind::Release =>
        {
            map.feed(*key)
        }
        crossterm::event::Event::Paste(_) => map.feed_paste(),
        _ => return None,
    };
    match resolution {
        Resolution::Command(command) => Some(command),
        _ => None,
    }
}

use super::*;
use crate::glyph_width::visible_width;
use crate::tui::canvas::Canvas;

#[test]
fn shared_insertion_uses_only_the_current_payload_and_preserves_unicode_and_paste() {
    let mut query = String::from("é終");
    let mut cursor = "é".len();
    let typed = KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE);
    assert_eq!(
        insert_query(&mut query, &mut cursor, Some(QueryInsertion::Typed(typed))),
        QueryEdit::Changed
    );
    assert_eq!((&*query, cursor), ("é界終", "é界".len()));
    assert_eq!(
        insert_query(
            &mut query,
            &mut cursor,
            Some(QueryInsertion::Paste("a\n\r\t\u{1b}b"))
        ),
        QueryEdit::Changed
    );
    assert_eq!((&*query, cursor), ("é界ab終", "é界ab".len()));
    assert_eq!(
        edit_search_query(
            &mut query,
            &mut cursor,
            Some(crate::tui::keymap::Command::InputSelfInsert),
            None
        ),
        QueryEdit::Ignored
    );
    assert_eq!(
        insert_query(
            &mut query,
            &mut cursor,
            Some(QueryInsertion::Typed(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::NONE
            )))
        ),
        QueryEdit::Ignored
    );
    assert_eq!((&*query, cursor), ("é界ab終", "é界ab".len()));
}

#[test]
fn search_session_paste_and_typed_input_share_one_insertion_path() {
    use crate::tui::keymap::Command;

    let mut session = SearchSession::new(String::new(), 0, 1, None);
    assert_eq!(
        session.edit_input(Some(Command::InputSelfInsert), None, Some("alpha\n")),
        QueryEdit::Changed
    );
    assert_eq!(session.query, "alpha");
    let z = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE);
    assert_eq!(
        session.edit_input(Some(Command::InputSelfInsert), Some(z), None),
        QueryEdit::Changed
    );
    assert_eq!(session.query, "alphaz");
}

#[test]
fn line_origin_classification_is_stable_without_allocating_or_mutating_selection() {
    let mut session = super::SearchSession {
        direction: -1,
        ..Default::default()
    };
    session.occurrences.selected = 7;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..128 {
            assert!(session.line_on_wrapped_side(6, Some(4)));
            assert!(!session.line_on_wrapped_side(4, Some(4)));
            assert!(!session.line_on_wrapped_side(2, Some(4)));
            assert!(!session.line_on_wrapped_side(6, None));
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(session.occurrences.selected, 7);
}

#[test]
fn search_key_interpreter_shares_actions_and_keeps_tab_as_an_option() {
    let event = |code, modifiers| KeyEvent::new(code, modifiers);
    assert_eq!(
        interpret_search_key(
            event(KeyCode::Char('r'), KeyModifiers::CONTROL),
            8,
            SearchTabAction::Complete,
        ),
        SearchKeyAction::Direction(-1)
    );
    assert_eq!(
        interpret_search_key(
            event(KeyCode::PageDown, KeyModifiers::NONE),
            8,
            SearchTabAction::Complete,
        ),
        SearchKeyAction::Page(8)
    );
    assert_eq!(
        interpret_search_key(
            event(KeyCode::Tab, KeyModifiers::NONE),
            8,
            SearchTabAction::Complete,
        ),
        SearchKeyAction::Complete
    );
    assert_eq!(
        interpret_search_key(
            event(KeyCode::Tab, KeyModifiers::NONE),
            8,
            SearchTabAction::Step,
        ),
        SearchKeyAction::Step {
            amount: 1,
            wrap: false,
        }
    );
    assert_eq!(
        interpret_search_key(
            event(KeyCode::Down, KeyModifiers::ALT),
            8,
            SearchTabAction::Complete,
        ),
        SearchKeyAction::Step {
            amount: 1,
            wrap: true,
        }
    );
    assert_eq!(
        interpret_search_key(
            event(KeyCode::Char('g'), KeyModifiers::CONTROL),
            8,
            SearchTabAction::Complete,
        ),
        SearchKeyAction::Cancel
    );
}

#[test]
fn resolved_search_commands_follow_command_identity_after_rebinding() {
    use crate::tui::keymap::Command as C;

    let unrelated = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(
        interpret_search_command(
            Some(C::InputStart),
            Some(unrelated),
            4,
            SearchTabAction::Complete,
        ),
        Some(SearchKeyAction::EditCommand(C::InputStart))
    );
    let mut query = String::from("abc");
    let mut cursor = query.len();
    assert_eq!(
        edit_search_query(
            &mut query,
            &mut cursor,
            Some(C::InputStart),
            Some(unrelated)
        ),
        QueryEdit::Moved
    );
    assert_eq!((query.as_str(), cursor), ("abc", 0));

    assert_eq!(
        interpret_search_command(
            Some(C::MenuNext),
            Some(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            4,
            SearchTabAction::Complete,
        ),
        Some(SearchKeyAction::Step {
            amount: 1,
            wrap: false,
        })
    );
    assert_eq!(
        interpret_search_command(
            Some(C::IsearchForward),
            Some(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
            4,
            SearchTabAction::Step,
        ),
        Some(SearchKeyAction::Direction(1))
    );
    assert_eq!(
        interpret_search_command(
            None,
            Some(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL,)),
            4,
            SearchTabAction::Complete,
        ),
        Some(SearchKeyAction::Ignore)
    );
}

#[test]
fn query_prompt_keeps_fitting_text_and_tracks_cursor_positions() {
    let mut canvas = Canvas::new(14, 1);
    draw_one_row(&mut canvas, "Q: ", "abcde", 5, 14);
    assert_eq!(canvas.row_text(0), "Q: abcde      ");
    assert_cursor_cells(&canvas, 8, 9);

    let exactly_full = "123456";
    let mut canvas = Canvas::new(9, 1);
    draw_one_row(&mut canvas, "Q: ", exactly_full, exactly_full.len(), 9);
    assert_eq!(canvas.row_text(0), "Q: 23456 ");
    assert_cursor_cells(&canvas, 8, 9);

    let mut canvas = Canvas::new(14, 1);
    draw_one_row(&mut canvas, "Q: ", "abcde", 0, 14);
    assert_eq!(canvas.row_text(0), "Q: abcde      ");
    assert_cursor_cells(&canvas, 3, 4);

    let long = "x".repeat(30);
    let mut canvas = Canvas::new(43, 1);
    draw_one_row(&mut canvas, "Q: ", &long, long.len(), 43);
    assert_eq!(canvas.row_text(0), format!("Q: {long}          "));
    assert_cursor_cells(&canvas, 33, 34);

    let wide = "ab漢cd";
    let mut canvas = Canvas::new(9, 1);
    draw_one_row(&mut canvas, "Q: ", wide, 2, 9);
    assert_eq!(canvas.row_text(0), "Q: ab漢cd");
    assert_cursor_cells(&canvas, 5, 7);

    let joined = "👩\u{200d}💻";
    let cursor = joined.find('💻').unwrap();
    let mut canvas = Canvas::new(7, 1);
    draw_one_row(&mut canvas, "Q: ", joined, cursor, 7);
    assert_eq!(canvas.row_text(0), "Q: 👩\u{200d}💻  ");
    assert_cursor_cells(&canvas, 3, 5);

    let combining = "A e\u{301}B";
    let mut canvas = Canvas::new(10, 1);
    draw_one_row(&mut canvas, "Q: ", combining, 3, 10);
    assert_eq!(canvas.row_text(0), "Q: A e\u{301}B   ");
    assert_cursor_cells(&canvas, 5, 6);

    let combining_at_end = "abc e\u{301}";
    let mut canvas = Canvas::new(12, 1);
    draw_one_row(&mut canvas, "Q: ", combining_at_end, 4, 12);
    assert_eq!(canvas.row_text(0), "Q: abc e\u{301}    ");
    assert_cursor_cells(&canvas, 7, 8);

    let overflow = "0123456789ABCDEFGHIJ";
    let cursor = overflow.char_indices().nth(10).unwrap().0;
    let mut canvas = Canvas::new(10, 1);
    draw_one_row(&mut canvas, "Q: ", overflow, cursor, 10);
    assert_eq!(canvas.row_text(0), "Q: 789ABCD");
    assert_cursor_cells(&canvas, 6, 7);

    let overflow_wide = "aa漢bbcc";
    let mut canvas = Canvas::new(8, 1);
    draw_one_row(&mut canvas, "Q: ", overflow_wide, 2, 8);
    assert_eq!(canvas.row_text(0), "Q: aa漢b");
    assert_cursor_cells(&canvas, 5, 7);

    let overflow_joined = "0123456789AB👩\u{200d}💻XYZ";
    let cursor = overflow_joined.find('💻').unwrap();
    let mut canvas = Canvas::new(11, 1);
    draw_one_row(&mut canvas, "Q: ", overflow_joined, cursor, 11);
    assert_eq!(canvas.row_text(0), "Q: B👩\u{200d}💻XYZ  ");
    assert_cursor_cells(&canvas, 4, 6);

    let overflow_wide_end = "0123456789abc漢";
    let mut canvas = Canvas::new(10, 1);
    draw_one_row(
        &mut canvas,
        "Q: ",
        overflow_wide_end,
        overflow_wide_end.len(),
        10,
    );
    assert_eq!(canvas.row_text(0), "Q: 9abc漢 ");
    assert_cursor_cells(&canvas, 9, 10);

    let overflow_combining = "0123456789e\u{301}ABCDEFGHIJ";
    let cursor = overflow_combining.find('A').unwrap();
    let mut canvas = Canvas::new(9, 1);
    draw_one_row(&mut canvas, "Q: ", overflow_combining, cursor, 9);
    assert_eq!(canvas.row_text(0), "Q: 89e\u{301}ABC");
    assert_cursor_cells(&canvas, 6, 7);

    let near_tail_unicode = "0123456789ABCDEFGHIJ漢e\u{301}";
    let cursor = near_tail_unicode.find('J').unwrap();
    let mut canvas = Canvas::new(12, 1);
    draw_one_row(&mut canvas, "Q: ", near_tail_unicode, cursor, 12);
    assert_eq!(canvas.row_text(0), "Q: FGHIJ漢e\u{301} ");
    assert_cursor_cells(&canvas, 7, 8);

    let combining_cursor = "abcdefgh e\u{301}xyz";
    let cursor = combining_cursor.find('\u{301}').unwrap();
    for width in [1, 2] {
        let mut canvas = Canvas::new(width, 1);
        draw_one_row(&mut canvas, "Q:", combining_cursor, cursor, width);
        assert_eq!(canvas.row_text(0), if width == 1 { " " } else { "Q " });
        assert!(canvas.row(0)[width - 1].bg != super::super::canvas::DEFAULT_COLOR);
        assert!(visible_width(&canvas.row_text(0)) <= width);
    }

    for width in [0, 1, 2] {
        let mut canvas = Canvas::new(width, 1);
        draw_one_row(&mut canvas, "Long label:", "query", 5, width);
        assert!(visible_width(&canvas.row_text(0)) <= width);
        if width > 0 {
            assert!(
                canvas
                    .row(0)
                    .iter()
                    .any(|cell| cell.bg != super::super::canvas::DEFAULT_COLOR)
            );
        }
    }
}

/// One minibuffer row of `width` cells, the shared painter's horizontal
/// viewport.
fn draw_one_row(canvas: &mut Canvas, label: &str, query: &str, cursor: usize, width: usize) {
    let rect = crate::tui::canvas::Rect {
        x: 0,
        y: 0,
        width,
        height: 1,
    };
    draw_minibuffer_query(canvas, rect, label, query, cursor);
}

fn assert_cursor_cells(canvas: &Canvas, from: usize, to: usize) {
    assert!(
        canvas.row(0)[from..to]
            .iter()
            .all(|cell| cell.bg != super::super::canvas::DEFAULT_COLOR)
    );
}

#[test]
fn warm_query_prompt_paint_allocates_nothing() {
    let mut canvas = Canvas::new(54, 1);
    let fit_query = "café 漢 e\u{301}";
    let overflow_query = "long query with 漢 and e\u{301} ".repeat(8);
    let draw_queries = |canvas: &mut Canvas| {
        canvas.begin_frame(54, 1);
        draw_one_row(canvas, "M-x: ", fit_query, fit_query.len(), 54);
        canvas.begin_frame(54, 1);
        draw_one_row(
            canvas,
            "Search: ",
            &overflow_query,
            overflow_query.len(),
            54,
        );
    };
    draw_queries(&mut canvas);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            draw_queries(&mut canvas);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn a_longer_plain_query_matches_a_subset_of_the_lines_its_prefix_does() {
    use crate::tui::orderless::Orderless;
    let lines = [
        "Heading 29 and more",
        "  Body heading 299 text",
        "heading 2",
        "Another Line 99",
        "h e a d",
        "Cafe\u{301} menu 2999",
        "",
    ];
    let queries = [
        "h",
        "he",
        "head",
        "heading",
        "heading ",
        "heading 2",
        "heading 29",
        "a b",
        "a bc",
        "2",
        "29",
    ];
    for previous in queries {
        for query in queries {
            if !narrows_query(previous, query) {
                continue;
            }
            let before = Orderless::new(previous);
            let after = Orderless::new(query);
            for line in lines {
                assert!(
                    !after.matches(line) || before.matches(line),
                    "{query:?} matches {line:?} but {previous:?} does not"
                );
            }
        }
    }
    assert!(narrows_query("head", "heading 2"));
    assert!(!narrows_query("", "a"));
    assert!(!narrows_query("head", "hea"));
    assert!(!narrows_query("a", "a!b"));
    assert!(!narrows_query("a", "a.*"));
}

#[test]
fn layout_and_selection_wrap_consistently() {
    assert_eq!(line_result_rows(24), 8);
    assert_eq!(line_result_rows(12), 4);
    assert_eq!(fixed_panel_rows(30, 10), 10);
    assert_eq!(fixed_panel_rows(16, 10), 8);
    assert_eq!(
        selection_counter(0, 11, 11).len(),
        selection_counter(0, 0, 11).len()
    );
    assert_eq!(initial_selection(&[3, 9, 15], 10, false), 2);
    assert_eq!(initial_selection(&[3, 9, 15], 2, true), 2);
    assert_eq!(first_visible_match(18, 12, 8), 8);
}

#[test]
fn cut_result_rows_end_with_an_ellipsis_and_keep_match_columns() {
    // 54 columns, as on a phone: the row is the marker column, a space
    // and 52 columns of text.
    let doc = "Open a file from the list, remembering where it was opened";
    let mut canvas = Canvas::new(54, 1);
    draw_result(&mut canvas, 0, doc, 54, false, &[(0, 4), (48, 56)]);
    let text = canvas.row_text(0);
    assert_eq!(text.trim_end().chars().count(), 54);
    assert!(
        text.trim_end()
            .ends_with("remembering where it was\u{2026}"),
        "{text}"
    );
    let plain = |column: usize| canvas.row(0)[column].bg;
    // The match on the first word is patched; the one that is cut off
    // is clipped without touching the ellipsis.
    assert_ne!(canvas.row(0)[2].bg, plain(20));
    assert_eq!(canvas.row(0)[53].bg, plain(20));
    // Wide characters give up their whole cell to the ellipsis.
    let mut canvas = Canvas::new(8, 1);
    draw_result(
        &mut canvas,
        0,
        "\u{4e2d}\u{6587}\u{5b57}\u{7b26}\u{4e32}",
        8,
        false,
        &[],
    );
    assert_eq!(canvas.row_text(0).trim_end(), "  \u{4e2d}\u{6587}\u{2026}");
    // Text that fits is untouched.
    let mut canvas = Canvas::new(12, 1);
    draw_result(&mut canvas, 0, "0123456789", 12, false, &[]);
    assert_eq!(canvas.row_text(0).trim_end(), "  0123456789");
}

#[test]
fn minibuffer_prompt_has_no_background_and_results_keep_theirs() {
    let mut canvas = Canvas::new(24, 3);
    draw_prompt(&mut canvas, 0, "Isearch:", 20);
    draw_result(&mut canvas, 1, "match here", 20, false, &[]);
    draw_result(&mut canvas, 2, "match here", 20, true, &[(0, 5)]);
    let background = |row: usize, column: usize| canvas.palette.rgb_of(canvas.row(row)[column].bg);
    assert_eq!(background(0, 0), None);
    assert_eq!(background(0, 19), None);
    assert_eq!(background(1, 0), faces::SEARCH_RESULT.bg);
    assert_eq!(background(2, 0), faces::SEARCH_SELECTED_RESULT.bg);
    assert_eq!(background(2, 2), faces::SEARCH_CURRENT_MATCH.bg);
    assert_eq!(background(2, 7), faces::SEARCH_SELECTED_RESULT.bg);
    assert!(canvas.row_text(2).starts_with("» match here"));
    assert!(canvas.row_text(1).starts_with("  match here"));
}

#[test]
fn panel_rows_show_nothing_of_the_window_drawn_beneath() {
    const WIDTH: usize = 30;
    // A document row with text past every result, a background, an
    // attribute, a wide glyph and a cluster, as a source block frame or
    // a heading leaves it.
    let beneath = "\x1b[1;38;2;1;2;3;48;2;40;40;40mld the CLI 漢字 e\u{301} without Nix │";
    let mut canvas = Canvas::new(WIDTH, 7);
    for row in 0..7 {
        canvas.text(row, 0, beneath, WIDTH);
    }
    draw_prompt(&mut canvas, 0, "Find file:", WIDTH);
    draw_result(&mut canvas, 1, "README.md", WIDTH, true, &[(0, 3)]);
    draw_result(&mut canvas, 2, "AGENTS.md", WIDTH - 1, false, &[]);
    let column = begin_result(&mut canvas, 3, false);
    canvas.text_mapped(3, column, "Cargo.toml", WIDTH - 1 - column);
    end_result(&mut canvas, 3, WIDTH - 1, false);
    draw_line_result(
        &mut canvas,
        4,
        &line_indicator(12, 99, false),
        "a line",
        &Orderless::new("line"),
        WIDTH,
        false,
    );
    draw_blank_results(&mut canvas, 5, 0, 2, WIDTH, true);
    let expected = [
        "Find file:",
        "» README.md",
        "  AGENTS.md",
        "  Cargo.toml",
        "  12  a line",
        "  No match",
        "",
    ];
    for (row, text) in expected.iter().enumerate() {
        assert_eq!(canvas.row_text(row).trim_end(), *text, "row {row}");
        assert!(!canvas.has_cluster(row), "row {row}");
        // Past its text a row is blank in the row's face: the result
        // face's background where it has one, else the terminal's, and
        // never the attributes or colours of the text beneath.
        let face = match row {
            0 => None,
            1 => faces::SEARCH_SELECTED_RESULT.bg,
            _ => faces::SEARCH_RESULT.bg,
        };
        let end = if row == 2 || row == 3 {
            WIDTH - 1
        } else {
            WIDTH
        };
        for column in text.chars().count() + 1..end {
            let cell = canvas.row(row)[column];
            assert_eq!(
                canvas.palette.rgb_of(cell.bg),
                face,
                "row {row} col {column}"
            );
            assert_eq!(
                canvas.palette.rgb_of(cell.fg),
                None,
                "row {row} col {column}"
            );
            assert_eq!(cell.attrs, 0, "row {row} col {column}");
        }
    }
}

#[test]
fn mouse_rows_match_visible_picker_rows() {
    assert_eq!(
        mouse_selection(MouseEventKind::ScrollDown, 11, 10, 5, 9, 4),
        Some(5)
    );
    assert_eq!(
        mouse_selection(MouseEventKind::ScrollUp, 11, 10, 5, 9, 4),
        Some(3)
    );
    assert_eq!(
        mouse_selection(MouseEventKind::ScrollDown, 5, 10, 5, 9, 4),
        None
    );
    assert_eq!(
        mouse_selection(MouseEventKind::Down(MouseButton::Left), 11, 10, 5, 9, 6),
        Some(5)
    );
    assert_eq!(
        mouse_selection(MouseEventKind::Down(MouseButton::Left), 9, 10, 5, 9, 6),
        None
    );
}

#[test]
fn navigation_direction_and_bounds_are_shared() {
    struct Selection {
        selected: usize,
        count: usize,
    }
    impl SearchSelection for Selection {
        fn match_count(&self) -> usize {
            self.count
        }
        fn selected_index(&self) -> usize {
            self.selected
        }
        fn select_index(&mut self, index: usize) {
            self.selected = index;
        }
    }
    let mut selection = Selection {
        selected: 0,
        count: 3,
    };
    assert_eq!(wheel_direction(MouseEventKind::ScrollDown), Some(1));
    assert_eq!(wheel_direction(MouseEventKind::ScrollUp), Some(-1));
    assert_eq!(
        selection_key_direction(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        Some(1)
    );
    assert!(selection_key_wrap(KeyEvent::new(
        KeyCode::Down,
        KeyModifiers::ALT
    )));
    assert!(!selection_key_wrap(KeyEvent::new(
        KeyCode::Down,
        KeyModifiers::NONE
    )));
    selection.step(1, false);
    assert_eq!(selection.selected, 1);
    selection.step(10, false);
    assert_eq!(selection.selected, 2);
    selection.step(1, true);
    assert_eq!(selection.selected, 0);
    selection.step(-1, false);
    assert_eq!(selection.selected, 0);
    selection.step(-1, true);
    assert_eq!(selection.selected, 2);
    selection.count = 20;
    selection.selected = 0;
    let page_down = KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(page_key_direction(page_down), Some(1));
    assert_eq!(
        page_key_direction(KeyEvent::new(KeyCode::PageUp, KeyModifiers::SHIFT)),
        None
    );
    selection.page(1, 6);
    assert_eq!(selection.selected, 3);
    selection.page(1, 6);
    assert_eq!(selection.selected, 6);
    selection.page(1, 60);
    assert_eq!(selection.selected, 19);
    selection.page(-1, 7);
    assert_eq!(selection.selected, 15);
}

#[test]
fn endpoints_are_shared_and_noops_do_not_run_selection_hooks() {
    use std::cell::Cell;
    struct Selection {
        selected: usize,
        count: usize,
        hooks: Cell<usize>,
    }
    impl SearchSelection for Selection {
        fn endpoint_intent(&mut self) {
            assert_eq!(self.hooks.get(), 0, "intent must precede selection_key");
            self.hooks.set(10);
        }
        fn match_count(&self) -> usize {
            self.count
        }
        fn selected_index(&self) -> usize {
            self.selected
        }
        fn select_index(&mut self, index: usize) {
            self.selected = index;
        }
        fn selection_key(&mut self) {
            self.hooks.set(self.hooks.get() + 1);
        }
    }
    let mut selection = Selection {
        selected: 0,
        count: 4,
        hooks: Cell::new(0),
    };
    assert!(!selection.select_endpoint(false));
    assert_eq!(selection.hooks.get(), 0);
    assert!(selection.select_endpoint(true));
    assert_eq!(selection.selected, 3);
    assert_eq!(selection.hooks.get(), 1);
    assert!(!selection.select_endpoint(true));
    assert_eq!(selection.hooks.get(), 1);
    selection.count = 1;
    selection.selected = 0;
    assert!(!selection.select_endpoint(false));
    assert!(!selection.select_endpoint(true));
    assert_eq!(selection.hooks.get(), 1);
    selection.count = 0;
    assert!(!selection.select_endpoint(false));
    assert_eq!(selection.hooks.get(), 1);
    for (count, selected, changed, hooks) in
        [(4, 0, true, 11), (4, 3, false, 10), (0, 0, false, 10)]
    {
        selection.count = count;
        selection.selected = selected;
        selection.hooks.set(0);
        assert_eq!(
            selection.apply_menu_action(SearchKeyAction::Endpoint(true), |_, _| unreachable!()),
            changed
        );
        assert_eq!(selection.hooks.get(), hooks);
    }
}

#[test]
fn wrapped_line_indicator_has_distinct_face() {
    assert_eq!(
        line_indicator(2, 120, true),
        "\x1b[38;2;219;181;89m  2\x1b[0m "
    );
}

#[test]
fn result_painter_visits_only_occurrences_in_the_visible_prefix() {
    let text = "needle ".repeat(100_000);
    let occurrences: Vec<_> = (0..100_000)
        .map(|index| SearchOccurrence {
            row: 7,
            start: index * 7,
            end: index * 7 + 6,
            paint_start: index,
            paint_end: index + 1,
        })
        .collect();
    let paints: Vec<_> = (0..100_000)
        .map(|index| (index * 7, index * 7 + 6))
        .collect();
    let calls = std::cell::Cell::new(0);
    let map = |start, end| {
        calls.set(calls.get() + 1);
        Some((start, end))
    };
    let matcher = Orderless::new("needle");
    let mut canvas = Canvas::new(16, 1);
    draw_line_result_occurrence(
        &mut canvas,
        0,
        "  8 ",
        &text,
        &matcher,
        16,
        LineResultOptions {
            selected: false,
            match_occurrences: Some(MatchOccurrences {
                occurrences: &occurrences,
                paint_spans: &paints,
            }),
            selected_spans: None,
            map_span: Some(&map),
        },
    );
    assert!(calls.get() < 40, "visited {} spans", calls.get());
}

fn wrapped_rows(label_columns: usize, query: &str, width: usize) -> Vec<&str> {
    let mut rows = Vec::new();
    wrap_query_rows(label_columns, query, width, |index, start, end| {
        assert_eq!(index, rows.len());
        rows.push(&query[start..end]);
    });
    rows
}

#[test]
fn minibuffer_rows_wrap_by_character_after_the_label() {
    // A fitting query keeps one row, including the cursor cell at its end.
    assert_eq!(wrapped_rows(3, "abcde", 9), ["abcde"]);
    assert_eq!(query_prompt_rows("Q: ", "abcde", 9, 0), 1);
    // The cursor cell after a full row starts the next row.
    assert_eq!(wrapped_rows(3, "abcdef", 9), ["abcdef", ""]);
    // Continuation rows use the full width.
    assert_eq!(
        wrapped_rows(3, "abcdefghijklmnopq", 9),
        ["abcdef", "ghijklmno", "pq"]
    );
    // A wide character never straddles the edge; combining marks stay put.
    assert_eq!(wrapped_rows(3, "abcde漢x", 9), ["abcde", "漢x"]);
    assert_eq!(
        wrapped_rows(3, "abcdefe\u{301}x", 9),
        ["abcdef", "e\u{301}x"]
    );
    // An empty query, and a label that fills the row.
    assert_eq!(wrapped_rows(3, "", 9), [""]);
    assert_eq!(wrapped_rows(9, "ab", 9), ["", "ab"]);
    assert_eq!(query_prompt_rows("Q: ", &"x".repeat(100), 10, 0), 11);
    // A heart with an emoji presentation selector is one two-cell glyph, as
    // the canvas draws it: it moves whole to the next row at the edge.
    let heart = format!("{}\u{2764}\u{fe0f}xyz", "a".repeat(39));
    assert_eq!(wrapped_rows(14, &heart, 54), [&heart[..39], &heart[39..]]);
    let row = format!("{}\u{2764}\u{fe0f}xyz", "a".repeat(38));
    // Two cells before the edge, the whole heart fits there.
    assert_eq!(wrapped_rows(14, &row, 54), [&row[..44], &row[44..]]);
    // A skin-tone modifier stays with its base at the row edge: the glyph
    // takes the row's last two cells.
    let thumb = format!("{}\u{1f44d}\u{1f3fd}x", "a".repeat(38));
    assert_eq!(wrapped_rows(14, &thumb, 54), [&thumb[..46], &thumb[46..]]);
    // A notice after the input takes another row when the last row is full.
    assert_eq!(query_prompt_rows("Q: ", "abcd", 12, 0), 1);
    assert_eq!(query_prompt_rows("Q: ", "abcd", 12, 4), 1);
    assert_eq!(query_prompt_rows("Q: ", "abcd", 12, 5), 2);
}

#[test]
fn minibuffer_query_wraps_over_its_rows_and_keeps_the_cursor_row_shown() {
    let rect = |height| crate::tui::canvas::Rect {
        x: 0,
        y: 0,
        width: 9,
        height,
    };
    let query = "abcdefghijklmnopq";
    let mut canvas = Canvas::new(9, 3);
    let end = draw_minibuffer_query(&mut canvas, rect(3), "Q: ", query, query.len());
    assert_eq!(canvas.minibuffer_rows(), 3);
    assert_eq!(canvas.row_text(0), "Q: abcdef");
    assert_eq!(canvas.row_text(1), "ghijklmno");
    assert_eq!(canvas.row_text(2), "pq       ");
    assert_eq!(
        end,
        PromptEnd {
            row: 2,
            occupied: 3,
            first: 0
        }
    );
    assert!(canvas.row(2)[2].bg != crate::tui::canvas::DEFAULT_COLOR);

    // Capped at two rows, the rows scroll to keep the cursor's row shown.
    let mut canvas = Canvas::new(9, 2);
    let end = draw_minibuffer_query(&mut canvas, rect(2), "Q: ", query, query.len());
    assert_eq!(canvas.minibuffer_rows(), 3);
    assert_eq!(canvas.row_text(0), "ghijklmno");
    assert_eq!(canvas.row_text(1), "pq       ");
    assert_eq!(end.first, 1);
    // The cursor at the start shows the first rows and its own cell.
    canvas.begin_frame(9, 2);
    let end = draw_minibuffer_query(&mut canvas, rect(2), "Q: ", query, 0);
    assert_eq!(canvas.row_text(0), "Q: abcdef");
    assert_eq!(canvas.row_text(1), "ghijklmno");
    assert_eq!(end.first, 0);
    assert_cursor_cells(&canvas, 3, 4);
    // A cursor in a middle row patches its cell there.
    canvas.begin_frame(9, 2);
    draw_minibuffer_query(&mut canvas, rect(2), "Q: ", query, 7);
    assert!(canvas.row(1)[1].bg != crate::tui::canvas::DEFAULT_COLOR);
    assert!(canvas.row(1)[0].bg == crate::tui::canvas::DEFAULT_COLOR);

    // Input that fits one row clears the rows it no longer needs.
    let mut canvas = Canvas::new(9, 3);
    draw_minibuffer_query(&mut canvas, rect(3), "Q: ", query, query.len());
    canvas.begin_frame(9, 3);
    draw_minibuffer_query(&mut canvas, rect(3), "Q: ", "ab", 2);
    assert_eq!(canvas.minibuffer_rows(), 1);
    assert_eq!(canvas.row_text(0), "Q: ab    ");
    assert_eq!(canvas.row_text(1), "         ");
    // One row keeps the horizontal query viewport.
    let mut canvas = Canvas::new(9, 1);
    draw_minibuffer_query(&mut canvas, rect(1), "Q: ", query, query.len());
    assert_eq!(canvas.row_text(0), "Q: mnopq ");
}

#[test]
fn warm_wrapped_minibuffer_paint_allocates_nothing() {
    let rect = crate::tui::canvas::Rect {
        x: 0,
        y: 0,
        width: 54,
        height: 4,
    };
    let mut canvas = Canvas::new(54, 4);
    let query = "a long answer with 漢 and e\u{301} that wraps ".repeat(5);
    let draw = |canvas: &mut Canvas| {
        canvas.begin_frame(54, 4);
        draw_minibuffer_query(canvas, rect, "Other answer: ", &query, query.len() / 2);
    };
    draw(&mut canvas);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            draw(&mut canvas);
        }
    });
    assert_eq!(allocations, 0);
}
