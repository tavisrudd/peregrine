use super::*;
use crate::tui::buffer::LineLinks;
use crate::tui::current_line::CurrentLine;

fn hover_first(app: &mut App) {
    let hit = app.link_hits()[0].clone();
    let body = app.frame_layout().rects.body;
    assert!(app.mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: (body.x + hit.start) as u16,
        row: (body.y + hit.row - app.top) as u16,
        modifiers: KeyModifiers::NONE,
    }));
    assert!(app.hovered_link.is_some());
}

#[test]
fn cold_hover_survives_companion_reflow_and_worker_adoption() {
    let path = Path::new("hover-projection.org");
    let mut app = App::new(
        "* Root\nPoint stays here.\n[[file:target.org][Hover target]]\n",
        path,
        100,
        30,
    );
    let point = app.source_point().cloned();
    hover_first(&mut app);
    app.link_preview_space = window::LinkPreviewSpace::RightOrAbove;
    app.reflow(100, 30);
    assert!(app.frame_layout().link_preview.is_some());
    assert!(app.hovered_link.is_some());
    assert_eq!(app.preview_link(true).unwrap().target, "file:target.org");
    let stage = App::from_document_with_runtime(
        app.buffer.prepared_document(),
        path,
        100,
        30,
        app.buffer.runtime().clone(),
    );
    app.adopt_stage(stage);
    assert!(app.hovered_link.is_some());
    assert_eq!(app.preview_link(true).unwrap().target, "file:target.org");
    assert_eq!(app.source_point(), point.as_ref());
}

#[test]
fn geometry_adoption_retains_live_preview_owner() {
    let path = Path::new("preview-geometry.org");
    let mut app = App::new("* Root\n", path, 100, 30);
    app.toggle_link_preview();
    app.poll_link_preview(false, std::time::Duration::ZERO);
    let owner = std::ptr::from_ref(app.link_preview.as_deref().unwrap());
    let stage = App::from_document_with_runtime(
        app.buffer.prepared_document(),
        path,
        54,
        30,
        app.buffer.runtime().clone(),
    );
    app.adopt_stage(stage);
    assert_eq!(
        std::ptr::from_ref(app.link_preview.as_deref().unwrap()),
        owner
    );
    assert!(app.frame_layout().link_preview.is_some());
}

#[test]
fn hover_ends_when_rewrap_moves_the_source_link_off_the_pointer() {
    let mut app = App::new(
        "* Root\nPoint stays here.\nA sufficiently long prefix before [[file:target.org][Hover target]].\n",
        Path::new("hover-wrap.org"),
        100,
        30,
    );
    hover_first(&mut app);
    app.reflow(25, 30);
    assert!(!app.link_hits().is_empty());
    assert!(app.hovered_link.is_none());
    assert!(app.echo_message.is_none());
}

#[test]
fn hover_ends_when_source_is_folded_or_replaced() {
    let source = "* Root\nPoint stays here.\n** Child\n[[file:target.org][Hover target]]\n";
    let path = Path::new("hover-fold.org");
    let mut app = App::new(source, path, 100, 30);
    hover_first(&mut app);
    app.folded.insert(app.outline[1].offset);
    app.reflow(100, 30);
    assert!(app.hovered_link.is_none());
    assert!(app.echo_message.is_none());

    let mut app = App::new(source, path, 100, 30);
    hover_first(&mut app);
    let witness = app.capture_link_hover();
    let mut replacement = App::new(source, path, 100, 30);
    replacement.hovered_link = app.hovered_link;
    replacement.hover_pointer = app.hover_pointer;
    replacement.echo_message = app.echo_message;
    replacement.restore_link_hover(witness);
    assert!(replacement.hovered_link.is_none());
    assert!(replacement.echo_message.is_none());
}

#[test]
fn hover_revalidation_allocates_nothing() {
    let mut app = App::new(
        "* Root\n[[file:target.org][Hover target]]\n",
        Path::new("hover-allocation.org"),
        100,
        30,
    );
    hover_first(&mut app);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            let witness = app.capture_link_hover();
            app.restore_link_hover(witness);
        }
    });
    assert_eq!(allocations, 0);
    assert!(app.hovered_link.is_some());
}

#[test]
fn layout_transfer_stage_observes_movement_before_draw() {
    let path = Path::new("transfer-highlight.org");
    let mut app = App::new("* Heading\nfirst\nsecond\nthird\n", path, 100, 30);
    assert!(app.current_line_frame().background().is_none());
    app.cursor += 1;
    let stage = App::from_document_with_runtime(
        app.buffer.prepared_document(),
        path,
        54,
        30,
        app.buffer.runtime().clone(),
    );
    app.adopt_stage(stage);
    assert!(app.current_line_frame().background().is_some());
}

#[test]
fn header_link_hover_survives_same_document_adoption() {
    let path = Path::new("header-adoption.org");
    let source = format!(
        "* Prefix [[file:target.org][Header link]]\n{}",
        "body\n".repeat(50)
    );
    let mut app = App::new(&source, path, 100, 30);
    app.cursor = 10;
    app.top = 10;
    app.set_point_row(10);
    let mut canvas = Canvas::new(100, 30);
    app.draw(&mut canvas).unwrap();
    let column = (0..100)
        .find(|&column| app.header.embedded_at(column))
        .expect("header link");
    let header = app.frame_layout().rects.header;
    let event = MouseEvent {
        kind: MouseEventKind::Moved,
        column: (header.x + column) as u16,
        row: header.y as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(app.header_mouse(event).0);
    assert_eq!(
        app.hovered_preview_link().unwrap().target,
        "file:target.org"
    );
    let stage = App::from_document_with_runtime(
        app.buffer.prepared_document(),
        path,
        100,
        30,
        app.buffer.runtime().clone(),
    );
    app.adopt_stage(stage);
    assert_eq!(
        app.hovered_preview_link().unwrap().target,
        "file:target.org"
    );
}

#[test]
fn adopted_tree_rows_keep_their_link_facts_and_paint_authority() {
    let path = Path::new("tree-adoption.org");
    let mut app = App::new("* Prefix [[file:target.org][Link]]\n", path, 100, 30);
    app.enter_tree();
    let mut canvas = Canvas::new(100, 30);
    app.draw(&mut canvas).unwrap();
    window::WindowPaint::commit_tree_paint(&mut app, true);
    let tree = app.tree_cache.as_mut().unwrap();
    let (row, link) = tree.links.first().unwrap();
    let row = *row;
    let span = (row, link.start, link.end);
    let (width, painted) = (0..=100)
        .find_map(|width| tree.state.painted_end(row, width).map(|end| (width, end)))
        .expect("painted tree link");
    tree.hovered = Some(span);
    let mut stage = App::from_document_with_runtime(
        app.buffer.prepared_document(),
        path,
        100,
        30,
        app.buffer.runtime().clone(),
    );
    stage.enter_tree();
    app.adopt_stage(stage);
    assert_eq!(
        app.hovered_preview_link().unwrap().target,
        "file:target.org"
    );
    assert_eq!(
        app.tree_cache
            .as_ref()
            .unwrap()
            .state
            .painted_end(row, width),
        Some(painted)
    );
}

#[test]
fn unchanged_outline_generation_survives_geometry_without_tree_cache_transfer() {
    let path = Path::new("outline-generation.org");
    for tree in [false, true] {
        let mut app = App::new(
            "* Root\n:PROPERTIES:\n:ID: root\n:END:\nbody\n",
            path,
            100,
            30,
        );
        app.set_show_drawers(true);
        if tree {
            app.enter_tree();
        }
        let generation = app.outline_generation;
        assert_ne!(generation, 0);
        let stage = App::from_document_with_runtime(
            app.buffer.prepared_document(),
            path,
            54,
            30,
            app.buffer.runtime().clone(),
        );
        app.adopt_stage(stage);
        assert_eq!(app.outline_generation, generation);
        if let Some(tree) = &app.tree_cache {
            assert_eq!(tree.generation, generation);
        }
        // A new preparation cannot inherit the displaced outline's identity.
        let replacement = App::new("* Replacement\n", path, 54, 30);
        let next_generation = replacement.outline_generation;
        app.adopt_stage(replacement);
        assert_eq!(app.outline_generation, next_generation);
    }
}
