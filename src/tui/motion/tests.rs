#[test]
fn source_line_motion_preserves_utf8_without_allocation() {
    struct TextPoint<'a> {
        text: &'a str,
        byte: usize,
    }
    impl super::CursorWindow for TextPoint<'_> {
        fn position_witness(&self, _: BufferId, _: FrameLayout) -> Option<Witness> {
            None
        }
        fn character_point(&self) -> Option<(&str, usize)> {
            Some((self.text, self.byte))
        }
        fn put_character_point(&mut self, byte: usize) {
            self.byte = byte;
        }
    }
    use super::CursorWindow;
    let text = "α_β, 界!\nsecond line\n";
    let mut point = TextPoint { text, byte: 0 };
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        point.move_line_boundary(true);
        assert_eq!(text.as_bytes()[point.byte], b'\n');
        point.move_character(true);
        assert_eq!(&text[point.byte..], "second line\n");
        point.move_line_boundary(true);
        assert_eq!(&text[point.byte..], "\n");
        point.move_line_boundary(false);
        assert_eq!(&text[point.byte..], "second line\n");
        point.move_character(false);
        point.move_line_boundary(false);
        assert_eq!(point.byte, 0);
    });
    assert_eq!(allocations, 0);
}

use super::*;
use crate::alloc_count::count_allocations;
use crate::document::OutlineDocument;
use crate::document::mode::ORG_MODE;
use crate::position::Affinity;
use crate::test_fixtures::catalog;
use crate::tui::App;
use crate::tui::keymap::{Command, Keymap, Resolution};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{path::Path, sync::atomic::Ordering};

fn rows(point: usize, top: isize, end: usize, height: usize) -> WindowRows {
    WindowRows {
        point,
        top,
        start: 0,
        end,
        height,
    }
}

#[test]
fn text_point_motion_scrolls_at_the_edges_and_shows_end_padding() {
    let mut window = rows(0, 0, 100, 20);
    window.step(19, EndRule::Padded);
    assert_eq!((window.point, window.top), (19, 0));
    window.step(1, EndRule::Padded);
    assert_eq!((window.point, window.top), (20, 1));
    window.step(-10, EndRule::Padded);
    assert_eq!((window.point, window.top), (10, 1));
    window.step(-10, EndRule::Padded);
    assert_eq!((window.point, window.top), (0, 0));
    // The last row shows five blank rows below it.
    window.step(1000, EndRule::Padded);
    assert_eq!((window.point, window.top), (99, 85));
    assert_eq!(window.max_top(EndRule::Padded), 85);
}

#[test]
fn a_page_scrolls_the_window_from_the_top_row_too() {
    let mut window = rows(0, 0, 100, 20);
    window.page(20, EndRule::Padded);
    assert_eq!((window.point, window.top), (20, 20));
    window.page(20, EndRule::Padded);
    assert_eq!((window.point, window.top), (40, 40));
    // Point from mid-window keeps its screen row.
    let mut window = rows(5, 0, 100, 20);
    window.page(20, EndRule::Padded);
    assert_eq!((window.point, window.top), (25, 20));
    // The end rule holds and point reaches the last row.
    window.page(1000, EndRule::Padded);
    assert_eq!((window.point, window.top), (99, 85));
}

struct Window(WindowRows, RecenterCycle);

impl PointMotion for Window {
    fn motion_options(&self) -> MotionOptions {
        MotionOptions::TEXT
    }
    fn window_rows(&self) -> WindowRows {
        self.0
    }
    fn set_window_rows(&mut self, rows: WindowRows, _moved: Moved) {
        self.0 = rows;
    }
    fn recenter_cycle(&mut self) -> &mut RecenterCycle {
        &mut self.1
    }
}

#[test]
fn cell_edge_reveal_requires_progress_from_the_viewport_owner() {
    struct Clamped(Window);
    impl PointMotion for Clamped {
        fn motion_options(&self) -> MotionOptions {
            self.0.motion_options()
        }
        fn window_rows(&self) -> WindowRows {
            self.0.window_rows()
        }
        fn set_window_rows(&mut self, _: WindowRows, _: Moved) {}
        fn recenter_cycle(&mut self) -> &mut RecenterCycle {
            self.0.recenter_cycle()
        }
    }
    for (forward, initial) in [(true, rows(8, 0, 100, 10)), (false, rows(11, 10, 100, 10))] {
        let mut clamped = Clamped(Window(initial, RecenterCycle::default()));
        let mut moving = Window(initial, RecenterCycle::default());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert!(!reveal_cell_edge(&mut clamped, forward, 1));
            assert!(reveal_cell_edge(&mut moving, forward, 1));
        });
        assert_eq!(allocations, 0);
        assert_eq!(clamped.window_rows().top, initial.top);
        assert_eq!(clamped.window_rows().point, initial.point);
        assert_eq!(moving.window_rows().point, initial.point);
    }
}

#[test]
fn start_context_reveal_preserves_point_and_respects_window_height() {
    for height in [0, 1, 2, 20] {
        let mut window = Window(rows(1, 1, 100, height), RecenterCycle::default());
        window.keep_point_visible_with_start_context(Some(1));
        assert_eq!(window.0.point, 1);
        assert_eq!(window.0.top, if height >= 2 { 0 } else { 1 });
    }
    let mut window = Window(rows(2, 2, 100, 20), RecenterCycle::default());
    window.keep_point_visible_with_start_context(Some(1));
    assert_eq!(window.0.top, 2);
    window.0.start = 5;
    window.0.point = 6;
    window.0.top = 6;
    window.keep_point_visible_with_start_context(Some(6));
    assert_eq!(window.0.top, 5);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            window.0.top = 6;
            window.keep_point_visible_with_start_context(Some(6));
            assert_eq!(window.0.top, 5);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn the_first_space_from_the_top_scrolls_a_whole_page() {
    let mut window = Window(rows(0, 0, 100, 20), RecenterCycle::default());
    window.apply_move(Move::Page);
    assert_eq!((window.0.point, window.0.top), (20, 20));
    window.apply_move(Move::Page);
    assert_eq!((window.0.point, window.0.top), (40, 40));
}

#[test]
fn list_point_motion_ends_flush_and_only_reveals() {
    let mut window = rows(0, 0, 100, 20);
    window.step(1000, EndRule::Flush);
    assert_eq!((window.point, window.top), (99, 80));
    // A top a resize left past the end stays while point is on screen.
    let mut window = rows(95, 90, 100, 20);
    window.step(-1, EndRule::Flush);
    assert_eq!((window.point, window.top), (94, 90));
}

#[test]
fn a_preview_top_above_its_first_row_is_kept_until_the_wheel() {
    let mut window = rows(3, -5, 50, 20);
    window.step(1, EndRule::Flush);
    assert_eq!((window.point, window.top), (4, -5));
    window.scroll(1, MotionOptions::PREVIEW);
    assert_eq!((window.point, window.top), (4, 0));
}

#[test]
fn the_wheel_moves_the_top_and_drags_point_only_at_the_edges() {
    let mut window = rows(5, 0, 100, 20);
    window.scroll(3, MotionOptions::TEXT);
    assert_eq!((window.point, window.top), (5, 3));
    window.scroll(10, MotionOptions::TEXT);
    assert_eq!((window.point, window.top), (13, 13));
    window.scroll(1000, MotionOptions::TEXT);
    assert_eq!((window.point, window.top), (85, 85));
    window.scroll(1000, MotionOptions::LIST);
    assert_eq!((window.point, window.top), (85, 80));
}

#[test]
fn the_wheel_over_a_list_that_fits_moves_the_selection() {
    let mut list = rows(2, 0, 10, 20);
    list.scroll(1, MotionOptions::LIST);
    assert_eq!((list.point, list.top), (3, 0));
    let mut text = rows(2, 0, 10, 20);
    text.scroll(1, MotionOptions::TEXT);
    assert_eq!((text.point, text.top), (2, 0));
}

#[test]
fn motion_stays_inside_a_narrowing() {
    let mut window = WindowRows {
        point: 45,
        top: 40,
        start: 40,
        end: 60,
        height: 10,
    };
    window.step(-100, EndRule::Padded);
    assert_eq!((window.point, window.top), (40, 40));
    window.go_end(EndRule::Padded);
    assert_eq!((window.point, window.top), (59, 55));
    window.scroll(-100, MotionOptions::TEXT);
    assert_eq!((window.point, window.top), (49, 40));
    window.go_end(EndRule::Flush);
    assert_eq!((window.point, window.top), (59, 50));
    window.go_start();
    assert_eq!((window.point, window.top), (40, 40));
}

#[test]
fn recenter_cycles_middle_top_bottom_within_the_end_rule() {
    let mut cycle = RecenterCycle::default();
    let mut window = rows(50, 45, 100, 20);
    let row = cycle.next_row(20);
    window.put_point_on(row, EndRule::Padded);
    assert_eq!(window.top, 40);
    let row = cycle.next_row(20);
    window.put_point_on(row, EndRule::Padded);
    assert_eq!(window.top, 50);
    let row = cycle.next_row(20);
    window.put_point_on(row, EndRule::Padded);
    assert_eq!(window.top, 31);
    cycle.reset();
    assert_eq!(cycle.next_row(20), 10);
    let mut end = rows(98, 80, 100, 20);
    end.put_point_on(10, EndRule::Padded);
    assert_eq!(end.top, 85);
    end.put_point_on(10, EndRule::Flush);
    assert_eq!(end.top, 80);
}

#[test]
fn centring_past_the_end_is_an_option() {
    let mut window = rows(98, 0, 100, 20);
    window.center(EndRule::Padded, false);
    assert_eq!(window.top, 85);
    window.center(EndRule::Padded, true);
    assert_eq!(window.top, 88);
}

#[test]
fn a_jump_centres_an_entry_whose_subtree_fits() {
    // Heading on row 50, subtree to row 54, in a 20-row window.
    let mut window = rows(50, 0, 200, 20);
    window.place_jump(54, EndRule::Padded);
    assert_eq!(window.point as isize - window.top, 10);
    // A subtree 15 rows tall fits only with the heading raised.
    window.place_jump(65, EndRule::Padded);
    assert_eq!(window.point as isize - window.top, 5);
    // Exactly the window's height: the heading on the top row.
    window.place_jump(70, EndRule::Padded);
    assert_eq!(window.top, 50);
}

#[test]
fn a_jump_puts_a_subtree_taller_than_the_window_one_fifth_down() {
    let mut window = rows(50, 0, 200, 20);
    window.place_jump(71, EndRule::Padded);
    assert_eq!(window.point as isize - window.top, 4);
    let mut list = rows(50, 0, 200, 20);
    list.place_jump(150, EndRule::Flush);
    assert_eq!(list.point as isize - list.top, 4);
}

#[test]
fn a_jump_near_the_end_keeps_the_end_rule() {
    // Centring row 98 would need a top of 88; a text window stops at
    // its padded end, a list at its last row.
    let mut window = rows(98, 0, 100, 20);
    window.place_jump(100, EndRule::Padded);
    assert_eq!(window.top, 85);
    window.place_jump(100, EndRule::Flush);
    assert_eq!(window.top, 80);
    // Near the start the top stays at the first row.
    let mut start = rows(3, 10, 100, 20);
    start.place_jump(4, EndRule::Padded);
    assert_eq!(start.top, 0);
}

#[test]
fn a_jump_in_a_tiny_window_keeps_point_on_screen() {
    for height in 0..5 {
        for entry_end in [11, 12, 50] {
            let mut window = rows(10, 0, 100, height);
            window.place_jump(entry_end, EndRule::Padded);
            let row = window.point as isize - window.top;
            assert!(
                (0..height.max(1) as isize).contains(&row),
                "height {height}, entry end {entry_end}: row {row}"
            );
        }
    }
    // Too tall for a 4-row window: one fifth down is the top row.
    let mut window = rows(10, 0, 100, 4);
    window.place_jump(50, EndRule::Padded);
    assert_eq!(window.top, 10);
    // A one-row entry in 4 rows is centred.
    window.place_jump(11, EndRule::Padded);
    assert_eq!(window.top, 8);
}

#[test]
fn scroll_keys_are_one_binding_for_every_window() {
    assert_eq!(scroll_key_move(KeyCode::Down), Some(Move::Lines(1)));
    assert_eq!(scroll_key_move(KeyCode::PageUp), Some(Move::HalfPages(-1)));
    assert_eq!(scroll_key_move(KeyCode::Char(' ')), Some(Move::Page));
    assert_eq!(scroll_key_move(KeyCode::Char('j')), None);
}

struct Levels(Vec<usize>);
impl OutlineLevels for Levels {
    fn entry_count(&self) -> usize {
        self.0.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self.0[entry]
    }
}

#[test]
fn siblings_and_parents_follow_the_levels_inside_the_range() {
    //                   0  1  2  3  4  5  6
    let levels = Levels(vec![1, 2, 3, 2, 1, 2, 2]);
    let all = 0..levels.entry_count();
    assert_eq!(levels.sibling(1, true, all.clone()), Some(3));
    assert_eq!(levels.sibling(3, true, all.clone()), None);
    assert_eq!(levels.sibling(3, false, all.clone()), Some(1));
    assert_eq!(levels.sibling(0, true, all.clone()), Some(4));
    assert_eq!(levels.sibling(0, true, 0..4), None);
    assert_eq!(levels.sibling(5, false, 5..7), None);
    assert_eq!(levels.parent(2, all.clone()), Some(1));
    assert_eq!(levels.parent(6, all.clone()), Some(4));
    assert_eq!(levels.parent(6, 5..7), None);
    assert_eq!(levels.parent(0, all), None);
    assert_eq!(levels.subtree_end(0), 4);
    assert_eq!(levels.subtree_end(1), 3);
    assert_eq!(levels.subtree_end(2), 3);
    assert_eq!(levels.subtree_end(4), 7);
    assert_eq!(levels.subtree_end(6), 7);
}

#[test]
fn the_next_entry_is_strictly_after_point_and_the_previous_strictly_before() {
    let entries = [2, 10, 30];
    let row = |index: usize| entries[index];
    assert_eq!(entry_after(3, row, 0, true), Some(0));
    assert_eq!(entry_after(3, row, 2, true), Some(1));
    assert_eq!(entry_after(3, row, 30, true), None);
    assert_eq!(entry_after(3, row, 10, false), Some(0));
    assert_eq!(entry_after(3, row, 11, false), Some(1));
    assert_eq!(entry_after(3, row, 2, false), None);
}

struct HeadingsToo;
impl pere_core::mode::ParagraphLines for HeadingsToo {
    fn separates(&self, line: &str) -> bool {
        line.trim().is_empty() || line.starts_with("* ")
    }
}

fn landed(text: &str, point: usize, forward: bool) -> Vec<usize> {
    super::paragraph_landings(text, point, forward, &pere_core::mode::BlankLines)
        .into_iter()
        .flatten()
        .collect()
}

#[test]
fn paragraphs_stop_on_the_separator_line_after_and_before() {
    let text = "one\ntwo\n\nthree\nfour\n\n\nfive\n";
    // Forward from inside the first paragraph: the blank line after it.
    assert_eq!(landed(text, 1, true), [8, 0]);
    // From the blank line: the next paragraph's end.
    assert_eq!(landed(text, 8, true), [20, 9]);
    // From a run of blank lines the whole run is skipped.
    assert_eq!(landed(text, 20, true), [text.len(), 22]);
    // Backward from inside the second paragraph, and from its first line.
    assert_eq!(landed(text, 12, false), [8, 9]);
    assert_eq!(landed(text, 9, false), [0]);
    assert!(landed(text, 0, false).is_empty());
    // From the last paragraph back over the blank run to the first separator.
    assert_eq!(landed(text, 22, false), [8, 9]);
}

#[test]
fn a_mode_rule_makes_headings_separate_paragraphs() {
    let text = "* Head\nbody\nmore\n* Next\ntail\n";
    let landings = |point, forward| {
        super::paragraph_landings(text, point, forward, &HeadingsToo)
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
    };
    assert_eq!(landings(0, true), [17, 7]);
    assert_eq!(landings(8, true), [17, 7]);
    assert_eq!(landings(26, false), [17, 24]);
    assert_eq!(landings(10, false), [0, 7]);
    // Without the rule the heading is ordinary text.
    assert_eq!(landed(text, 0, true), [text.len(), 24]);
}

#[test]
fn paragraph_scan_reads_only_the_lines_it_walks() {
    let mut text = String::from("alpha\n\nbeta\n");
    text.push_str(&"x".repeat(1_000_000));
    let (landings, allocations) = crate::alloc_count::count_allocations(|| {
        super::paragraph_landings(&text, 1, true, &pere_core::mode::BlankLines)
    });
    assert_eq!(landings, [Some(6), Some(0)]);
    assert_eq!(allocations, 0);
}

#[test]
fn modes_answer_which_lines_separate_paragraphs() {
    use crate::document::mode::{MARKDOWN_MODE, ORG_MODE};
    use crate::mode::ModeCapabilities as _;
    use pere_lang::modes::RUST_MODE;
    use pere_syntax::prog::TEXT_MODE;
    for mode in [&ORG_MODE, &MARKDOWN_MODE] {
        assert!(mode.paragraph_lines().separates("** Heading"));
        assert!(mode.paragraph_lines().separates("  "));
        assert!(!mode.paragraph_lines().separates("body"));
    }
    for mode in [&RUST_MODE, &TEXT_MODE] {
        assert!(!mode.paragraph_lines().separates("* not a heading here"));
        assert!(mode.paragraph_lines().separates(""));
    }
}

#[test]
fn markdown_paragraph_motion_stops_at_headings_of_its_projection() {
    use super::move_paragraph_in;
    use crate::document::OutlineDocument;
    use crate::tui::App;
    use std::path::Path;
    let path = Path::new("paragraphs.md");
    let source = "# One\ntext one\nmore\n\n## Two\ntext two\n";
    let document =
        OutlineDocument::from_source(&crate::document::mode::MARKDOWN_MODE, source, path);
    let mut app = App::from_document(&document, path, 100, 30);
    let line = |app: &App| app.editor_origin().unwrap().line_column().0;
    assert_eq!(line(&app), 1);
    // The heading starts the paragraph and the blank line ends it; the next
    // heading line is a separator too, so the last paragraph ends the text.
    // Backward from there skips the heading and blank line and lands on the
    // first heading, and forward again stops on the blank line.
    for (forward, expected) in [(true, 4), (true, 6), (false, 1), (true, 4)] {
        move_paragraph_in(&mut app, forward);
        assert_eq!(line(&app), expected, "forward {forward}");
    }
}

/// A view that takes point only on some bytes, as one that shows no stop on
/// a separator line.
struct Refusing<'a> {
    text: &'a str,
    point: usize,
    refused: &'a [usize],
    window: Window,
}

impl super::CursorWindow for Refusing<'_> {
    fn position_witness(&self, _: BufferId, _: FrameLayout) -> Option<Witness> {
        None
    }
    fn character_hit(&self) -> Option<crate::tui::cell_map::Hit> {
        Some(crate::tui::cell_map::Hit {
            byte: self.point,
            affinity: Affinity::Before,
        })
    }
    fn character_point(&self) -> Option<(&str, usize)> {
        Some((self.text, self.point))
    }
    fn buffer_text(&self) -> Option<&str> {
        Some(self.text)
    }
    fn put_character_point(&mut self, byte: usize) {
        if !self.refused.contains(&byte) {
            self.point = byte;
        }
    }
}

impl PointMotion for Refusing<'_> {
    fn motion_options(&self) -> MotionOptions {
        self.window.motion_options()
    }
    fn window_rows(&self) -> WindowRows {
        self.window.window_rows()
    }
    fn set_window_rows(&mut self, rows: WindowRows, moved: Moved) {
        self.window.set_window_rows(rows, moved);
    }
    fn recenter_cycle(&mut self) -> &mut RecenterCycle {
        self.window.recenter_cycle()
    }
}

#[test]
fn a_separator_without_a_position_lands_on_the_paragraphs_first_line() {
    let text = "one\ntwo\n\nthree\nfour\n\nfive\n";
    // Blank lines start at bytes 8 and 20. Forward from "one": the blank at
    // 8 has no position, so point lands on the paragraph's first line, "one"
    // at byte 0, which is not ahead of point; point stays only when nothing
    // ahead is available. From "three" the fallback is "three" itself.
    let at = |point, forward, refused: &[usize]| {
        let mut view = Refusing {
            text,
            point,
            refused,
            window: Window(rows(0, 0, 100, 10), RecenterCycle::default()),
        };
        super::move_paragraph_in(&mut view, forward);
        view.point
    };
    // With the separator available, point lands on it.
    assert_eq!(at(9, true, &[]), 20);
    // Without it, point lands on the first line of the paragraph walked; from
    // "four" that is behind point, so the motion stops where it is.
    assert_eq!(at(9, true, &[20]), 9);
    assert_eq!(at(0, true, &[8]), 0);
    // Backward: the separator before "three" is refused; the paragraph's
    // first line, "three", is behind point and is taken.
    assert_eq!(at(15, false, &[8]), 9);
    assert_eq!(at(15, false, &[]), 8);
}

#[test]
fn paragraph_keys_leave_generated_front_matter_for_body() {
    let card = "#+title: Card title\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C1\n:GROUPS: C2\n:DEPENDS_ON: C3\n:END:\n* Body\nText\n";
    for (file, text, front_rows) in [
        ("title.org", "#+title: Document\nBody text\n", 1),
        ("card.org", card, 3),
    ] {
        let path = Path::new(file);
        let document = OutlineDocument::from_source(&ORG_MODE, text, path);
        for width in [54, 100] {
            for row in 0..front_rows {
                let mut app = App::from_document(&document, path, width, 30);
                app.set_point_row(row);
                let mut keymap = Keymap::document_defaults(catalog());
                for (code, command, expected) in [
                    (KeyCode::Up, Command::BackwardParagraph, row),
                    (KeyCode::Down, Command::ForwardParagraph, front_rows),
                ] {
                    assert_eq!(
                        keymap.feed(KeyEvent::new(code, KeyModifiers::CONTROL)),
                        Resolution::Command(command)
                    );
                    let before = app.view.row_boundary_queries.load(Ordering::Relaxed);
                    let (_, allocations) = count_allocations(|| {
                        move_paragraph_in(&mut app, command == Command::ForwardParagraph)
                    });
                    let queries = app.view.row_boundary_queries.load(Ordering::Relaxed) - before;
                    assert!(queries <= usize::from(code == KeyCode::Down));
                    assert_eq!(allocations, 0);
                    assert_eq!(app.cursor, expected, "{file}, width {width}, {command:?}");
                }
            }
        }
    }
}

#[test]
fn paragraph_motion_bounds_unpositioned_body_queries() {
    let path = Path::new("borders.org");
    let mut text = String::from("#+title: Borders\n");
    for _ in 0..4096 {
        text.push_str("|---+---|\n");
    }
    text.push_str("| a | b |\n");
    let document = OutlineDocument::from_source(&ORG_MODE, &text, path);
    let mut app = App::from_document(&document, path, 100, 30);
    let body = app.view.meta_rows;
    assert!(app.view.source_lines.len() > 4096);
    assert!(!app.row_has_position(body));
    for forward in [false, true] {
        let before = app.view.row_boundary_queries.load(Ordering::Relaxed);
        let (_, allocations) = count_allocations(|| move_paragraph_in(&mut app, forward));
        let queries = app.view.row_boundary_queries.load(Ordering::Relaxed) - before;
        assert!(
            queries <= usize::from(forward),
            "forward {forward}: {queries} queries"
        );
        assert_eq!(allocations, 0);
        if forward {
            assert_ne!(app.cursor, 0);
        } else {
            assert_eq!(app.cursor, 0);
        }
    }
}

#[test]
fn paragraph_key_leaves_title_above_table_border() {
    let text = "#+title: T\n|---+---|\n| a | b |\n|---+---|\n| 1 | 2 |\n\nPara\n";
    let path = Path::new("title-table.org");
    let document = OutlineDocument::from_source(&ORG_MODE, text, path);
    for width in [54, 100] {
        let mut app = App::from_document(&document, path, width, 30);
        let mut keymap = Keymap::document_defaults(catalog());
        let key = KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL);
        assert_eq!(
            keymap.feed(key),
            Resolution::Command(Command::ForwardParagraph)
        );
        move_paragraph_in(&mut app, true);
        assert_ne!(app.cursor, 0, "width {width}");
    }
}
