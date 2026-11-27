use super::*;
use crate::document::mode::ORG_MODE;
use crate::document::prepared_text::Projection;
use crate::document::prepared_text::SourceFace;
use crate::position::Affinity;
use crate::test_fixtures::activate_catalog_faces;
use pere_syntax::prog::FUNDAMENTAL_MODE;

use std::sync::{
    Condvar, Mutex,
    atomic::{AtomicUsize, Ordering},
};

pub(in crate::tui) struct RenderGate {
    count: AtomicUsize,
    attempts: AtomicUsize,
    state: Mutex<(bool, bool)>,
    changed: Condvar,
    switch_theme: bool,
}
impl RenderGate {
    fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            attempts: AtomicUsize::new(0),
            state: Mutex::new((false, false)),
            changed: Condvar::new(),
            switch_theme: false,
        }
    }
    pub(super) fn attempt(&self) {
        let _state = self.state.lock().unwrap();
        self.attempts.fetch_add(1, Ordering::SeqCst);
        self.changed.notify_all();
    }
    pub(super) fn production(&self) {
        if self.count.fetch_add(1, Ordering::SeqCst) == 0 {
            let mut state = self.state.lock().unwrap();
            state.0 = true;
            self.changed.notify_all();
            while !state.1 {
                state = self.changed.wait(state).unwrap();
            }
            if self.switch_theme {
                activate_test_theme_b();
            }
        }
    }
    fn wait_owner(&self) {
        let mut state = self.state.lock().unwrap();
        while !state.0 {
            state = self.changed.wait(state).unwrap();
        }
    }
    fn wait_attempts(&self, count: usize) {
        let mut state = self.state.lock().unwrap();
        while self.attempts.load(Ordering::SeqCst) < count {
            state = self.changed.wait(state).unwrap();
        }
    }
    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.1 = true;
        self.changed.notify_all();
    }
}

fn activate_test_theme_b() {
    let (file, problems) = crate::tui::theme::parse_faces_file(
        "[themes.b]\nhide-emphasis-markers = false\norg-level-1 = { fg = \"#ff0000\" }\norg-todo = { fg = \"#ff00ff\" }\nlink = { fg = \"#00ff00\" }\n",
    );
    assert!(problems.is_empty(), "{problems:?}");
    faces::activate(&[&file.themes["b"]]);
}

#[test]
fn preview_keeps_fundamental_text_inside_org_markers_as_ordinary_rows() {
    let source = "before\n#+begin_src sh\nbody\n#+end_src\nafter\n";
    let path = Path::new("plain.txt");
    let inside = source.find("body").unwrap() + 2;
    let plain = OutlineDocument::from_source(&FUNDAMENTAL_MODE, source, path);
    let org = OutlineDocument::from_source(&ORG_MODE, source, path);
    let plain_app = App::from_document(&plain, path, 54, 30);
    let org_app = App::from_document(&org, path, 54, 30);
    assert_eq!(
        plain_app.whole_block_end(0, inside, 30, PREVIEW_BLOCK_CAP),
        inside
    );
    assert!(org_app.whole_block_end(0, inside, 30, PREVIEW_BLOCK_CAP) > inside);
}

#[test]
fn retained_render_keeps_captured_theme_across_aba() {
    use std::sync::mpsc;

    activate_catalog_faces();
    for (source, fallback) in [
        (
            "#+title: Distinct\n* TODO Heading\nA *bold* [[file:target.org][linked]] paragraph.\n",
            false,
        ),
        (
            "#+title: Distinct\n* TODO Heading\nA *bold* [[file:target.org][linked]] paragraph. $$x$$\n",
            true,
        ),
    ] {
        let path = Path::new("theme-race.org");
        let fresh = App::new(source, path, 54, 30);
        assert_eq!(fresh.view.fallback.is_some(), fallback);
        let mut app = App::new(source, path, 100, 30);
        let gate = Arc::new(RenderGate {
            switch_theme: true,
            ..RenderGate::new()
        });
        app.render_gate = Some(gate.clone());
        let (done_tx, done_rx) = mpsc::channel();
        let (restore_tx, restore_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            activate_catalog_faces();
            app.prepare_retained_render(54, 30, &crate::worker::WorkerPermit::for_test())
                .unwrap();
            done_tx.send(()).unwrap();
            restore_rx.recv().unwrap();
            activate_catalog_faces();
            app
        });
        gate.wait_owner();
        gate.release();
        done_rx.recv().unwrap();
        restore_tx.send(()).unwrap();
        let mut app = worker.join().unwrap();
        let retained = app.view.clone();
        app.record_resize(100, 30);
        app.reflow(100, 30);
        app.record_resize(54, 30);
        assert!(app.adopt_retained_render());
        assert!(Arc::ptr_eq(&app.view, &retained));
        let decode = |app: &App| {
            let mut canvas = crate::tui::canvas::Canvas::new(100, app.view.row_count());
            for row in 0..app.view.row_count() {
                canvas.text(row, 0, app.view.row(row), 100);
            }
            (0..app.view.row_count())
                .map(|row| {
                    canvas
                        .row(row)
                        .iter()
                        .map(|cell| {
                            (
                                cell.attrs,
                                canvas.palette.rgb_of(cell.fg),
                                canvas.palette.rgb_of(cell.bg),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        let actual = (
            plain(&app),
            app.view.source_lines.clone(),
            app.view.links().to_vec(),
            decode(&app),
        );
        let expected = (
            plain(&fresh),
            fresh.view.source_lines.clone(),
            fresh.view.links().to_vec(),
            decode(&fresh),
        );
        assert!(!expected.2.is_empty());
        assert_eq!(
            actual, expected,
            "retained rows must use the captured A theme"
        );
    }
}

#[test]
fn final_row_appearance_stays_with_each_window_after_title_and_resize() {
    let source = "#+title: Chart\n* Plot\n#+begin_example\n⠿界e\u{301}⠇\n#+end_example\n";
    let start = source.find('⠿').unwrap();
    let end = start + "⠿界e\u{301}⠇".len();
    let mut projection = Projection::generated(source.into(), Vec::new());
    projection.appearance.push(SourceFace {
        background: None,
        start,
        end,
        face: faces::LINK,
    });
    let document =
        OutlineDocument::from_projection(&crate::document::mode::ORG_MODE, projection).unwrap();
    for width in [100, 54] {
        let mut app = App::from_document(&document, Path::new("chart.org"), width, 30);
        assert!(app.view.plain_row(0).contains("Chart"));
        assert!(app.view.row_faces(0).is_empty());
        let painted = |app: &App| {
            (0..app.view.row_count())
                .map(|row| {
                    let plain: Vec<_> = app.view.plain_row(row).chars().collect();
                    app.view
                        .row_faces(row)
                        .iter()
                        .flat_map(|face| plain[face.start..face.end].to_vec())
                        .collect::<String>()
                })
                .collect::<String>()
        };
        assert_eq!(painted(&app), "⠿界e\u{301}⠇");
        app.reflow(20, 30);
        assert_eq!(painted(&app), "⠿界e\u{301}⠇");
        assert!(app.view.row_faces(0).is_empty());
    }
}

fn retained_text(markdown: bool) -> String {
    let paragraph = "A paragraph long enough to wrap differently at each width, \
            with a [[file:target.org][link]] and *emphasis* in it. "
        .repeat(3);
    (0..12)
        .map(|index| {
            if markdown {
                format!("# Heading {index}\n\n{paragraph}\n\n## Child {index}\n\nneedle {index} {paragraph}\n\n")
            } else {
                format!(
                    "* Heading {index}\n{paragraph}\n:PROPERTIES:\n:ID: {index}\n:END:\n\
                         ** Child {index}\nneedle {index} {paragraph}\n"
                )
            }
        })
        .collect()
}

fn retained_source() -> String {
    retained_text(false)
}

fn plain(app: &App) -> Vec<String> {
    app.view.plain_rows().map(str::to_owned).collect()
}

/// Fit `app` to `width` columns as the event loop does, waiting for a
/// background render when one starts; whether it adopted retained rows.
fn fit(app: &mut App, width: usize) -> bool {
    fit_size(app, width, 30)
}

fn fit_size(app: &mut App, width: usize, height: usize) -> bool {
    use crate::tui::{ScreenSize, fit_active_view};
    let mut stage = None;
    assert!(fit_active_view(
        ScreenSize { width, height },
        app,
        None,
        &mut stage
    ));
    let adopted = stage.is_none();
    finish_stage(&mut stage, app);
    assert!(!app.reflow_pending());
    adopted
}

/// Render at 100 then 54 columns; both renders stay retained.
fn two_widths(source: &str, path: &Path) -> (App, SharedRender, SharedRender) {
    let mut app = App::new(source, path, 100, 30);
    let wide = app.view.clone();
    assert!(!fit(&mut app, 54));
    let narrow = app.view.clone();
    assert!(!Arc::ptr_eq(&wide, &narrow));
    (app, wide, narrow)
}

#[test]
fn returning_to_a_width_adopts_retained_rows_equal_to_a_fresh_render() {
    for name in ["retained.org", "retained.md"] {
        let path = Path::new(name);
        let source = retained_text(name.ends_with(".md"));
        let mut app = App::new(&source, path, 100, 30);
        crate::tui::motion::CursorWindow::put_character_point(
            &mut app,
            source.find("needle 7").unwrap(),
        );
        let point = app.source_point().cloned();
        assert!(point.is_some());
        let wide = app.view.clone();
        assert!(!fit(&mut app, 54), "{name}: 54 columns are new");
        let narrow = app.view.clone();
        assert_eq!(app.source_point(), point.as_ref());
        for (width, retained) in [(100, &wide), (54, &narrow), (100, &wide)] {
            assert!(fit(&mut app, width), "{name} at {width}");
            assert!(Arc::ptr_eq(&app.view, retained));
            assert_eq!(plain(&app), plain(&App::new(&source, path, width, 30)));
            assert_eq!(app.source_point(), point.as_ref(), "{name} at {width}");
            let row = app.cursor;
            assert!(
                app.view.plain_row(row).contains("needle 7"),
                "{name} at {width}: {:?}",
                app.view.plain_row(row)
            );
            let shown = app.frame_layout().content_top(app.top);
            assert!((shown..shown + app.viewport_height()).contains(&row));
        }
        assert_eq!(app.buffer.renders.len(), 2);
        // Three widths keep the two latest.
        assert!(!fit(&mut app, 80));
        assert!(fit(&mut app, 100));
        assert!(!fit(&mut app, 54), "{name}: the oldest width was evicted");
        assert_eq!(app.buffer.renders.len(), 2);
    }
}

#[test]
fn a_height_only_shrink_keeps_point_on_screen() {
    for name in ["shrink.org", "shrink.md"] {
        let path = Path::new(name);
        let source = retained_text(name.ends_with(".md"));
        for width in [100, 54] {
            let mut app = App::new(&source, path, width, 30);
            crate::tui::motion::PointMotion::move_point(&mut app, 20);
            let (point, top) = (app.cursor, app.top);
            // Shown, but below the rows a ten-row window keeps.
            assert!((app.top + 10..app.top + app.viewport_height()).contains(&point));
            fit_size(&mut app, width, 10);
            assert_eq!(app.cursor, point, "{name} at {width}: point moved");
            assert!(app.top > top, "{name} at {width}: no scroll");
            // The last drawn row; the header covers the first logical one.
            assert_eq!(
                app.frame_layout().content_top(app.top) + app.viewport_height() - 1,
                point,
                "{name} at {width}"
            );
        }
    }
}

#[test]
fn folds_drawers_theme_and_document_changes_never_reuse_a_stale_render() {
    let path = Path::new("stale.org");
    let source = retained_source();
    // Folds: the rows of the folded window are rendered again.
    let (mut app, wide, _) = two_widths(&source, path);
    app.folded.insert(app.outline[0].offset);
    assert!(!fit(&mut app, 100));
    assert!(!Arc::ptr_eq(&app.view, &wide));
    assert_ne!(plain(&app), plain(&App::new(&source, path, 100, 30)));
    // Drawers.
    let (mut app, _, _) = two_widths(&source, path);
    let shown = app.show_drawers;
    app.stage_show_drawers(!shown);
    app.record_resize(100, 30);
    assert!(!app.adopt_retained_render());
    // Heading display and fill column.
    let (mut app, _, _) = two_widths(&source, path);
    app.paragraph_layout = app
        .paragraph_layout
        .with_fill_column(app.paragraph_layout.fill_column() + 1);
    app.record_resize(100, 30);
    assert!(!app.adopt_retained_render());
    // Theme.
    let (mut app, _, _) = two_widths(&source, path);
    let alternative = faces::Theme {
        name: "retained-render".to_owned(),
        faces: vec![(
            faces::ORG_LEVEL_1,
            faces::FaceAttributes {
                fg: Some(Some([1, 2, 3])),
                ..faces::FaceAttributes::default()
            },
        )],
        ..faces::Theme::default()
    };
    faces::activate(&[&alternative]);
    app.record_resize(100, 30);
    let adopted = app.adopt_retained_render();
    faces::activate(&[]);
    assert!(!adopted);
    // Title.
    let (mut app, _, _) = two_widths(&source, path);
    app.buffer.set_title(Some("Another title".into()));
    app.record_resize(100, 30);
    assert!(!app.adopt_retained_render());
    // Document: a replacement preparation shares neither the retained
    // renders nor, if handed them, any of their keys.
    let (app, _, _) = two_widths(&source, path);
    let mut other = App::new(&source.replace("needle", "thread"), path, 54, 30);
    other.buffer.share_renders_from(&app.buffer);
    assert!(!Arc::ptr_eq(&other.buffer.renders, &app.buffer.renders));
    other.buffer.renders = app.buffer.renders.clone();
    other.record_resize(100, 30);
    assert!(!other.adopt_retained_render());
    // A peer window of the same buffer shares them.
    let (app, _, _) = two_widths(&source, path);
    let mut peer = app.attached_view(54, 30, None);
    assert!(Arc::ptr_eq(&peer.buffer.renders, &app.buffer.renders));
    assert!(fit(&mut peer, 100));
}

#[test]
fn showing_and_hiding_the_tree_adopts_retained_rows_without_a_stage() {
    use crate::tui::window::{self, CompanionView};
    use crate::tui::{ScreenSize, fit_active_view};
    let path = Path::new("tree-retained.org");
    let source = retained_source();
    let screen = ScreenSize {
        width: 160,
        height: 40,
    };
    let mut app = App::new(&source, path, 160, 40);
    app.buffer.shared_state().set_fill_column(Some(400));
    app.refresh_buffer_state();
    crate::tui::motion::CursorWindow::put_character_point(
        &mut app,
        source.find("needle 7").unwrap(),
    );
    let hidden = app.view.clone();
    let mut stage = begin_show(&mut app, screen);
    assert!(app.companion().unwrap().shown);
    assert!(stage.is_some(), "the first tree width renders on a worker");
    finish_stage(&mut stage, &mut app);
    let shown = app.view.clone();
    assert!(!Arc::ptr_eq(&hidden, &shown));
    // Each width keeps one placement of point and the top line across
    // repeated toggles, as the worker geometry stage does.
    let mut placements = std::collections::HashMap::new();
    for (command, retained) in [
        (Command::HideTree, &hidden),
        (Command::ToggleTree, &shown),
        (Command::HideTree, &hidden),
        (Command::ToggleTree, &shown),
        (Command::SelectAndHideTree, &hidden),
    ] {
        let point = app.source_point().cloned();
        window::companion_command(&mut app, command);
        assert!(fit_active_view(screen, &mut app, None, &mut stage));
        assert!(stage.is_none(), "{command:?} waited for a stage");
        assert!(Arc::ptr_eq(&app.view, retained), "{command:?}");
        if command != Command::SelectAndHideTree {
            assert_eq!(app.source_point(), point.as_ref());
            let placed = placement(&app);
            assert_eq!(
                *placements
                    .entry(Arc::ptr_eq(retained, &hidden))
                    .or_insert(placed),
                placed,
                "{command:?}"
            );
        }
        assert!(!fit_active_view(screen, &mut app, None, &mut stage));
    }
}

/// Begin the same tree fit used by the event loop without waiting for it.
fn begin_show(app: &mut App, screen: ScreenSize) -> Option<crate::tui::preparation::StageSlot> {
    let mut stage = None;
    assert!(crate::tui::window::companion_command(
        app,
        Command::ToggleTree
    ));
    assert!(crate::tui::fit_active_view(screen, app, None, &mut stage));
    stage
}

fn finish_stage(stage: &mut Option<crate::tui::preparation::StageSlot>, app: &mut App) {
    while stage.is_some() {
        match crate::tui::preparation::advance_stage(stage, app) {
            crate::tui::preparation::StageStep::Installed { .. }
            | crate::tui::preparation::StageStep::Pending => std::thread::yield_now(),
            step => panic!("current stage ended as {step:?}"),
        }
    }
}

/// Show the tree and report whether the fit adopted retained rows.
fn show_tree(app: &mut App, screen: ScreenSize) -> bool {
    let mut stage = begin_show(app, screen);
    let adopted = stage.is_none();
    finish_stage(&mut stage, app);
    adopted
}

/// Wait for the window's tree-width render; false when none started.
fn wait_tree_width(app: &mut App) -> bool {
    match &mut app.tree_width {
        super::super::TreeWidthRender::Settled { _job: Some(job) } => {
            job.wait_ready();
            job.poll().unwrap().unwrap();
            true
        }
        super::super::TreeWidthRender::Settled { _job: None } => false,
        super::super::TreeWidthRender::Waiting => panic!("the window did not decide"),
    }
}

fn gated_tree() -> (App, Arc<RenderGate>) {
    let mut app = App::new(&retained_source(), Path::new("gated-tree.org"), 160, 40);
    let gate = Arc::new(RenderGate::new());
    app.render_gate = Some(gate.clone());
    app.prepare_tree_width();
    gate.wait_owner();
    (app, gate)
}

#[test]
fn tree_show_joins_an_inflight_tree_width_render() {
    let screen = ScreenSize {
        width: 160,
        height: 40,
    };
    let source = retained_source();
    let (mut app, gate) = gated_tree();
    crate::tui::motion::CursorWindow::put_character_point(
        &mut app,
        source.find("needle 7").unwrap(),
    );
    let old = app.view.clone();
    let mut stage = begin_show(&mut app, screen);
    assert!(stage.is_some());
    assert!(Arc::ptr_eq(&old, &app.view));
    gate.wait_attempts(2);
    // Cancelling the foreground stage leaves the prewarm owner alive.
    stage.as_ref().unwrap().cancel();
    loop {
        if matches!(
            crate::tui::preparation::advance_stage(&mut stage, &mut app),
            crate::tui::preparation::StageStep::Failed
        ) {
            break;
        }
        std::thread::yield_now();
    }
    assert_eq!(gate.count.load(Ordering::SeqCst), 1);
    stage = Some(crate::tui::preparation::spawn_view_update(&app));
    gate.wait_attempts(3);
    gate.release();
    finish_stage(&mut stage, &mut app);
    assert_eq!(gate.count.load(Ordering::SeqCst), 1);
    let key = app.render_key(window::render_width(app.frame_layout().rects.body.width));
    assert!(Arc::ptr_eq(
        &app.view,
        &app.buffer.renders.get(&key).unwrap()
    ));
    let mut fresh = App::new(&source, Path::new("gated-tree.org"), 160, 40);
    crate::tui::motion::CursorWindow::put_character_point(
        &mut fresh,
        source.find("needle 7").unwrap(),
    );
    assert!(!show_tree(&mut fresh, screen));
    assert_eq!(plain(&app), plain(&fresh));
    assert_eq!(placement(&app), placement(&fresh));
    assert_eq!(app.view.source_lines, fresh.view.source_lines);
    let document = app.buffer.prepared_document();
    let fresh_document = fresh.buffer.prepared_document();
    for byte in 0..source.len() {
        if !source.is_char_boundary(byte) {
            continue;
        }
        for affinity in [Affinity::Before, Affinity::After] {
            let Some(point) = document.position(byte, affinity) else {
                continue;
            };
            let other = fresh_document.position(byte, affinity).unwrap();
            let row = app
                .view
                .row_for_position(document, app.source_byte_base, &point);
            let fresh_row =
                fresh
                    .view
                    .row_for_position(fresh_document, fresh.source_byte_base, &other);
            assert_eq!(row, fresh_row, "byte {byte}");
            if let Some(row) = row {
                assert_eq!(
                    app.view.plain_boundary_on_row_for_position(
                        document,
                        app.source_byte_base,
                        &point,
                        row
                    ),
                    fresh.view.plain_boundary_on_row_for_position(
                        fresh_document,
                        fresh.source_byte_base,
                        &other,
                        row
                    ),
                    "byte {byte}"
                );
            }
        }
    }
}

#[test]
fn another_width_does_not_wait_for_the_inflight_tree_render() {
    let (mut app, gate) = gated_tree();
    // Change the requested width without dropping the test's gated owner.
    app.width = 200;
    let stage = crate::tui::preparation::spawn_view_update(&app);
    let result = stage.recv_timeout(std::time::Duration::from_secs(5));
    gate.release();
    let prepared = result.expect("different width waited for the prewarm");
    assert_eq!(prepared.rendered_width, 200);
    assert_eq!(gate.count.load(Ordering::SeqCst), 2);
    assert!(app.buffer.renders.len() <= 2);
}

#[test]
fn cancelled_tree_width_owner_releases_its_reservation() {
    let (mut app, gate) = gated_tree();
    if let super::super::TreeWidthRender::Settled { _job: Some(job) } = &app.tree_width {
        job.cancel();
    } else {
        panic!("prewarm owner missing");
    }
    let screen = ScreenSize {
        width: 160,
        height: 40,
    };
    let mut stage = begin_show(&mut app, screen);
    gate.wait_attempts(2);
    gate.release();
    finish_stage(&mut stage, &mut app);
    assert_eq!(gate.count.load(Ordering::SeqCst), 2);
    assert!(app.buffer.renders.len() <= 2);
}

#[test]
fn a_settled_window_prepares_its_tree_width_and_the_first_show_adopts_it() {
    let screen = ScreenSize {
        width: 160,
        height: 40,
    };
    for name in ["prepared-tree.org", "prepared-tree.md"] {
        let path = Path::new(name);
        let source = retained_text(name.ends_with(".md"));
        let open = || {
            let mut app = App::new(&source, path, screen.width, screen.height);
            crate::tui::motion::CursorWindow::put_character_point(
                &mut app,
                source.find("needle 7").unwrap(),
            );
            app
        };
        let mut app = open();
        let full = app.view.clone();
        app.prepare_tree_width();
        assert!(wait_tree_width(&mut app), "{name}: no tree-width render");
        assert!(
            Arc::ptr_eq(&app.view, &full),
            "{name}: the window kept its rows"
        );
        assert!(show_tree(&mut app, screen), "{name}: the first show waited");
        // The adopted rows and placement equal a show rendered on demand.
        let mut fresh = open();
        assert!(!show_tree(&mut fresh, screen));
        assert_eq!(plain(&app), plain(&fresh), "{name}");
        assert_eq!(placement(&app), placement(&fresh), "{name}");
        assert!(app.view.plain_rows().any(|row| row.contains("needle 7")));
        // A shown tree prepares nothing, nor does a width already retained.
        app.record_resize(160, 41);
        app.prepare_tree_width();
        assert!(!wait_tree_width(&mut app), "{name}: shown tree");
        let mut peer = app.attached_view(160, 40, None);
        peer.prepare_tree_width();
        assert!(!wait_tree_width(&mut peer), "{name}: retained width");
    }
}

#[test]
fn tree_width_waits_for_a_settled_window_and_skips_phone_width() {
    let source = retained_source();
    let path = Path::new("unsettled-tree.org");
    // Phone width: the summoned tree takes the whole window.
    let mut phone = App::new(&source, path, 54, 30);
    phone.prepare_tree_width();
    assert!(!wait_tree_width(&mut phone));
    assert_eq!(phone.buffer.renders.len(), 0);
    // A partial load, a pending stage, a search or a picker waits.
    let mut app = App::new(&source, path, 160, 40);
    app.loading = Some((0, source.len()));
    app.prepare_tree_width();
    assert!(matches!(
        app.tree_width,
        super::super::TreeWidthRender::Waiting
    ));
    app.loading = None;
    app.start_search(1);
    app.prepare_tree_width();
    assert!(matches!(
        app.tree_width,
        super::super::TreeWidthRender::Waiting
    ));
    app.cancel_search();
    app.picker_rows = Some(4);
    app.prepare_tree_width();
    assert!(matches!(
        app.tree_width,
        super::super::TreeWidthRender::Waiting
    ));
    app.picker_rows = None;
    app.prepare_tree_width();
    assert!(wait_tree_width(&mut app));
    // A resize decides again for the new width.
    app.record_resize(200, 40);
    assert!(matches!(
        app.tree_width,
        super::super::TreeWidthRender::Waiting
    ));
    // A window opened at phone width prepares once it is wide enough.
    phone.record_resize(160, 40);
    phone.reflow(160, 40);
    phone.prepare_tree_width();
    assert!(wait_tree_width(&mut phone));
}

/// Point and the viewport where a geometry fit leaves them: the screen
/// row of point, the source line on the top row and point.
fn placement(app: &App) -> (usize, Option<usize>, Option<usize>) {
    (
        app.cursor - app.top,
        app.view.source_lines.get(app.top).copied().flatten(),
        app.source_point().map(|point| point.byte()),
    )
}

/// A window at 160 columns with point mid-document, the tree shown once
/// (rendering the narrower width), optionally wheel-scrolled, then the
/// tree hidden through a cache hit or through the worker geometry stage.
fn hide_after_show(stage: bool, wheel: bool) -> (usize, Option<usize>, Option<usize>) {
    use crate::tui::window;
    use crate::tui::{ScreenSize, fit_active_view};
    let source = retained_source();
    let mut app = App::new(&source, Path::new("placement.org"), 160, 40);
    // Paragraphs fill to the window, so rows above point change with width.
    app.buffer.shared_state().set_fill_column(Some(400));
    app.refresh_buffer_state();
    crate::tui::motion::CursorWindow::put_character_point(
        &mut app,
        source.find("needle 7").unwrap(),
    );
    let screen = ScreenSize {
        width: 160,
        height: 40,
    };
    let mut slot = begin_show(&mut app, screen);
    finish_stage(&mut slot, &mut app);
    if wheel {
        let body = app.frame_layout().rects.body;
        for _ in 0..3 {
            app.mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: (body.x + 4) as u16,
                row: (body.y + 4) as u16,
                modifiers: KeyModifiers::NONE,
            });
        }
    }
    window::companion_command(&mut app, Command::HideTree);
    if stage {
        let mut slot = Some(crate::tui::preparation::spawn_view_update(&app));
        finish_stage(&mut slot, &mut app);
    } else {
        assert!(fit_active_view(screen, &mut app, None, &mut slot));
        assert!(slot.is_none(), "the hidden-tree width was retained");
    }
    assert!(!app.reflow_pending());
    placement(&app)
}

#[test]
fn retained_adoption_places_point_and_viewport_as_the_geometry_stage_does() {
    for wheel in [true, false] {
        assert_eq!(
            hide_after_show(false, wheel),
            hide_after_show(true, wheel),
            "wheel scrolled: {wheel}"
        );
    }
}

#[test]
fn worker_renders_use_the_buffer_fill_column_and_retained_hits_agree() {
    use crate::tui::window;
    use crate::tui::{ScreenSize, fit_active_view};
    let path = Path::new("fill.org");
    let source = retained_source();
    let mut app = App::new(&source, path, 160, 40);
    app.buffer.shared_state().set_fill_column(Some(50));
    app.refresh_buffer_state();
    let widest = |app: &App| {
        app.view
            .plain_rows()
            .filter(|row| row.contains("paragraph") || row.contains("wrap"))
            .map(|row| unicode_width::UnicodeWidthStr::width(row.trim_start()))
            .max()
            .unwrap()
    };
    assert!(widest(&app) <= 50, "{}", widest(&app));
    let screen = ScreenSize {
        width: 160,
        height: 40,
    };
    let mut slot = None;
    for (command, staged) in [
        (Command::ToggleTree, true),
        (Command::HideTree, false),
        (Command::ToggleTree, false),
    ] {
        window::companion_command(&mut app, command);
        assert!(fit_active_view(screen, &mut app, None, &mut slot));
        assert_eq!(slot.is_some(), staged, "{command:?}");
        finish_stage(&mut slot, &mut app);
        assert!(widest(&app) <= 50, "{command:?}: {}", widest(&app));
        assert_eq!(app.paragraph_layout.fill_column(), 50);
    }
}

#[test]
fn retained_render_key_and_probe_hit_allocate_nothing() {
    let (mut app, _, _) = two_widths(&retained_source(), Path::new("probe.org"));
    app.record_resize(100, 30);
    let width = window::render_width(app.frame_layout().rects.body.width);
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..256 {
            let key = app.render_key(width);
            assert!(app.buffer.renders.get(&key).is_some());
        }
    });
    assert_eq!(allocations, 0);
}

/// Attribution only: the heap one retained render holds, measured as the
/// allocator's in-use bytes of rendering a second copy of the rows.
#[test]
#[ignore = "manual retained render size attribution"]
fn retained_render_bytes() {
    let path = std::env::var_os("PERE_RENDER_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"));
    let source = std::fs::read_to_string(&path).unwrap();
    for width in [160, 112, 100, 54] {
        let mut app = App::new(&source, &path, width, 45);
        app.reflow(width, 45);
        let held = app.view.clone();
        // SAFETY: mallinfo2 only reads the allocator's statistics.
        let before = unsafe { libc::mallinfo2() }.uordblks;
        app.reflow(width, 45);
        let after = unsafe { libc::mallinfo2() }.uordblks;
        assert!(!Arc::ptr_eq(&held, &app.view));
        println!(
            "render file={} width={width} rows={} bytes={}",
            path.display(),
            app.view.row_count(),
            after.saturating_sub(before)
        );
    }
}

/// A titled card over 64 KiB, with drawers and the title line to toggle.
fn large_card() -> String {
    let card = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID:  C9001\n:TODO_STATE: STARTED\n\
                :GROUPS:   C1154\n:END:\n#+title: Fixture card\n\n* Context\nBody text.\n";
    let mut text = card.to_owned();
    for section in 0..1000 {
        text.push_str(&format!(
            "\n* Section {section}\nA body paragraph of plain words that wraps at the \
             narrow width.\n\nAnother paragraph.\n"
        ));
    }
    assert!(text.len() > STAGED_FOLD_BYTES);
    text
}

/// Every row of `nav`'s window as presented, without styles.
fn screen(nav: &mut crate::tui::Navigation, width: usize) -> Vec<String> {
    crate::tui::cursor_tests::present(nav, width).0.text_rows()
}

/// A staged `d` toggle on a large titled file: the viewport preview's frame
/// shows the rows the landed frame shows, in the same place, whether the
/// window's top shows the contents header or not (C1195: the preview drew
/// the header over the title rows as an empty row and shifted them down).
#[test]
fn a_staged_toggle_preview_frame_is_the_landed_frame() {
    let text = large_card();
    let path = Path::new("notes/C9001/index.org");
    for width in [100, 54] {
        // At the file's start (no header) and further down (header shown).
        for rows_down in [0, 120] {
            let mut nav = crate::tui::Navigation::new(
                App::new(&text, path, width, 30),
                None,
                false,
                path.to_owned(),
            );
            for _ in 0..rows_down {
                nav.app.apply_move(Move::Lines(1));
            }
            for drawers in [true, false] {
                let before = screen(&mut nav, width);
                let document = nav.app.buffer.prepared_document().clone();
                let size = ScreenSize {
                    width: nav.app.width,
                    height: nav.app.height,
                };
                crate::tui::visibility_dispatch::run_visibility_command(
                    &mut nav,
                    &document,
                    None,
                    Command::ToggleDrawers,
                    size,
                    None,
                );
                assert!(
                    nav.app.viewport_preview.is_some(),
                    "a preview stands in: width {width}, {rows_down} rows down, d {drawers}, \
                     cursor {} top {}",
                    nav.app.cursor,
                    nav.app.top
                );
                let preview = screen(&mut nav, width);
                let preview_cursor = crate::tui::cursor_tests::present(&mut nav, width)
                    .0
                    .cursor();
                assert!(preview_cursor.is_some(), "preview cursor must be visible");
                {
                    use crate::tui::{
                        canvas::Canvas, presenter::ScreenPresenter, window::WindowPaint,
                    };
                    let buffer = nav
                        .displayed_identity
                        .as_ref()
                        .unwrap()
                        .runtime()
                        .unwrap()
                        .buffer;
                    let mut canvas = Canvas::new(width, 30);
                    let mut presenter = ScreenPresenter::default();
                    let mut paint = || {
                        canvas.begin_frame(width, 30);
                        canvas.positions.buffer = Some(buffer);
                        let layout = nav.app.frame_layout();
                        canvas.request_cursor(nav.app.projected_cursor(layout, Some(buffer)));
                        nav.app.draw_in(&mut canvas, layout).unwrap();
                        presenter
                            .present(&mut std::io::sink(), &mut canvas)
                            .unwrap();
                        assert_eq!(canvas.cursor(), preview_cursor);
                    };
                    for _ in 0..3 {
                        paint();
                    }
                    let (_, allocations) = crate::alloc_count::count_allocations(|| {
                        for _ in 0..20 {
                            paint();
                        }
                    });
                    assert_eq!(allocations, 0, "warm preview paint at width {width}");
                }
                let stage = nav.stage_rx.take().expect("the toggle is staged");
                nav.app.adopt_stage(stage.recv().unwrap());
                assert_eq!(nav.app.show_drawers, drawers);
                let landed = screen(&mut nav, width);
                let landed_cursor = crate::tui::cursor_tests::present(&mut nav, width)
                    .0
                    .cursor();
                assert_eq!(
                    preview_cursor, landed_cursor,
                    "cursor at width {width}, {rows_down} rows down, d {drawers}"
                );
                assert_eq!(
                    preview, landed,
                    "width {width}, {rows_down} rows down, d {drawers}"
                );
                if rows_down == 0 {
                    assert!(before[0].starts_with("Title:"), "{before:?}");
                }
            }
        }
    }
}

/// Motion in a staged toggle's preview onto a generated header row carries
/// that row's position into the landing (C1197): from the title row down,
/// and from the body up, at both widths.
#[test]
fn motion_in_a_staged_preview_keeps_the_header_row_it_reaches() {
    let text = large_card();
    let path = Path::new("notes/C9001/index.org");
    for width in [100, 54] {
        // Point starts on the title row or on the first heading's row.
        for (start, command) in [(0, Command::LineDown), (2, Command::LineUp)] {
            let mut nav = crate::tui::Navigation::new(
                App::new(&text, path, width, 30),
                None,
                false,
                path.to_owned(),
            );
            for _ in 0..start {
                nav.app.apply_move(Move::Lines(1));
            }
            assert_eq!(nav.app.cursor, start);
            assert!(nav.app.view.plain_row(1).starts_with("Groups:"));
            let document = nav.app.buffer.prepared_document().clone();
            let groups = nav
                .app
                .view
                .row_boundary_position(&document, nav.app.source_byte_base, 1, false)
                .expect("the Groups row has a position");
            let size = ScreenSize {
                width: nav.app.width,
                height: nav.app.height,
            };
            crate::tui::visibility_dispatch::run_visibility_command(
                &mut nav,
                &document,
                None,
                Command::ToggleDrawers,
                size,
                None,
            );
            let preview = nav.app.viewport_preview.as_ref().expect("a preview");
            assert!(preview.point.is_some(), "the starting point is held");
            while nav.app.viewport_preview.as_ref().unwrap().cursor != 1 {
                assert!(nav.app.preview_command(command));
            }
            let preview_cursor = crate::tui::cursor_tests::present(&mut nav, width)
                .0
                .cursor();
            assert!(preview_cursor.is_some());
            let stage = nav.stage_rx.take().expect("the toggle is staged");
            nav.app.adopt_stage(stage.recv().unwrap());
            let landed_cursor = crate::tui::cursor_tests::present(&mut nav, width)
                .0
                .cursor();
            assert_eq!(
                preview_cursor, landed_cursor,
                "width {width}, from row {start}"
            );
            assert!(nav.app.show_drawers);
            assert_eq!(
                nav.app.source_point().map(|point| point.byte()),
                Some(groups.byte()),
                "width {width}, from row {start}"
            );
            assert!(
                nav.app
                    .view
                    .plain_row(nav.app.cursor)
                    .starts_with("Groups:"),
                "width {width}, from row {start}: {:?}",
                nav.app.view.plain_row(nav.app.cursor)
            );
        }
    }
}

/// Preview motion across the contents-header boundary keeps point on a
/// drawn row, as the window's own motion does: the header that appears
/// covers the top row instead of pushing the bottom one off the body.
#[test]
fn preview_motion_across_the_header_boundary_keeps_point_drawn() {
    let fields = (0..100)
        .map(|i| format!(":FIELD_{i}: value {i}\n"))
        .collect::<String>();
    let text = large_card().replacen(":END:", &format!("{fields}:END:"), 1);
    let path = Path::new("notes/C9001/index.org");
    for width in [100, 54] {
        let mut nav = crate::tui::Navigation::new(
            App::new(&text, path, width, 30),
            None,
            false,
            path.to_owned(),
        );
        let document = nav.app.buffer.prepared_document().clone();
        let size = ScreenSize {
            width: nav.app.width,
            height: nav.app.height,
        };
        crate::tui::visibility_dispatch::run_visibility_command(
            &mut nav,
            &document,
            None,
            Command::ToggleDrawers,
            size,
            None,
        );
        assert!(nav.app.viewport_preview.is_some());
        let mut crossed = false;
        for step in 0..40 {
            assert!(nav.app.preview_command(Command::LineDown));
            let preview = nav.app.viewport_preview.as_ref().unwrap();
            let header = nav.app.frame_layout().rects.header.height;
            crossed |= header > 0;
            assert!(
                preview.screen_offset() < nav.app.viewport_height(),
                "width {width}, step {step}: cursor {} top {} height {}",
                preview.cursor,
                preview.top,
                nav.app.viewport_height()
            );
            if crossed {
                break;
            }
        }
        assert!(crossed, "the motion reaches the header boundary");
        let preview = screen(&mut nav, width);
        let stage = nav.stage_rx.take().expect("the toggle is staged");
        nav.app.adopt_stage(stage.recv().unwrap());
        let landed = screen(&mut nav, width);
        assert!(landed[0].contains("COMMENT meta"), "{landed:?}");
        assert_eq!(preview[0], landed[0], "header at width {width}");
    }
}

/// Attribution only: the time to build a viewport preview at the start of a
/// titled card (`PERE_PREVIEW_FILE`) against the same file with its metadata
/// heading and title keyword renamed, which has no generated metadata rows
/// (`meta_points` 0). Both previews retain positions.
#[test]
#[ignore = "manual viewport preview cost at a titled file's start"]
fn preview_cost_at_a_titled_file_start() {
    let path = std::path::PathBuf::from(std::env::var_os("PERE_PREVIEW_FILE").unwrap());
    let card = std::fs::read_to_string(&path).unwrap();
    let plain =
        card.replacen("* COMMENT meta", "* Plain meta", 1)
            .replacen("#+title:", "#+subtitle:", 1);
    for (label, text) in [("metadata", &card), ("no-metadata", &plain)] {
        let app = App::new(text, &path, 100, 30);
        let mut times = (0..41)
            .map(|_| {
                let start = std::time::Instant::now();
                let preview = app.prepare_viewport_preview(!app.show_drawers, &app.folded, None);
                let elapsed = start.elapsed();
                assert!(preview.is_some());
                elapsed
            })
            .collect::<Vec<_>>();
        times.sort();
        println!(
            "preview {label}: median {:?} min {:?} max {:?} meta_points {}",
            times[20],
            times[0],
            times[40],
            app.prepare_viewport_preview(!app.show_drawers, &app.folded, None)
                .unwrap()
                .meta_points
                .len()
        );
    }
}

/// A click in a preview scrolled past the contents-header boundary puts the
/// cursor on the row drawn under the pointer: drawing and the click mapping
/// read one layout.
#[test]
fn a_click_in_a_preview_past_the_header_boundary_selects_the_drawn_row() {
    let text = large_card();
    let path = Path::new("notes/C9001/index.org");
    for width in [100, 54] {
        let mut nav = crate::tui::Navigation::new(
            App::new(&text, path, width, 30),
            None,
            false,
            path.to_owned(),
        );
        let document = nav.app.buffer.prepared_document().clone();
        let size = ScreenSize {
            width: nav.app.width,
            height: nav.app.height,
        };
        crate::tui::visibility_dispatch::run_visibility_command(
            &mut nav,
            &document,
            None,
            Command::ToggleDrawers,
            size,
            None,
        );
        for _ in 0..35 {
            assert!(nav.app.preview_command(Command::LineDown));
        }
        let body = nav.app.frame_layout().rects.body;
        assert!(
            nav.app.frame_layout().rects.header.height > 0,
            "past the boundary"
        );
        let mut clicked = 0;
        for offset in 0..body.height {
            let drawn = screen(&mut nav, width)[body.y + offset].trim().to_owned();
            if drawn.is_empty() {
                continue;
            }
            assert!(nav.app.preview_mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: (body.x + 4) as u16,
                row: (body.y + offset) as u16,
                modifiers: KeyModifiers::NONE,
            }));
            let preview = nav.app.viewport_preview.as_ref().unwrap();
            assert_eq!(
                pere_text::strip_ansi(&preview.lines[preview.cursor]).trim(),
                drawn,
                "width {width}, body row {offset}"
            );
            // The landing keeps point on the screen row it was clicked on.
            assert_eq!(preview.screen_offset(), offset, "width {width}");
            clicked += 1;
        }
        assert!(clicked > 10);
    }
}

#[test]
fn staged_drawer_toggle_keeps_wrapped_continuation_point() {
    let text = large_card();
    let path = Path::new("notes/C9001/index.org");
    for width in [100, 54] {
        let text = if width == 100 {
            text.replace("narrow width.", "narrow width and enough additional words to wrap this paragraph at a desktop width as well.")
        } else {
            text.clone()
        };
        let mut nav = crate::tui::Navigation::new(
            App::new(&text, path, width, 30),
            None,
            false,
            path.to_owned(),
        );
        for _ in 0..6 {
            nav.app.apply_move(Move::HalfPages(1));
        }
        while nav.app.cursor + 1 < nav.app.view.row_count() {
            let row = nav.app.cursor;
            if row > 0
                && nav.app.view.source_lines[row].is_some()
                && nav.app.view.source_lines[row] == nav.app.view.source_lines[row - 1]
                && !nav.app.view.plain_row(row).trim().is_empty()
            {
                break;
            }
            nav.app.apply_move(Move::Lines(1));
        }
        assert!(
            nav.app.cursor + 1 < nav.app.view.row_count(),
            "continuation at width {width}"
        );
        let point = nav
            .app
            .exact_point()
            .expect("continuation has exact point")
            .clone();
        let document = nav.app.buffer.prepared_document().clone();
        let size = ScreenSize {
            width: nav.app.width,
            height: nav.app.height,
        };
        crate::tui::visibility_dispatch::run_visibility_command(
            &mut nav,
            &document,
            None,
            Command::ToggleDrawers,
            size,
            None,
        );
        let preview = nav.app.viewport_preview.as_ref().expect("a preview");
        assert_eq!(
            preview.point.as_ref(),
            Some(&point),
            "preview width {width}"
        );
        let stage = nav.stage_rx.take().expect("the toggle is staged");
        nav.app.adopt_stage(stage.recv().unwrap());
        assert_eq!(
            nav.app.source_point(),
            Some(&point),
            "landing width {width}"
        );
    }
}

/// A card as in `notes/C1010`: a title, a groups row and `* Context` as the
/// third rendered row, preceded in the file by a metadata drawer of
/// `drawer_lines` lines.
fn card_source(drawer_lines: usize, body_lines: usize) -> String {
    let mut text = String::from(
        "* COMMENT meta\n:PROPERTIES:\n:CARD_ID:  C9002\n:GROUPS: C1009\n:END:\n:LOGBOOK:\n",
    );
    for line in 0..drawer_lines {
        text.push_str(&format!(
            "- Clock-in [2026-10-31 Sat 17:{:02}]\n",
            line % 60
        ));
    }
    text.push_str(":END:\n#+title: Fixture title\n#+date: 2026-10-31\n\n* Context\n");
    text.push_str(&"Body line.\n\n".repeat(body_lines));
    text
}

/// `d` as the event loop runs it, with point first moved onto `* Context`
/// (the third row with the metadata hidden).
fn toggle_with_point_on_context(text: &str, width: usize, height: usize) -> App {
    let path = std::path::Path::new("notes/C9002/index.org");
    let mut app = App::new(text, path, width, height);
    let context = (0..app.view.row_count())
        .find(|row| app.view.plain_row(*row).contains("Context"))
        .unwrap();
    assert_eq!(context, 2, "Context is the third row with metadata hidden");
    app.set_point_row(context);
    assert_eq!(app.top, 0);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    let document = nav.app.buffer.prepared_document().clone();
    let size = ScreenSize { width, height };
    crate::tui::visibility_dispatch::run_visibility_command(
        &mut nav,
        &document,
        None,
        Command::ToggleDrawers,
        size,
        None,
    );
    // Large buffers stage the change behind a preview; small ones toggle at once.
    if let Some(stage) = nav.stage_rx.take() {
        nav.app.adopt_stage(stage.recv().unwrap());
    }
    assert!(nav.app.show_drawers);
    nav.app
}

#[test]
fn metadata_toggle_with_a_long_drawer_puts_point_at_the_top_of_the_body() {
    for (width, body) in [(100, 60), (54, 60), (100, 8000), (54, 8000)] {
        let app = toggle_with_point_on_context(&card_source(80, body), width, 24);
        let rows = app.view.plain_row(app.cursor);
        assert!(rows.contains("Context"), "width {width} body {body}");
        assert_eq!(
            app.top, app.cursor,
            "width {width} body {body}: no blank rows above point"
        );
    }
}

#[test]
fn metadata_toggle_with_a_short_drawer_keeps_the_beginning_in_view() {
    for (width, body) in [(100, 60), (54, 60), (100, 8000), (54, 8000)] {
        let app = toggle_with_point_on_context(&card_source(2, body), width, 40);
        assert_eq!(app.top, 0, "width {width} body {body}");
        assert!(app.view.plain_row(app.cursor).contains("Context"));
    }
}

#[test]
fn metadata_toggle_fit_test_matches_the_landed_body_height() {
    // Sweep point's new row across the viewport edge: the beginning stays
    // exactly while point's row is a drawn body row of the top-0 window.
    for drawer in 0..30 {
        let app = toggle_with_point_on_context(&card_source(drawer, 60), 100, 24);
        if app.cursor < app.viewport_height() {
            assert_eq!(app.top, 0, "drawer {drawer}");
        } else {
            assert_eq!(app.top, app.cursor, "drawer {drawer}");
        }
    }
}

#[test]
fn a_wheel_scroll_before_the_staged_landing_wins_over_point_first() {
    let path = std::path::Path::new("notes/C9002/index.org");
    let mut app = App::new(&card_source(80, 8000), path, 100, 24);
    app.set_point_row(2);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    let document = nav.app.buffer.prepared_document().clone();
    let size = ScreenSize {
        width: 100,
        height: 24,
    };
    crate::tui::visibility_dispatch::run_visibility_command(
        &mut nav,
        &document,
        None,
        Command::ToggleDrawers,
        size,
        None,
    );
    let preview = nav.app.viewport_preview.as_mut().expect("a staged preview");
    assert!(preview.point_first);
    preview.top = 200;
    preview.wheel_scrolled = true;
    let stage = nav.stage_rx.take().expect("the toggle is staged");
    nav.app.adopt_stage(stage.recv().unwrap());
    assert_ne!(nav.app.top, nav.app.cursor, "the wheel scroll is kept");
}

#[test]
fn worker_renders_keep_the_files_fill_column() {
    use crate::tui::window;
    use crate::tui::{ScreenSize, fit_active_view};
    let path = Path::new("local-fill.org");
    let source = format!("# -*- fill-column: 50 -*-\n{}", retained_source());
    let mut app = App::new(&source, path, 160, 40);
    assert_eq!(app.paragraph_layout.fill_column(), 50);
    let screen = ScreenSize {
        width: 160,
        height: 40,
    };
    let mut slot = None;
    for command in [Command::ToggleTree, Command::HideTree] {
        window::companion_command(&mut app, command);
        assert!(fit_active_view(screen, &mut app, None, &mut slot));
        finish_stage(&mut slot, &mut app);
        assert_eq!(app.paragraph_layout.fill_column(), 50, "{command:?}");
    }
}

#[test]
fn copy_row_range_is_bounded_to_the_selected_paragraph() {
    let text = (0..200)
        .map(|n| format!("* Heading {n}\nBody {n}.\n"))
        .collect::<String>();
    let app = App::new(&text, Path::new("copy.org"), 54, 30);
    assert!(app.view.row_count() > 3);
    let range = text.find("Body 0").unwrap()..text.find("Body 0").unwrap() + 4;
    let rows = region_rows(
        &app.view,
        app.buffer.prepared_document(),
        app.source_byte_base,
        &range,
    );
    assert_eq!(rows.len(), 1);
    assert!(app.view.plain_row(rows.start).contains("Body 0"));
}

#[test]
fn classified_item_copy_matches_installed_paragraph_joins() {
    let text = "- Parent item starts here with the supplies needed for the long walk along the river toward the cabin\n  and continues on a second line with [[https://example.com][warm boots]].\n  - Child keeps the map.\n- Next\n";
    for width in [100, 54] {
        let app = App::new(text, Path::new("list.org"), width, 30);
        let range = 0..text.find("  - Child").unwrap();
        assert_eq!(
            app.region_text(range.clone(), false).unwrap(),
            app.region_text_slice(range, false, false, 0).unwrap(),
            "width {width}"
        );
    }
}
