use super::super::{App, ScreenPresenter};
use super::*;
use crate::target_selection::containing_entry;
use std::path::Path;

pub(in crate::tui) struct LabelGate {
    started: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl LabelGate {
    pub(in crate::tui) fn hold(&self) {
        let _ = self.started.send(());
        let _ = self.release.lock().unwrap().recv();
    }
}

pub(in crate::tui) fn held_labels() -> (
    std::sync::Arc<LabelGate>,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (started, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release) = std::sync::mpsc::channel();
    (
        std::sync::Arc::new(LabelGate {
            started,
            release: std::sync::Mutex::new(release),
        }),
        started_rx,
        release_tx,
    )
}

#[test]
fn containing_entry_selects_the_innermost_extent_or_none() {
    // outer 1..=8 { inner 2..=4, deeper 3..=3 } gap 9, last 10..=10.
    let entry = |line, end_line, depth| pere_syntax::outline::Symbol {
        line,
        end_line,
        depth,
        ..Default::default()
    };
    let outline = vec![
        entry(1, 8, 0),
        entry(2, 4, 1),
        entry(3, 3, 2),
        entry(10, 10, 0),
    ];
    let at = |line| containing_entry(&outline, line);
    assert_eq!(at(1), Some(0));
    assert_eq!(at(2), Some(1));
    assert_eq!(at(3), Some(2));
    assert_eq!(at(4), Some(1));
    // After the inner entry ends, its parent still contains the line.
    assert_eq!(at(5), Some(0));
    assert_eq!(at(8), Some(0));
    // A gap belongs to no entry, and the following one is not chosen.
    assert_eq!(at(9), None);
    assert_eq!(at(10), Some(3));
    assert_eq!(at(11), None);
    assert_eq!(
        containing_entry(&Vec::<pere_syntax::outline::Symbol>::new(), 1),
        None
    );
}

#[test]
fn child_folds_use_the_supplied_scope_when_point_is_outside_entries() {
    let entry = |line, end_line, depth| pere_syntax::outline::Symbol {
        line,
        end_line,
        depth,
        ..Default::default()
    };
    let outline = vec![entry(2, 5, 0), entry(3, 4, 1), entry(8, 10, 0)];
    for point in [1, 6, 7, 11] {
        for fold in [false, true] {
            let mut edits = Vec::new();
            assert!(fold_children(
                &outline,
                containing_entry(&outline, point),
                fold,
                |entry| (0..2).contains(&entry),
                |key, fold| edits.push((key, fold))
            ));
            assert_eq!(
                edits,
                [(outline.fold_key(0), fold), (outline.fold_key(1), fold)]
            );
        }
    }
}

#[test]
fn checked_tree_refresh_stops_before_visiting_later_entries() {
    use std::cell::Cell;
    struct Entries(Cell<usize>);
    impl OutlineLevels for Entries {
        fn entry_count(&self) -> usize {
            100_000
        }
        fn entry_level(&self, _: usize) -> usize {
            0
        }
    }
    impl TreeEntries for Entries {
        fn styled_row(&self, _: usize) -> &str {
            self.0.set(self.0.get() + 1);
            "match"
        }
        fn source_anchor(&self, row: usize) -> Option<usize> {
            Some(row)
        }
    }
    let entries = Entries(Cell::new(0));
    let mut search = TreeSearch {
        query: "match".into(),
        input_cursor: 5,
        matches: Vec::new(),
        selected: 0,
        origin_cursor: 0,
        origin_top: 0,
        direction: 1,
    };
    let mut checks = 0;
    let result = search.refresh_checked(&entries, 0..100_000, 0, false, || {
        checks += 1;
        if checks == 4 {
            Err("cancelled".into())
        } else {
            Ok(())
        }
    });
    assert_eq!(result, Err("cancelled".into()));
    assert_eq!(entries.0.get(), 3);
    assert_eq!(search.matches, [0, 1, 2]);
}

#[test]
fn warm_document_tree_redraw_does_not_allocate() {
    for width in [100, 54] {
        for (path, text) in [
            ("tree.org", "* Parent\n** Child\n* Other\n"),
            ("tree.md", "# Parent\n## Child\n# Other\n"),
            (
                "links.org",
                "* [[file:target.org][Link]]\n** Child\n* Other\n",
            ),
            ("links.md", "# [Link](target.org)\n## Child\n# Other\n"),
        ] {
            let mut app = App::new(text, Path::new(path), width, 30);
            app.enter_tree();
            let mut canvas = Canvas::default();
            let mut presenter = ScreenPresenter::default();
            let mut output = Vec::with_capacity(65536);
            let mut sweep = || {
                for _ in 0..20 {
                    app.tree_window().unwrap().move_point(1);
                    canvas.begin_frame(width, 30);
                    app.draw(&mut canvas).unwrap();
                    output.clear();
                    presenter.present(&mut output, &mut canvas).unwrap();
                }
            };
            sweep();
            let (_, count) = crate::alloc_count::count_allocations(sweep);
            assert_eq!(count, 0, "warm tree redraw allocated for {path} at {width}");
        }
    }
}

#[test]
fn row_cache_keys_invalidate_only_the_prepared_viewport() {
    let mut rows = TreeRows::default();
    let headings = Some(crate::render::HeadingDisplay::default());
    let mut rendered = 0;
    for (generation, width, theme, headings) in [
        (0, 100, 0, None),
        (0, 100, 0, None),
        (1, 100, 0, None),
        (1, 54, 0, None),
        (1, 54, 1, None),
        (1, 54, 1, headings),
    ] {
        rows.configure(120, generation, width, theme, headings);
        rows.prepare(3..8, |_, text| {
            text.push_str("heading");
            rendered += 1;
        });
        assert!(rows[0].is_empty());
        assert!(rows[100].is_empty());
        assert_eq!(rows[3], "heading");
    }
    assert_eq!(rendered, 25, "the identical configuration reused five rows");
}

#[test]
fn focus_attributes_preserve_colors_and_do_not_allocate() {
    use super::super::{canvas::Rect, current_line::cell_background};
    use pere_render::Face;
    struct Entries;
    impl OutlineLevels for Entries {
        fn entry_count(&self) -> usize {
            2
        }
        fn entry_level(&self, _: usize) -> usize {
            0
        }
    }
    impl TreeEntries for Entries {
        fn styled_row(&self, row: usize) -> &str {
            if row == 0 {
                "\x1b[38;2;81;175;239mSelected\x1b[0m"
            } else {
                "Other"
            }
        }
        fn source_anchor(&self, row: usize) -> Option<usize> {
            Some(row)
        }
    }
    for width in [30, 54] {
        let tree = OutlineTree::new(2);
        let mut canvas = Canvas::new(width + 2, 4);
        let viewport = TreeViewport {
            body_start: 0,
            height: 2,
            width,
        };
        let mut selected_fg = None;
        let mut paint = |focused, active| {
            canvas.begin_frame(width + 2, 4);
            tree.draw(
                &Entries,
                &mut canvas.region(Rect {
                    x: 1,
                    y: 1,
                    width,
                    height: 2,
                }),
                viewport,
                None,
                focused,
                active,
            );
            let selected = canvas.row(1)[1];
            let other = canvas.row(2)[1];
            assert_eq!(selected.attrs & Face::BOLD != 0, focused);
            assert_eq!(selected.attrs & Face::UNDERLINE, 0);
            assert_eq!(selected.attrs & Face::DIM != 0, !focused);
            assert_eq!(other.attrs & Face::DIM != 0, !focused);
            assert_eq!(other.attrs & (Face::BOLD | Face::UNDERLINE), 0);
            // An unselected window's tree dims its selected row as the
            // window's contents dim their current line.
            let line = if active {
                faces::SELECTED_LINE.bg
            } else {
                faces::SELECTED_LINE_INACTIVE.bg
            };
            assert_ne!(faces::SELECTED_LINE.bg, faces::SELECTED_LINE_INACTIVE.bg);
            assert_eq!(cell_background(&canvas, 1, 1), line);
            assert_eq!(*selected_fg.get_or_insert(selected.fg), selected.fg);
            assert_eq!(canvas.row(1)[0].attrs, 0, "patch stays inside its pane");
            assert_eq!(canvas.row(1)[width + 1].attrs, 0);
        };
        paint(true, true);
        paint(false, true);
        paint(false, false);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for (focused, active) in [(true, true), (false, true), (false, false)] {
                paint(focused, active);
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn tree_click_ignores_chrome_and_consumes_a_document_double_click() {
    let mut tree = OutlineTree::new(5);
    let view = TreeViewport {
        body_start: 1,
        height: 3,
        width: 54,
    };
    let now = Instant::now();
    assert_eq!(tree.click((0, 2), view, 5, now, true), None);
    assert_eq!(tree.cursor, 1);
    assert_eq!(
        tree.click((0, 2), view, 5, now + Duration::from_millis(100), true),
        Some(1)
    );
    assert_eq!(
        tree.click((0, 2), view, 5, now + Duration::from_millis(200), true),
        None
    );
    assert_eq!(tree.click((0, 4), view, 5, now, true), None);
    assert_eq!(tree.cursor, 1);
    assert!(tree.last_click.is_none());
}

#[test]
fn double_click_retains_first_row_after_viewport_moves() {
    let mut tree = OutlineTree::new(8);
    let first = TreeViewport {
        body_start: 1,
        height: 6,
        width: 54,
    };
    let moved = TreeViewport {
        body_start: 4,
        height: 3,
        width: 54,
    };
    let now = Instant::now();
    assert_eq!(tree.click((3, 2), first, 8, now, true), None);
    assert_eq!(
        tree.click((3, 2), moved, 8, now + Duration::from_millis(100), true),
        Some(1)
    );
    assert_eq!(tree.cursor, 1);
    assert_eq!(tree.click((3, 5), moved, 8, now, true), None);
    assert_eq!(
        tree.click((4, 5), moved, 8, now + Duration::from_millis(100), true),
        None
    );
}

#[test]
fn link_extents_require_successful_presentation_and_matching_geometry() {
    let mut tree = OutlineTree::new(4);
    let mut staged = tree.take_paint_extents();
    staged.push((1, 8));
    tree.stage_paint_extents(20, staged);
    assert_eq!(tree.painted_end(1, 20), None);
    tree.commit_paint_extents(true);
    assert_eq!(tree.painted_end(1, 20), Some(8));
    assert_eq!(tree.painted_end(2, 20), None);
    assert_eq!(tree.painted_end(1, 19), None);
    tree.top = 1;
    assert_eq!(tree.painted_end(1, 20), None);
    tree.top = 0;
    tree.commit_paint_extents(false);
    assert_eq!(tree.painted_end(1, 20), None);
}
