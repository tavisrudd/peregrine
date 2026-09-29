//! Allocation regressions for the warm redraw path.
//!
//! Each test warms its caches first, then counts the allocations the UI
//! thread makes over repeated frames with `count_allocations`. A zero
//! assertion is the invariant; a nonzero ceiling is recorded debt, listed in
//! performance.org under "Current implementation and debt". Lower a ceiling
//! when a change removes allocations; never raise one to make a change pass.

use super::*;
use crate::alloc_count::count_allocations;
use std::thread;

const FRAMES: usize = 20;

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

fn layout(app: &App) -> FrameLayout {
    FrameLayout::new(
        app.width,
        app.height,
        super::HEADER_ROWS,
        super::HEADER_ROWS + app.viewport_height(),
    )
}

fn document_frame(
    app: &mut App,
    presenter: &mut ScreenPresenter,
    frame: &mut Vec<u8>,
    painted: &mut Vec<u8>,
) {
    frame.clear();
    app.draw(frame).unwrap();
    painted.clear();
    presenter
        .present(painted, frame, layout(app), None, Some("echo"))
        .unwrap();
}

/// Redraws until every source block highlight started by drawing has arrived
/// from its background thread, so a measured frame never installs one.
fn settle_highlighting(
    app: &mut App,
    presenter: &mut ScreenPresenter,
    frame: &mut Vec<u8>,
    painted: &mut Vec<u8>,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.poll_code_highlighting();
        document_frame(app, presenter, frame, painted);
        if !app.waiting_for_code_highlighting() {
            return;
        }
        assert!(Instant::now() < deadline, "code highlighting never arrived");
        thread::sleep(Duration::from_millis(1));
    }
}

fn page_sweep(
    app: &mut App,
    presenter: &mut ScreenPresenter,
    frame: &mut Vec<u8>,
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
    let mut frame = Vec::with_capacity(64 * 1024);
    let mut painted = Vec::with_capacity(64 * 1024);
    document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
    document_frame(&mut app, &mut presenter, &mut frame, &mut painted);
    let layout = layout(&app);
    let ((), count) = count_allocations(|| {
        for _ in 0..FRAMES {
            painted.clear();
            presenter
                .present(&mut painted, &frame, layout, None, Some("echo"))
                .unwrap();
        }
    });
    assert_eq!(count, 0, "warm ScreenPresenter::present allocated");
}

#[test]
fn warm_document_redraw_allocation_ceiling() {
    // Measured 2026-09-29: (width, unchanged frames, paging frames), FRAMES
    // each, identical over 100 runs once the warm-up waits for the source
    // block highlight threads. The path is absolute, so its header label and
    // the counts are the same from every working directory: a relative path
    // is shown project-relative only when the test runs inside the checkout,
    // and that label drew one allocation fewer per frame at width 100.
    // Visible Org emphasis markers (C69) lengthen the fixture's paragraph
    // rows by their SGR escapes, so the ANSI row path's strings grow once
    // more on those rows: about two allocations per frame, no new work.
    for (width, unchanged_ceiling, paging_ceiling) in [(100, 3_760, 3_629), (54, 3_540, 3_743)] {
        let mut app = App::new(
            &document(),
            Path::new("/ov-alloc-fixture/alloc.org"),
            width,
            30,
        );
        let mut presenter = ScreenPresenter::default();
        let mut frame = Vec::with_capacity(64 * 1024);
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
        assert!(
            unchanged <= unchanged_ceiling && paging <= paging_ceiling,
            "App::draw allocations rose at width {width}: unchanged {unchanged}, paging {paging}"
        );
    }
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

/// Write the fixture under the temporary directory with a `.git` marker, so
/// the view labels it `fixture.rs` whatever the checkout or temporary path:
/// the label's length changes the allocation count.
fn rust_fixture() -> PathBuf {
    let root = std::env::temp_dir().join("ov-alloc-source-scroll");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let path = root.join("fixture.rs");
    let staged = root.join(format!("fixture.rs.{}", std::process::id()));
    std::fs::write(&staged, rust_source()).unwrap();
    std::fs::rename(&staged, &path).unwrap();
    path
}

#[test]
fn warm_source_scroll_allocation_ceiling() {
    let link = FileLink {
        path: rust_fixture(),
        revision: None,
        line: None,
        search: None,
    };
    let (width, height) = (100, 30);
    let mut view = SourceView::open(&link, width, height).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !view.is_fully_cached() && Instant::now() < deadline {
        view.poll();
        thread::sleep(Duration::from_millis(1));
    }
    assert!(view.is_fully_cached(), "full source cache did not arrive");
    view.go_to(300);
    let mut presenter = ScreenPresenter::default();
    let mut frame = Vec::with_capacity(64 * 1024);
    let mut painted = Vec::with_capacity(64 * 1024);
    let mut sweep = |view: &mut SourceView| {
        for step in 0..FRAMES {
            let code = if step < FRAMES / 2 {
                KeyCode::Down
            } else {
                KeyCode::Up
            };
            view.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
            view.poll();
            frame.clear();
            view.draw(&mut frame).unwrap();
            painted.clear();
            let (_, _, body_start, viewport) = view.panel_geometry();
            presenter
                .present(
                    &mut painted,
                    &frame,
                    FrameLayout::new(width, height, 1, body_start + viewport),
                    None,
                    None,
                )
                .unwrap();
        }
    };
    sweep(&mut view);
    let ((), count) = count_allocations(|| sweep(&mut view));
    // Measured 2026-09-29 over FRAMES arrow frames at 100x30 on the fixed
    // fixture, the same in debug and release builds and for any checkout or
    // temporary directory.
    assert!(
        count <= 4_303,
        "warm source scroll allocations rose: {count}"
    );
}
