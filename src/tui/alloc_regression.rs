//! Allocation regressions for the warm redraw path.
//!
//! Each test warms its caches first, then counts the allocations the UI
//! thread makes over repeated frames with `count_allocations`, and asserts
//! zero, the invariant. A path that still allocates would assert its
//! measured count as a ceiling, recorded as debt in
//! docs/context/drawing-and-input.org under "Current implementation and
//! debt"; never raise one to make a change pass.

use super::*;
use crate::alloc_count::count_allocations;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

const FRAMES: usize = 20;

#[test]
fn warm_occurrence_preparation_and_stepping_do_not_allocate() {
    use super::search_ui::{OccurrenceResults, SearchOccurrence};
    const MATCHES: usize = 100_000;
    let text = "needle ".repeat(MATCHES);
    let matcher = Orderless::new("needle needle");
    let mut results = OccurrenceResults::default();
    let ((), cold) = count_allocations(|| {
        assert!(results.append_row(7, &text, &matcher));
    });
    assert_eq!(results.occurrences.len(), MATCHES);
    assert_eq!(results.paint_spans.len(), MATCHES);
    assert_eq!(
        std::mem::size_of::<SearchOccurrence>(),
        5 * std::mem::size_of::<usize>()
    );
    assert!(
        cold < 256,
        "flat occurrence preparation allocated {cold} times"
    );
    let retained = results.occurrences.capacity() * std::mem::size_of::<SearchOccurrence>()
        + results.paint_spans.capacity() * std::mem::size_of::<(usize, usize)>()
        + results.scratch.retained_numeric_bytes();
    // Include geometric spare capacity and the largest-row scratch, rather
    // than checking only the final occurrence and painted-span payload.
    assert!(
        retained < 40 * 1024 * 1024,
        "numeric arenas retain {retained} bytes"
    );
    assert_eq!(results.occurrences[MATCHES - 1].start, (MATCHES - 1) * 7);
    assert_eq!(results.occurrences[MATCHES - 1].end, (MATCHES - 1) * 7 + 6);
    let ((), warm) = count_allocations(|| {
        results.clear();
        results.append_row(7, &text, &matcher);
        results.select_from(7, 0, false);
        for _ in 0..MATCHES {
            results.step(1, true);
            results.rebase_if_wrapped(false);
        }
        results.switch_direction(true);
        for _ in 0..MATCHES {
            results.step(-1, true);
            results.rebase_if_wrapped(true);
        }
    });
    assert_eq!(warm, 0, "warm occurrence preparation or stepping allocated");
}

#[test]
fn warm_selected_occurrence_paint_does_not_allocate() {
    let text = "f xyz l";
    let matcher = Orderless::new("~fl xyz");
    let mut results = search_ui::OccurrenceResults::default();
    results.append_row(0, text, &matcher);
    results.select_from(0, 0, false);
    let mut frame = Canvas::new(54, 1);
    let mut paint = |frame: &mut Canvas| {
        frame.begin_frame(54, 1);
        frame.text_mapped(0, 0, text, 54);
        let occurrence = results.selected().unwrap();
        search_ui::patch_byte_spans(
            frame,
            0,
            &results.paint_spans[occurrence.paint_start..occurrence.paint_end],
            0,
            None,
            true,
        );
        results.step(1, true);
        results.rebase_if_wrapped(false);
    };
    for _ in 0..FRAMES {
        paint(&mut frame);
    }
    let ((), count) = count_allocations(|| {
        for _ in 0..FRAMES {
            paint(&mut frame);
        }
    });
    assert_eq!(count, 0, "cached selected occurrence paint allocated");
}

#[test]
fn repeated_match_preparation_scales_with_input() {
    let matcher = Orderless::new("needle needle");
    for count in [256, 512, 1024] {
        let text = "needle ".repeat(count);
        let mut results = search_ui::OccurrenceResults::default();
        let work = crate::search_pattern::count_occurrence_work(|| {
            assert!(results.append_row(7, &text, &matcher));
        });
        let budget = 64 * text.len();
        assert!(work <= budget, "{count} matches examined {work} units");
        assert_eq!(results.occurrences.len(), count);
        assert_eq!(results.paint_spans.len(), count);
        for (index, occurrence) in results.occurrences.iter().enumerate() {
            let start = index * 7;
            assert_eq!(
                (occurrence.row, occurrence.start, occurrence.end),
                (7, start, start + 6)
            );
            assert_eq!(
                &results.paint_spans[occurrence.paint_start..occurrence.paint_end],
                &[(start, start + 6)]
            );
        }

        // A repeated suffix scan uses the same matcher and accounting, but
        // examines a quadratic amount of input for this same row.
        let mut quadratic = search_ui::OccurrenceResults::default();
        let quadratic_work = crate::search_pattern::count_occurrence_work(|| {
            for index in 0..count {
                quadratic.clear();
                assert!(quadratic.append_row(7, &text[index * 7..], &matcher));
            }
        });
        assert!(
            quadratic_work > budget,
            "quadratic scan examined {quadratic_work} units"
        );
        assert_eq!(quadratic.occurrences.len(), 1);
        assert_eq!(quadratic.paint_spans, [(0, 6)]);
    }
}

fn document() -> String {
    let mut source = String::from("#+TITLE: Allocation regression\n");
    for index in 0..40 {
        source.push_str(&format!(
            "* Section {index}\nA paragraph with *bold* and =code= that is long enough to wrap \
             across the viewport at phone width and at desktop width.\n\n\
             | Field | Evidence |\n|-------+----------|\n\
             | case-{index} | A long table cell that wraps into several visual rows. |\n\n\
             #+begin_src rust\nfn case_{index}(input: usize) -> usize {{\n    input + {index}\n}}\n#+end_src\n\n"
        ));
    }
    source
}

fn document_frame(
    app: &mut App,
    presenter: &mut ScreenPresenter,
    frame: &mut Canvas,
    painted: &mut Vec<u8>,
) {
    frame.begin_frame(app.width, app.height);
    app.draw(frame).unwrap();
    super::draw_echo_area(frame, None, Some("echo"), None);
    painted.clear();
    presenter.present(painted, frame).unwrap();
}

/// Redraws until every source block highlight started by drawing has arrived
/// from its background thread, so a measured frame never installs one.
fn settle_highlighting(
    app: &mut App,
    presenter: &mut ScreenPresenter,
    frame: &mut Canvas,
    painted: &mut Vec<u8>,
) {
    // No deadline: a worker that finishes or exits ends the wait, so load
    // only makes it longer.
    loop {
        app.poll_code_highlighting();
        document_frame(app, presenter, frame, painted);
        if !app.waiting_for_code_highlighting() {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn page_sweep(
    app: &mut App,
    presenter: &mut ScreenPresenter,
    frame: &mut Canvas,
    painted: &mut Vec<u8>,
    warm_up: bool,
) {
    let page = half_page(app.viewport_height()) as isize;
    for step in 0..FRAMES {
        let direction = if step < FRAMES / 2 { 1 } else { -1 };
        app.apply_scroll_burst(ScrollBurst::Page(direction), direction * page);
        document_frame(app, presenter, frame, painted);
        if warm_up {
            settle_highlighting(app, presenter, frame, painted);
        }
    }
}

#[test]
fn warm_presenter_repaint_does_not_allocate() {
    let mut app = App::new(&document(), Path::new("alloc.org"), 100, 30);
    let mut presenter = ScreenPresenter::default();
    let mut frame = Canvas::default();
    let mut painted = Vec::with_capacity(64 * 1024);
    document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
    document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
    let ((), count) = count_allocations(|| {
        for _ in 0..FRAMES {
            painted.clear();
            // Each present takes the canvas's cells and hands back the
            // previous image, so the loop alternates two different frames
            // and every present encodes changed rows.
            presenter.present(&mut painted, &mut frame).unwrap();
        }
    });
    assert_eq!(count, 0, "warm ScreenPresenter::present allocated");
}

#[test]
fn in_budget_frame_timing_does_not_allocate() {
    use super::frame_timing::{FrameTimer, Trigger};
    let mut app = App::new(&document(), Path::new("alloc.org"), 100, 30);
    let mut presenter = ScreenPresenter::default();
    let mut frame = Canvas::default();
    let mut painted = Vec::with_capacity(64 * 1024);
    document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
    document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
    let key = Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    let mut timer = FrameTimer::default();
    let ((), count) = count_allocations(|| {
        for _ in 0..FRAMES {
            // Every mark the event loop makes for one frame, around a warm
            // present; each frame is timed with the real clock.
            let start = Instant::now();
            timer.input(start, Trigger::of(&key));
            timer.pass(Instant::now());
            timer.add_paced(Duration::ZERO);
            timer.drawing(start);
            timer.canvas(Instant::now());
            let writing = Instant::now();
            painted.clear();
            presenter.present(&mut painted, &mut frame).unwrap();
            // Over or within budget, the timing itself is plain values;
            // only the event loop's report for an outlier allocates.
            let _ = timer.presented(writing, Instant::now());
            let _ = presenter.last_written();
        }
    });
    assert_eq!(count, 0, "timing an in-budget frame allocated");
}

#[test]
fn current_line_highlight_does_not_allocate() {
    use super::current_line::CurrentLine;
    let mut app = App::new(&document(), Path::new("alloc.org"), 100, 30);
    let mut frame = Canvas::new(100, 30);
    // Shown: point has moved from where the view opened.
    app.current_line_frame();
    app.cursor += 1;
    // Warm: the canvas's palette holds the line's colour.
    app.current_line_frame().draw(&mut frame, 1, 99);
    let ((), count) = count_allocations(|| {
        for row in 0..FRAMES {
            // Decided once per frame, then drawn on point's row.
            let line = app.current_line_frame();
            line.draw(&mut frame, 1 + row % 20, 99);
            assert!(line.background().is_some());
        }
    });
    assert_eq!(count, 0, "the current-line highlight allocated");
}

#[test]
fn warm_document_redraw_does_not_allocate() {
    // Unchanged frames and half-page frames, FRAMES each, once the warm-up
    // has waited for the source block highlight threads: rows are decoded
    // into the warm canvas, the modeline is kept between frames, and the
    // header lays out a changed breadcrumb in its kept storage.
    for width in [100, 54] {
        let mut app = App::new(
            &document(),
            Path::new("/pere-alloc-fixture/alloc.org"),
            width,
            30,
        );
        let mut presenter = ScreenPresenter::default();
        let mut frame = Canvas::default();
        let mut painted = Vec::with_capacity(64 * 1024);
        document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
        settle_highlighting(&mut app, &mut presenter, &mut frame, &mut painted);
        page_sweep(&mut app, &mut presenter, &mut frame, &mut painted, true);
        let ((), unchanged) = count_allocations(|| {
            for _ in 0..FRAMES {
                document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
            }
        });
        let ((), paging) = count_allocations(|| {
            page_sweep(&mut app, &mut presenter, &mut frame, &mut painted, false);
        });
        assert_eq!(
            (unchanged, paging),
            (0, 0),
            "App::draw allocated at width {width}: (unchanged, paging)"
        );
        // The first source row at or below the top: a title row has none.
        let visible_line = app.view.source_lines[app.top..]
            .iter()
            .find_map(|line| *line)
            .unwrap()
            + app.source_line_base;
        let mut pulse_counts = [0; 2];
        for (index, line) in [visible_line, usize::MAX].into_iter().enumerate() {
            app.link_flash = Some(super::LinkPulse::new(line, "Section".to_owned()));
            let set_peak = |app: &mut App| {
                app.link_flash.as_mut().unwrap().started =
                    Instant::now() - Duration::from_millis(300);
            };
            set_peak(&mut app);
            document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
            let ((), count) = count_allocations(|| {
                for _ in 0..FRAMES {
                    set_peak(&mut app);
                    document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
                }
            });
            assert!(app.link_flash.as_ref().unwrap().active(Instant::now()));
            pulse_counts[index] = count;
        }
        assert_eq!(
            pulse_counts,
            [0, 0],
            "pulse draws at width {width} (visible, offscreen)"
        );
    }
}

#[test]
fn warm_heading_search_frame_allocation_ceiling() {
    let source = "#+SEQ_TODO: 待办(t) | 已办(d) e\u{301}\n\
                  * TODO heading result with a long title\n\
                  ** DONE another heading result with a long title\n\
                  ** 待办 wide keyword heading result\n\
                  ** 已办 custom keyword heading result\n\
                  ** e\u{301} combining keyword heading result\n";
    for width in [100, 54] {
        let mut app = App::new(
            source,
            Path::new("/pere-alloc-fixture/headings.org"),
            width,
            30,
        );
        app.start_outline_search();
        for ch in "heading".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let mut presenter = ScreenPresenter::default();
        let mut frame = Canvas::default();
        let mut painted = Vec::with_capacity(64 * 1024);
        frame.begin_frame(app.width, app.height);
        app.draw(&mut frame).unwrap();
        let rows = frame.text_rows();
        for keyword in ["TODO", "DONE", "待办", "已办", "e\u{301}"] {
            assert!(
                rows.iter().any(|row| row.trim_end().ends_with(keyword)),
                "{keyword} missing at {width}: {rows:#?}"
            );
        }
        super::draw_echo_area(&mut frame, None, Some("echo"), None);
        presenter.present(&mut painted, &mut frame).unwrap();
        document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
        let ((), count) = count_allocations(|| {
            for _ in 0..FRAMES {
                document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
            }
        });
        let ceiling = match width {
            100 => 1_720,
            54 => 2_260,
            _ => unreachable!(),
        };
        assert!(
            count <= ceiling,
            "heading search allocated {count} over {FRAMES} frames at width {width}, ceiling {ceiling}"
        );
    }
}

/// An Org document with links and anchors in paragraphs and in wrapped
/// table cells, which the fused pass covers.
fn linked_document() -> String {
    let mut source = String::from("* Links\n");
    for index in 0..40 {
        source.push_str(&format!(
            "** Part {index}\nSee [[https://example.com/{index}][the example site]] and \
             https://example.org/{index} for more, then <<part-{index}>> the anchor.\n\n\
             | Name | Where |\n|------+-------|\n\
             | one | [[#part-{index}][back to the part]] then a long cell that wraps across \
             rows with https://example.net/{index} inside |\n\n"
        ));
    }
    source
}

#[test]
fn warm_relayout_rows_and_link_hits_do_not_allocate() {
    // A relayout renders into the window's kept arenas and indexes the
    // rows, plain rows and link hits into kept buffers: once warm at both
    // widths, alternating them allocates nothing there.
    let mut app = App::new(
        &linked_document(),
        Path::new("/pere-alloc-fixture/links.org"),
        100,
        30,
    );
    for width in [54, 100, 54, 100] {
        app.reflow(width, 30);
    }
    assert!(app.view.links().len() > 100, "{}", app.view.links().len());
    let ((), relayouts) = count_allocations(|| {
        for width in [54, 100, 54, 100] {
            app.reflow(width, 30);
        }
    });
    assert_eq!(relayouts, 0, "App::reflow allocated");
    assert!(app.view.fallback.is_none());
    // Debt: a document with a title row and source blocks still builds the
    // title row's text and the list of highlighted blocks on every
    // relayout (docs/context/drawing-and-input.org). A ceiling, never raised.
    let mut app = App::new(
        &document(),
        Path::new("/pere-alloc-fixture/alloc.org"),
        100,
        30,
    );
    for width in [54, 100, 54, 100] {
        app.reflow(width, 30);
    }
    let ((), titled) = count_allocations(|| {
        for width in [54, 100, 54, 100] {
            app.reflow(width, 30);
        }
    });
    assert!(
        titled <= 40,
        "App::reflow allocated {titled} with a title row"
    );
}

/// Rust source for the source-scroll test: comments, a struct, an enum and
/// impl blocks with strings, matches and long lines, the same on every run.
fn rust_source() -> String {
    let mut source =
        String::from("//! Allocation regression fixture.\n\nuse std::collections::HashMap;\n\n");
    for index in 0..40 {
        source.push_str(&format!(
            "/// Record {index} keeps a name, a weight and tags; the doc comment is long enough to \
             pass the right edge at phone width.\n\
             #[derive(Clone, Debug, Default)]\n\
             pub struct Record{index} {{\n    name: String,\n    weight: u64,\n    tags: Vec<&'static str>,\n}}\n\n\
             pub enum Kind{index} {{\n    Plain,\n    Weighted(u64),\n    Tagged {{ tag: &'static str, depth: usize }},\n}}\n\n\
             impl Record{index} {{\n    pub fn describe(&self, kind: &Kind{index}) -> String {{\n        \
             match kind {{\n            Kind{index}::Plain => format!(\"{{}} ({index})\", self.name),\n            \
             Kind{index}::Weighted(extra) => format!(\"{{}} weighs {{}}\", self.name, self.weight + extra),\n            \
             Kind{index}::Tagged {{ tag, depth }} => format!(\"{{tag}}:{{depth}}:{{}}\", self.tags.join(\",\")),\n        \
             }}\n    }}\n\n    pub fn index(records: &[Self]) -> HashMap<&str, usize> {{\n        \
             records.iter().enumerate().map(|(position, record)| (record.name.as_str(), position + {index})).collect()\n    \
             }}\n}}\n\n"
        ));
    }
    source
}

/// Atomically write the source fixture under `root`, with a `.git` marker so
/// the view labels it `fixture.rs` whatever the checkout or temporary path.
fn rust_fixture_at(root: &Path) -> PathBuf {
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let path = root.join("fixture.rs");
    static STAGED: AtomicUsize = AtomicUsize::new(0);
    let staged = root.join(format!(
        "fixture.rs.{}.{}",
        std::process::id(),
        STAGED.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&staged, rust_source()).unwrap();
    std::fs::rename(&staged, &path).unwrap();
    path
}

/// Give each ordinary reader its own path so a test that intentionally
/// replaces the shared fixture cannot look like a file changing mid-load.
fn rust_fixture() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "pere-alloc-source-scroll-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    rust_fixture_at(&root)
}

fn rust_fixture_shared() -> PathBuf {
    rust_fixture_at(&std::env::temp_dir().join("pere-alloc-source-scroll-shared"))
}

#[test]
fn the_fixture_is_whole_when_tests_stage_it_at_once() {
    let expected = rust_source();
    let threads: Vec<_> = (0..16)
        .map(|_| {
            thread::spawn(|| {
                for _ in 0..20 {
                    let path = rust_fixture_shared();
                    assert_eq!(std::fs::read_to_string(path).unwrap(), rust_source());
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(rust_fixture_shared()).unwrap(),
        expected
    );
}

#[test]
fn warm_source_scroll_does_not_allocate() {
    let link = FileLink {
        path: rust_fixture(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    for (width, height) in [(100, 30), (54, 30)] {
        let mut view = SourceView::open(&link, width, height).unwrap();
        view.wait_until("full source cache", |view| view.is_fully_cached());
        view.go_to(300);
        let mut presenter = ScreenPresenter::default();
        let mut frame = Canvas::default();
        let mut painted = Vec::with_capacity(64 * 1024);
        // Arrow frames, then page frames, which change the header's
        // breadcrumb of nested symbols.
        for (down, up) in [
            (KeyCode::Down, KeyCode::Up),
            (KeyCode::PageDown, KeyCode::PageUp),
        ] {
            let mut sweep = |view: &mut SourceView| {
                for step in 0..FRAMES {
                    let code = if step < FRAMES / 2 { down } else { up };
                    view.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
                    view.poll();
                    frame.begin_frame(width, height);
                    view.draw(&mut frame).unwrap();
                    super::draw_echo_area(&mut frame, None, None, None);
                    painted.clear();
                    presenter.present(&mut painted, &mut frame).unwrap();
                }
            };
            sweep(&mut view);
            let ((), count) = count_allocations(|| sweep(&mut view));
            // Every chunk near the screen is cached, so `request_visible`
            // asks for nothing, and the modeline is kept between frames.
            assert_eq!(count, 0, "warm source {down:?} frames allocated at {width}");
        }
    }
}

/// Every movement primitive a key, page, wheel tick or burst runs, on a
/// document and on a source view whose rows are all highlighted: moving
/// point and scrolling allocate nothing (drawing is measured above).
#[test]
fn movement_primitives_do_not_allocate() {
    let mut app = App::new(&document(), Path::new("alloc.org"), 100, 30);
    let link = FileLink {
        path: rust_fixture(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut view = SourceView::open(&link, 100, 30).unwrap();
    view.wait_until("full source cache", |view| view.is_fully_cached());
    fn sweep(window: &mut dyn PointMotion) {
        for step in 0..FRAMES {
            let direction = if step < FRAMES / 2 { 1 } else { -1 };
            window.move_point(direction);
            window.apply_move(motion::Move::HalfPages(direction));
            window.scroll(3 * direction);
            window.apply_scroll_burst(ScrollBurst::Wheel(direction, 5), 4 * direction);
            window.apply_scroll_burst(ScrollBurst::Page(direction), 20 * direction);
            window.recenter();
        }
        window.point_to_end();
        window.point_to_start();
    }
    for window in [&mut app as &mut dyn PointMotion, &mut view] {
        sweep(window);
        let ((), count) = count_allocations(|| sweep(window));
        assert_eq!(count, 0, "movement allocated");
    }
}
