use super::*;
use crate::tui::buffer::InteractionReadiness;
use std::path::Path;

fn viewport_fixture(app: &App, source_end: usize, render_width: usize) -> ViewportPreview {
    ViewportPreview {
        lines: app.view.text.lines().map(str::to_owned).collect(),
        source_lines: app.view.source_lines.clone(),
        code_blocks: app.view.code_blocks.clone(),
        code_work: CodeWorkset::with_theme(crate::tui::faces::current()),
        highlighted_code: std::iter::repeat_with(|| None)
            .take(app.view.code_blocks.len())
            .collect(),
        source_start: 0,
        first_line: 1,
        point: None,
        source_end,
        render_width,
        cursor: 0,
        top: 0,
        wheel_scrolled: false,
        point_first: false,
        header_end: None,
        meta_points: Vec::new(),
        projection: Default::default(),
    }
}

#[test]
#[ignore = "pinned per-thread instruction comparison; run retained native tests"]
fn c905_document_idle_pass_profile() {
    use std::hint::black_box;
    let source = "#+begin_src rust\nfn example() {}\n#+end_src\n\n".repeat(512);
    let mut app = App::new(&source, Path::new("idle.org"), 170, 48);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while app.visible_code_waiting() || app.waiting_for_code_highlighting() {
        app.poll_code_highlighting();
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    crate::tui::preview::profile_idle_pass("document", || {
        black_box(app.visible_code_waiting());
        black_box(app.visible_code_waiting());
        black_box(app.poll_code_highlighting());
        black_box(app.waiting_for_code_highlighting());
    });
    let mut preview = viewport_fixture(&app, source.len(), 170);
    while preview.visible_code_waiting(&source, 0, 48) || preview.waiting_for_code_highlighting() {
        preview.poll_code_highlighting();
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    crate::tui::preview::profile_idle_pass("viewport", || {
        black_box(preview.visible_code_waiting(&source, 0, 48));
        black_box(preview.visible_code_waiting(&source, 0, 48));
        black_box(preview.poll_code_highlighting());
        black_box(preview.waiting_for_code_highlighting());
    });
}

fn settle_code(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while app.visible_code_waiting() || app.waiting_for_code_highlighting() {
        app.poll_code_highlighting();
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn settled_code_work_does_not_reenter_collection_or_demand() {
    let source = "#+begin_src rust\nfn example() {}\n#+end_src\n\n".repeat(512);
    let mut app = App::new(&source, Path::new("settled-code.org"), 100, 30);
    settle_code(&mut app);
    app.code_work.admission_entries = 0;
    let counts = (app.code_work.collections, app.code_work.demands);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!app.visible_code_waiting());
            assert!(!app.poll_code_highlighting());
            assert!(!app.waiting_for_code_highlighting());
            assert!(!app.interaction_pending());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!((app.code_work.collections, app.code_work.demands), counts);
    assert_eq!(app.code_work.admission_entries, 0, "settled App admission");
    // A changed viewport requests only the newly intersecting blocks.
    app.top = app.view.code_blocks[300].start_row;
    app.visible_code_waiting();
    assert!(app.code_work.demands > counts.1);
    assert!(app.highlighted_code[300].is_some());
    assert!(app.highlighted_code[200].is_none());
    settle_code(&mut app);
}

#[test]
fn settled_viewport_work_does_not_reenter_collection_or_demand() {
    let source = "#+begin_src rust\nfn example() {}\n#+end_src\n\n".repeat(512);
    let app = App::new(&source, Path::new("settled-viewport.org"), 100, 30);
    let mut preview =
        viewport_fixture(&app, source.len(), window::render_width(app.rendered_width));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while preview.admit_visible_code(&source, 0, 30).0 || preview.waiting_for_code_highlighting() {
        preview.poll_code_highlighting();
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    preview.code_work.admission_entries = 0;
    let counts = (preview.code_work.collections, preview.code_work.demands);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(preview.admit_visible_code(&source, 0, 30), (false, false));
            assert!(!preview.poll_code_highlighting());
            assert!(!preview.waiting_for_code_highlighting());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        (preview.code_work.collections, preview.code_work.demands),
        counts
    );
    assert_eq!(
        preview.code_work.admission_entries, 0,
        "settled viewport-stand-in admission"
    );
}

#[test]
fn styling_admission_collects_code_without_idle_collection() {
    let source = format!(
        "#+begin_src rust\n{}#+end_src\n",
        "fn example() {}\n".repeat(200)
    );
    let mut app = App::new(&source, Path::new("code-admission.org"), 100, 30);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while app.visible_code_waiting() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    // No ordinary poll ran: the final admission had to collect the result.
    assert!(app.highlighted_code[0].is_some());
    assert!(!app.waiting_for_code_highlighting());
    let block = app.view.code_blocks[0];
    let styled = app.highlighted_code_line(block.start_row + 1).unwrap();
    assert!(pere_text::strip_ansi(styled).contains("fn example() {}"));
}

#[test]
fn document_interaction_waits_for_layout_without_allocating() {
    let mut app = App::new("* Heading\nbody\n", Path::new("readiness.org"), 100, 30);
    assert!(!app.interaction_pending());
    assert!(!app.interaction_task_pending());
    app.record_resize(54, 30);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(app.interaction_pending());
            assert!(!app.interaction_task_pending());
        }
    });
    assert_eq!(allocations, 0);
}
