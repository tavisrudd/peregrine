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
