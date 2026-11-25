use crate::document::prepared_text::Projection;
use crate::retirement::Retired;
impl super::AuxiliaryPreview {
    pub(in crate::tui) fn for_test(options: super::PreviewOptions) -> Self {
        let mut preview = Self::new(options);
        preview.set_registry(std::sync::Arc::new(
            super::super::keymap::registry::Registry::default(),
        ));
        preview
    }
}

use super::*;
use crate::document::OrgCapabilities as _;
use std::borrow::Cow;

fn target(name: &str) -> Target {
    Target {
        key: (format!("{name}.org").into(), None),
        landing: Landing::Start,
        text: Some(Arc::new(
            Projection {
                anchors: Default::default(),
                appearance: Vec::new(),
                actions: Default::default(),
                source_spans: Vec::new(),
                origins: None,
                text: Cow::Owned(format!("* {name}\nPreview body\n")),
                literals: Default::default(),
            }
            .into(),
        )),
        preparation: None,
        search: None,
    }
}

fn local_mark_fixture(width: usize) -> (Navigation, Target, Target, usize, usize) {
    let source = "* Home\nhome body\n* Hidden\n:PROPERTIES:\n:NOTE: hidden drawer\n:END:\n** Child\nsecret body\n* Other\nother body\n* Peer\npeer body\n";
    let path = std::path::Path::new("local-mark-visibility.org");
    let mut app = super::super::App::new(source, path, width, 30);
    let hidden = app
        .outline
        .iter()
        .find(|h| h.path == "Hidden")
        .unwrap()
        .offset;
    let peer = app
        .outline
        .iter()
        .find(|h| h.path == "Peer")
        .unwrap()
        .offset;
    let make_target = |line| Target {
        key: (path.to_owned(), None),
        landing: Landing::Mark(FileMark {
            target: super::super::mark_ring::ReturnTarget::Resource,
            path: path.to_owned(),
            revision: None,
            mark: app.mark_for_line(line, 0, 0).unwrap(),
        }),
        text: None,
        preparation: None,
        search: None,
    };
    let drawer = make_target(5);
    let other = make_target(10);
    app.folded.insert(hidden);
    app.reflow(width, 30);
    app.zoom_content().unwrap();
    (
        Navigation::new(app, None, false, path.to_owned()),
        drawer,
        other,
        hidden,
        peer,
    )
}

#[test]
fn local_mark_preview_cancel_restores_folds_drawers_narrowing_and_viewport() {
    for width in [100, 54] {
        for switch in [false, true] {
            let (mut nav, drawer, other, _, _) = local_mark_fixture(width);
            let folded = nav.app.folded.clone();
            let narrowing = nav.app.narrowed_to;
            let origin = nav.app.current_mark().unwrap();
            let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
            preview.select(drawer, &mut nav);
            assert!(nav.app.show_drawers);
            assert!(nav.app.narrowed_to.is_none());
            assert_eq!(nav.app.current_mark().unwrap().source_line, 5);
            if switch {
                preview.select(other, &mut nav);
                assert_eq!(nav.app.current_mark().unwrap().source_line, 10);
            }
            preview.restore(&mut nav);
            assert!(
                nav.app.folded == folded,
                "cancel restores only preview folds"
            );
            assert!(!nav.app.show_drawers);
            assert_eq!(nav.app.narrowed_to, narrowing);
            assert_eq!(
                nav.app.current_mark().unwrap().source_line,
                origin.source_line
            );
            assert_eq!(
                nav.app.current_mark().unwrap().screen_offset,
                origin.screen_offset
            );
            let (_, canonical, drawers, _) = nav.app.buffer.shared_state().search_snapshot();
            assert!(canonical == folded);
            assert!(!drawers);
        }
    }
}

#[test]
fn local_mark_preview_cancel_preserves_peer_edits_including_conflicting_folds() {
    let (mut nav, drawer, _, hidden, peer_heading) = local_mark_fixture(100);
    let mut peer = nav.app.attached_view(100, 30, None);
    let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
    preview.select(drawer, &mut nav);
    peer.refresh_buffer_state();
    peer.folded.insert(peer_heading);
    let drawer_offset = peer.source.find(":PROPERTIES:").unwrap();
    peer.folded
        .set(drawer_offset, Some(crate::folds::Fold::Drawer));
    peer.folded.set(hidden, Some(crate::folds::Fold::Body));
    peer.reflow(100, 30);
    preview.restore(&mut nav);
    peer.refresh_buffer_state();
    assert_eq!(
        peer.folded.get(peer_heading),
        Some(crate::folds::Fold::Subtree)
    );
    assert_eq!(peer.folded.get(hidden), Some(crate::folds::Fold::Body));
    assert_eq!(
        peer.folded.get(drawer_offset),
        Some(crate::folds::Fold::Drawer)
    );
    assert!(!peer.show_drawers);
    assert!(nav.app.folded == peer.folded);
}

#[test]
fn local_mark_preview_accept_keeps_reveal_and_departure_undoes_it() {
    use super::super::buffer::LandOnMark;
    for accept in [true, false] {
        let (mut nav, drawer, _, hidden, _) = local_mark_fixture(54);
        let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
        preview.select(drawer.clone(), &mut nav);
        if accept {
            assert!(preview.accept(&mut nav).is_none());
            assert!(
                !nav.app.folded.contains(&hidden),
                "acceptance keeps the reveal"
            );
            assert!(nav.app.show_drawers);
            assert!(nav.app.narrowed_to.is_none());
            let Landing::Mark(mark) = drawer.landing else {
                unreachable!()
            };
            assert!(nav.app.land_on_mark(&mark));
            assert!(!nav.app.folded.contains(&hidden));
            assert!(nav.app.show_drawers);
            assert!(nav.app.narrowed_to.is_none());
            assert_eq!(nav.app.current_mark().unwrap().source_line, 5);
        } else {
            preview.select(target("different-buffer"), &mut nav);
            // Undo happens at departure, before the other buffer publishes.
            assert!(nav.app.folded.contains(&hidden));
            assert!(!nav.app.show_drawers);
            assert!(nav.app.narrowed_to.is_some());
            preview.restore(&mut nav);
        }
    }
}

fn pointer_host() -> Navigation {
    let path = std::path::Path::new("preview-pointer-origin.org");
    Navigation::new(
        super::super::App::new("* Origin\n", path, 80, 20),
        None,
        false,
        path.to_owned(),
    )
}

#[test]
fn changed_request_captures_its_own_preview_lifecycle_and_cause() {
    let _observation = crate::wake::NotificationContext::observe_workers_scope_for_test();
    use crate::event_trace::{self as trace, Context, Origin, Record};
    if !crate::test_fixtures::run_isolated(
        "tui::preview::tests::changed_request_captures_its_own_preview_lifecycle_and_cause",
        |_| {},
    ) {
        return;
    }
    let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let mut nav = pointer_host();
    let selected = target("lifecycle-selected");
    let initiating = Context::root(trace::new_event_id());
    let identity = trace::CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "menu-next",
    };
    {
        let _context = trace::context_guard(initiating);
        let _command = trace::command_guard(Some(identity));
        let mut preview = Preview::new(
            PreviewOptions::FIND_FILE,
            (nav.location().path, nav.location().revision),
        );
        preview.select(selected.clone(), &mut nav);
        assert_eq!(
            preview.worker.as_ref().unwrap().requested_context(),
            Some(preview.timing.as_ref().unwrap().context)
        );
        preview.select(selected, &mut nav);
    }
    trace::flush();
    let mut records = Vec::new();
    while let Ok(batch) = reader.try_recv() {
        records.extend(batch.records[..batch.len].iter().flatten().copied());
    }
    let starts: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::EventStarted {
                id,
                origin: Origin::AsyncPreview,
                ..
            } => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(
        starts.len(),
        1,
        "changed request starts once; repeated selection does not"
    );
    assert_ne!(starts[0], initiating.event_id);
    assert!(records.iter().any(|record| matches!(record,
            Record::PreviewCause { id, initiating: cause, command: Some(command) }
            if *id == starts[0] && *cause == initiating && *command == identity)));
    assert!(
        records.iter().any(|record| matches!(record,
            Record::EventEnded { id, outcome: trace::Outcome::Cancelled, .. } if *id == starts[0]))
    );
}

#[test]
fn preview_timing_requires_exact_paint_and_flush_and_preserves_missing_cause() {
    use crate::event_trace::{self as trace, Context, Origin, Record};
    if !crate::test_fixtures::run_isolated(
        "tui::preview::tests::preview_timing_requires_exact_paint_and_flush_and_preserves_missing_cause",
        |_| {},
    ) {
        return;
    }
    let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let nav = pointer_host();
    let layout = nav.window().frame_layout();
    let host = super::super::window::WindowRef {
        frame: layout.frame,
        window: layout.window,
    };
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let allocation = super::super::window::AuxiliaryAllocation::inset(layout.rects.body);
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.set_timing_owner(host);
    let first = target("timed-first");
    let second = target("timed-second");
    let unrelated = Context::root(trace::new_event_id());
    let _unrelated = trace::context_guard(unrelated);
    let _command = trace::command_guard(Some(trace::CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "unrelated-command",
    }));
    {
        let _missing_owner = trace::DeferredOwner::default().enter();
        preview.select_in(first.clone(), allocation);
    }
    let first_id = preview.engine.timing.as_ref().unwrap().context.event_id;
    preview.settle_for_test();
    // Worker readiness and serial-only pointer publication cannot finish timing.
    preview.stage_allocated(owner, layout, allocation);
    preview.commit_paint(Some(1));
    assert!(preview.engine.timing.is_some());
    preview.stage_allocated(owner, layout, allocation);
    preview.engine.commit_paint_at(None, Some(Instant::now()));
    assert!(preview.engine.timing.is_some());
    // A covered frame stages nothing, and a wrong host supplies no authority.
    preview
        .engine
        .commit_paint_at(Some(2), Some(Instant::now()));
    assert!(preview.engine.timing.is_some());
    let mut wrong = layout;
    wrong.window = super::super::window::WindowId::at(9);
    preview.stage_allocated(owner, wrong, allocation);
    preview
        .engine
        .commit_paint_at(Some(3), Some(Instant::now()));
    assert!(preview.engine.timing.is_some());
    let flushed_at = Instant::now();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        preview.stage_allocated(owner, layout, allocation);
        preview.engine.commit_paint_at(Some(4), Some(flushed_at));
    });
    assert_eq!(allocations, 0);
    assert!(preview.engine.timing.is_none());
    preview
        .engine
        .commit_paint_at(Some(4), Some(Instant::now()));
    // Old retained content and a cancelled/superseded stage cannot finish a new request.
    let (gated, gate) = gated_target_for_test("timed-gated");
    preview.select_in(gated, allocation);
    if let Placement::Auxiliary {
        shown: Some(shown), ..
    } = &mut preview.engine.placement
    {
        shown.search_error = Some("old displayed search failed".to_owned());
    }
    preview.poll();
    assert!(
        preview.engine.timing.is_some(),
        "old provider failure cannot fail the new request"
    );
    preview.stage_allocated(owner, layout, allocation);
    preview
        .engine
        .commit_paint_at(Some(5), Some(Instant::now()));
    assert!(preview.engine.timing.is_some());
    preview.select_in(second, allocation);
    gate.store(true, std::sync::atomic::Ordering::Release);
    preview.settle_for_test();
    preview.stage_allocated(owner, layout, allocation);
    preview
        .engine
        .commit_paint_at(Some(6), Some(Instant::now()));
    preview.select_in(first, allocation); // Cached revisit still requires its own proof.
    assert!(preview.engine.timing.is_some());
    preview.settle_for_test();
    preview.stage_allocated(owner, layout, allocation);
    preview
        .engine
        .commit_paint_at(Some(7), Some(Instant::now()));
    assert!(preview.engine.timing.is_none());
    let mut missing = target("timing-failure");
    missing.key = (Default::default(), None);
    missing.text = None;
    preview.select_in(missing, allocation);
    let failed_id = preview.engine.timing.as_ref().unwrap().context.event_id;
    preview.settle_for_test();
    assert!(preview.error().is_some());
    assert!(preview.engine.timing.is_none());
    preview.select_in(target("timing-suspended"), allocation);
    preview.suspend();
    assert!(preview.engine.timing.is_none());
    preview.clear();
    drop(preview);
    // Window-placement landings share the same proof, even without a load.
    for (width, options) in [
        (100, PreviewOptions::MARKS),
        (54, PreviewOptions::MARKS),
        (100, PreviewOptions::XREF),
        (54, PreviewOptions::XREF),
    ] {
        let (mut nav, first, second, _, _) = local_mark_fixture(width);
        let mut local = Preview::new(options, first.key.clone());
        local.select(first, &mut nav);
        local.settle(&mut nav);
        assert!(local.worker.is_none(), "same-buffer landing uses no loader");
        assert!(local.timing.is_some());
        let layout = nav.window().frame_layout();
        local.stage_window_paint(&nav, layout);
        local.commit_paint_at(Some(8), Some(Instant::now()));
        assert!(local.timing.is_none());
        local.select(second, &mut nav);
        local.settle(&mut nav);
        local.commit_paint_at(Some(9), Some(Instant::now()));
        assert!(
            local.timing.is_some(),
            "old landing paint cannot complete a new mark"
        );
        local.stage_window_paint(&nav, layout);
        local.commit_paint_at(Some(10), Some(Instant::now()));
        assert!(local.timing.is_none());
    }
    trace::flush();
    let mut records = Vec::new();
    while let Ok(batch) = reader.try_recv() {
        records.extend(batch.records[..batch.len].iter().flatten().copied());
    }
    assert!(records.iter().any(|record| matches!(record,
            Record::EventEnded { id, outcome: trace::Outcome::Failed, .. } if *id == failed_id)));
    assert!(
        !records.iter().any(|record| matches!(record,
            Record::PreviewCause { id, .. } if *id == first_id)),
        "unowned request must not borrow ambient input"
    );
    assert!(records.iter().any(|record| matches!(record,
            Record::EventEnded { id, origin: Origin::AsyncPreview, outcome: trace::Outcome::Presented, ended, .. }
            if *id == first_id && *ended == flushed_at)));
    assert!(records.iter().any(|record| matches!(record,
            Record::ResultPublication { context, serial: 4, at, .. }
            if context.event_id == first_id && *at == flushed_at)));
    assert_eq!(
        records
            .iter()
            .filter(|record| matches!(record,
            Record::EventEnded { id, .. } if *id == first_id))
            .count(),
        1
    );
    assert!(records.iter().any(|record| matches!(
        record,
        Record::EventEnded {
            origin: Origin::AsyncPreview,
            outcome: trace::Outcome::Coalesced,
            ..
        }
    )));
}

#[test]
fn publication_requires_the_committed_current_selection_and_reports_real_changes() {
    let nav = pointer_host();
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let layout = nav.app.frame_layout();
    let allocation = super::super::window::AuxiliaryAllocation::inset(layout.rects.body);
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let first = target("publication-first");
    assert!(preview.select_in(first.clone(), allocation));
    assert!(!preview.select_in(first, allocation));
    assert!(!preview.committed_selection(Some(1)));
    preview.settle_for_test();
    preview.stage_allocated(owner, layout, allocation);
    preview.commit_paint(Some(1));
    assert!(preview.committed_selection(Some(1)));
    assert!(!preview.committed_selection(Some(2)));
    assert!(preview.select_in(target("publication-second"), allocation));
    assert!(
        !preview.committed_selection(Some(1)),
        "retained old preview is not the selected result"
    );
    preview.settle_for_test();
    preview.stage_allocated(owner, layout, allocation);
    preview.commit_paint(None);
    assert!(!preview.committed_selection(Some(2)));
    preview.stage_allocated(owner, layout, allocation);
    preview.commit_paint(Some(2));
    assert!(preview.committed_selection(Some(2)));
}

#[test]
fn allocated_error_and_empty_body_revoke_provider_pointer_authority() {
    let mut nav = pointer_host();
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let layout = nav.app.frame_layout();
    let allocation = super::super::window::AuxiliaryAllocation::inset(layout.rects.body);
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.select_in(long_target("inset-error"), allocation);
    preview.settle_for_test();
    preview.stage_allocated(owner, layout, allocation);
    preview.commit_paint(Some(1));
    assert_eq!(preview.painted_owner(), Some(owner));
    let mut missing = target("missing");
    missing.key.0 = "/missing-c475-error-preview.org".into();
    missing.text = None;
    preview.select_in(missing, allocation);
    preview.settle_for_test();
    assert!(preview.error().is_some());
    assert!(
        preview.frame_layout().is_some(),
        "old provider remains cached"
    );
    let mut canvas = super::super::canvas::Canvas::new(80, 20);
    preview
        .draw_allocated(&mut canvas, layout, allocation)
        .unwrap();
    let body = allocation.layout(layout).rects.body;
    assert!(canvas.row_text(body.y).contains("Preview failed"));
    preview.stage_allocated(owner, layout, allocation);
    preview.commit_paint(Some(2));
    assert!(preview.painted_owner().is_none());
    let point = preview.displayed_top_for_test();
    preview
        .scroll(
            owner,
            super::super::keymap::Command::PreviewScrollDown,
            body.y,
            body.x,
            Some(2),
        )
        .unwrap();
    assert_eq!(preview.displayed_top_for_test(), point);
    assert!(
        preview
            .pointer_mark(
                &mut nav,
                super::super::keymap::Command::PreviewOpenPoint,
                body.y,
                body.x,
                Some(2)
            )
            .unwrap()
            .is_none()
    );
    preview.select_in(long_target("inset-error"), allocation);
    preview.settle_for_test();
    let empty = super::super::window::AuxiliaryAllocation::inset(super::super::canvas::Rect {
        width: 2,
        height: 4,
        ..layout.rects.body
    });
    preview.stage_allocated(owner, layout, empty);
    preview.commit_paint(Some(3));
    assert!(preview.painted_owner().is_none());
}

fn long_target(name: &str) -> Target {
    let mut target = target(name);
    let text = (0..80)
        .map(|row| format!("* line {row} α界 body\n"))
        .collect::<String>();
    target.text = Some(Arc::new(
        Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Owned(text),
            literals: Default::default(),
            source_spans: Vec::new(),
            origins: None,
        }
        .into(),
    ));
    target
}

fn paint_auxiliary(
    preview: &mut AuxiliaryPreview,
    nav: &Navigation,
    serial: u64,
) -> super::super::window::FrameLayout {
    let layout = preview.frame_layout().unwrap();
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let mut canvas = super::super::canvas::Canvas::new(80, 20);
    preview.draw_in(&mut canvas, layout).unwrap();
    preview.stage_paint(owner, layout);
    preview.commit_paint(Some(serial));
    layout
}

#[test]
fn auxiliary_wheel_requires_committed_geometry_and_keeps_provider_provisional() {
    let nav = pointer_host();
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::LINK_COMPANION);
    preview.select(long_target("passive-scroll"), 80, 20);
    settle(&mut preview);
    let layout = preview.frame_layout().unwrap();
    let point = preview.displayed_top_for_test();
    preview.stage_paint(owner, layout);
    preview
        .scroll(
            owner,
            super::super::keymap::Command::PreviewScrollDown,
            layout.rects.body.y,
            layout.rects.body.x,
            Some(1),
        )
        .unwrap();
    assert_eq!(
        preview.displayed_top_for_test(),
        point,
        "uncommitted drawing grants no wheel authority"
    );
    preview.commit_paint(Some(1));
    preview
        .scroll(
            owner,
            super::super::keymap::Command::PreviewScrollDown,
            layout.rects.body.y,
            layout.rects.body.x,
            Some(2),
        )
        .unwrap();
    assert_eq!(
        preview.displayed_top_for_test(),
        point,
        "stale serial grants no wheel authority"
    );
    for _ in 0..4 {
        preview
            .scroll(
                owner,
                super::super::keymap::Command::PreviewScrollDown,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(1),
            )
            .unwrap();
    }
    assert!(preview.displayed_top_for_test() > point);
    assert!(
        preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .runtime()
            .is_none(),
        "relative scrolling does not register a passive provider"
    );
    assert!(
        preview.engine.interaction.is_some(),
        "shared checkpoint owns manual scroll"
    );
    settle(&mut preview);
    preview.resize(54, 14);
    let top = preview.displayed_top_for_test();
    preview
        .scroll(
            owner,
            super::super::keymap::Command::PreviewScrollDown,
            layout.rects.body.y,
            layout.rects.body.x,
            Some(1),
        )
        .unwrap();
    assert_eq!(
        preview.displayed_top_for_test(),
        top,
        "old allocation cannot scroll a refitted provider"
    );
}

#[test]
fn unrelated_rebound_command_does_not_admit_or_open_preview() {
    let mut nav = pointer_host();
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.select(long_target("rebound-preview"), 80, 20);
    settle(&mut preview);
    let layout = paint_auxiliary(&mut preview, &nav, 1);
    assert!(
        preview
            .pointer(
                &mut nav,
                super::super::keymap::Command::InputStart,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(1),
                (80, 20)
            )
            .unwrap()
            .is_none()
    );
    assert!(preview.engine.interaction.is_none());
    assert!(
        preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .runtime()
            .is_none()
    );
}

#[test]
fn unused_preview_presentation_bookkeeping_does_not_allocate() {
    let nav = pointer_host();
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.select(long_target("unused-pointer-preview"), 80, 20);
    settle(&mut preview);
    let layout = paint_auxiliary(&mut preview, &nav, 1);
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for serial in 2..34 {
            preview.stage_paint(owner, layout);
            preview.commit_paint(Some(serial));
            preview.poll();
        }
    });
    assert_eq!(allocations, 0);
    assert!(preview.engine.interaction.is_none());
}

#[test]
fn auxiliary_wheel_resets_before_acceptance_and_cached_revisit() {
    use super::super::keymap::Command;
    let mut nav = pointer_host();
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let first = long_target("wheel-first");
    let second = long_target("wheel-second");
    preview.select(first.clone(), 80, 20);
    settle(&mut preview);
    let layout = paint_auxiliary(&mut preview, &nav, 1);
    let original = preview
        .engine
        .auxiliary_shown()
        .unwrap()
        .buffer
        .view()
        .window_rows();
    for _ in 0..5 {
        assert!(
            preview
                .pointer(
                    &mut nav,
                    Command::PreviewScrollDown,
                    layout.rects.body.y,
                    layout.rects.body.x,
                    Some(1),
                    (80, 20)
                )
                .unwrap()
                .is_none()
        );
    }
    let scrolled = preview
        .engine
        .auxiliary_shown()
        .unwrap()
        .buffer
        .view()
        .window_rows();
    assert!(scrolled.top > original.top);
    settle(&mut preview);
    preview.select(second, 80, 20);
    settle(&mut preview);
    preview.select(first, 80, 20);
    settle(&mut preview);
    assert!(preview.engine.interaction.is_none());
    assert_eq!(
        preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .view()
            .window_rows()
            .top,
        original.top
    );
    let layout = paint_auxiliary(&mut preview, &nav, 2);
    preview
        .pointer(
            &mut nav,
            Command::PreviewScrollDown,
            layout.rects.body.y,
            layout.rects.body.x,
            Some(2),
            (80, 20),
        )
        .unwrap();
    settle(&mut preview);
    let (_, buffer) = preview.accept(80, 20).unwrap();
    assert_eq!(buffer.view().window_rows().top, original.top);
}

#[test]
fn ordinary_click_accepts_displayed_file_while_new_selection_is_pending() {
    use super::super::keymap::Command;
    let mut nav = pointer_host();
    let origin = (nav.current_path.clone(), None);
    let mut preview = Preview::new(PreviewOptions::FIND_FILE, origin);
    let first = long_target("click-displayed");
    preview.select(first.clone(), &mut nav);
    preview.settle(&mut nav);
    let layout = nav.app.frame_layout();
    preview.stage_window_paint(&nav, layout);
    preview.commit_paint(Some(1));
    preview.select(long_target("click-new-selection"), &mut nav);
    let mark = preview
        .pointer(
            &mut nav,
            Command::PreviewOpenPoint,
            layout.rects.body.y,
            layout.rects.body.x,
            Some(1),
        )
        .unwrap()
        .unwrap();
    assert_eq!(mark.path, first.key.0);
    preview.accept_point(&mut nav, &mark);
    assert_eq!(nav.current_path, first.key.0);
    assert!(preview.interaction.is_none());
    assert!(!preview.waiting());
}

#[test]
fn ordinary_wheel_cancel_restores_invoking_window() {
    use super::super::keymap::Command;
    let mut nav = pointer_host();
    let origin = nav.current_path.clone();
    let before = nav.location();
    let mut preview = Preview::new(PreviewOptions::FIND_FILE, (origin.clone(), None));
    preview.select(long_target("cancel-wheel"), &mut nav);
    preview.settle(&mut nav);
    let layout = nav.app.frame_layout();
    preview.stage_window_paint(&nav, layout);
    preview.commit_paint(Some(1));
    preview
        .pointer(
            &mut nav,
            Command::PreviewScrollDown,
            layout.rects.body.y,
            layout.rects.body.x,
            Some(1),
        )
        .unwrap();
    preview.restore(&mut nav);
    assert_eq!(nav.current_path, origin);
    assert_eq!(nav.location(), before);
    assert!(preview.interaction.is_none());
}

#[test]
fn ordinary_keyboard_acceptance_restores_original_mark_landing() {
    use super::super::keymap::Command;
    let mut nav = pointer_host();
    let mut preview = Preview::new(PreviewOptions::FIND_FILE, (nav.current_path.clone(), None));
    let mut selected = long_target("keyboard-original-landing");
    selected.landing = Landing::Mark(FileMark::source(
        &selected.key.0,
        None,
        Mark::source(None, 8, 1, 0),
    ));
    preview.select(selected.clone(), &mut nav);
    preview.settle(&mut nav);
    let before = nav.window_mut().preview_location(&selected.key);
    let layout = nav.app.frame_layout();
    preview.stage_window_paint(&nav, layout);
    preview.commit_paint(Some(1));
    for _ in 0..12 {
        preview
            .pointer(
                &mut nav,
                Command::PreviewScrollDown,
                layout.rects.body.y,
                layout.rects.body.x,
                Some(1),
            )
            .unwrap();
    }
    let (key, buffer) = preview.accept(&mut nav).unwrap();
    nav.accept_picked(key, buffer);
    assert_eq!(nav.window_mut().preview_location(&selected.key), before);
}

fn fitted(preview: &mut AuxiliaryPreview) -> (usize, usize) {
    match &mut preview.engine.placement {
        Placement::Auxiliary {
            shown: Some(shown), ..
        } => shown.buffer.view_mut().fitted(),
        _ => panic!("no auxiliary preview"),
    }
}

fn settle(preview: &mut AuxiliaryPreview) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while preview.waiting() {
        preview.poll();
        assert!(
            Instant::now() < deadline,
            "auxiliary preview did not settle"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(preview.error(), None);
}

#[test]
fn source_preview_receives_session_defaults_before_first_publication() {
    use super::super::line_wrap::{Defaults, Style};
    let scratch = crate::test_fixtures::FixtureDir::new(&[(
        "wide.rs",
        b"fn source_preview() { let answer = 42; }\n",
    )]);
    let selected = Target {
        key: (scratch.path().join("wide.rs"), None),
        landing: Landing::Start,
        text: None,
        preparation: None,
        search: None,
    };
    for style in [Style::Off, Style::Character, Style::Indented] {
        let defaults = Defaults { style };
        let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
        preview.set_source_layout(defaults);
        preview.select(selected.clone(), 30, 10);
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
        let super::super::navigation::Buffer::Source(view) =
            preview.engine.auxiliary_shown().unwrap().buffer.payload()
        else {
            panic!("source fixture");
        };
        assert_eq!(view.buffer.line_wrap.style(), style);
        assert_eq!(view.buffer.line_wrap.local(), None);
    }
}

#[test]
fn suspended_source_preview_resumes_same_snapshot_and_syntax_without_rereading() {
    use crate::document::mode::runtime::RequestUpdate;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let scratch = crate::test_fixtures::FixtureDir::new(&[(
        "resume.rs",
        b"fn colored_preview() { let answer = 42; }\n",
    )]);
    for prepared in [false, true] {
        let path = scratch
            .path()
            .join(if prepared { "prepared.rs" } else { "resume.rs" });
        std::fs::write(&path, "fn colored_preview() { let answer = 42; }\n").unwrap();
        let loads = Arc::new(AtomicUsize::new(0));
        let selected = Target {
            key: (path.clone(), None),
            landing: Landing::Start,
            text: None,
            preparation: prepared.then(|| {
                Arc::new(PreparedFixture {
                    identity: PreparationIdentity {
                        producer: crate::command_name::Name::core("resume-source-fixture"),
                        revision: 1,
                        options: 0,
                    },
                    loads: loads.clone(),
                }) as Arc<dyn TargetPreparation>
            }),
            search: None,
        };
        let mut preview = AuxiliaryPreview::for_test(PreviewOptions::LINK_COMPANION);
        let clock = preview.engine.inject_clock();
        preview.select(selected.clone(), 80, 20);
        settle(&mut preview);
        let original = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .payload()
            .resource_data();
        let runtime = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .view()
            .preview_runtime()
            .clone();
        let super::super::navigation::Buffer::Source(view) =
            preview.engine.auxiliary_shown().unwrap().buffer.payload()
        else {
            panic!("source fixture");
        };
        assert!(view.first_viewport_ready());
        assert!(view.first_viewport_has_syntax_color());
        assert_ne!(runtime.request_update(), RequestUpdate::Inactive);
        preview.suspend();
        assert_eq!(runtime.request_update(), RequestUpdate::Inactive);
        let super::super::navigation::Buffer::Source(view) =
            preview.engine.auxiliary_shown().unwrap().buffer.payload()
        else {
            panic!("source fixture");
        };
        assert!(
            !view.first_viewport_has_syntax_color(),
            "hidden syntax rows are released"
        );
        assert!(
            !view.first_viewport_ready(),
            "hidden demand cannot retain styled rows"
        );
        assert!(preview.engine.worker.is_none());
        assert!(!preview.ready_for(&selected));
        std::fs::remove_file(&path).unwrap();
        preview.select(selected.clone(), 80, 20);
        assert!(
            preview.engine.requested.is_none(),
            "resume uses the retained provider"
        );
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
        assert_ne!(runtime.request_update(), RequestUpdate::Inactive);
        let shown = preview.engine.auxiliary_shown().unwrap();
        assert!(Arc::ptr_eq(
            &original,
            &shown.buffer.payload().resource_data()
        ));
        let super::super::navigation::Buffer::Source(view) = shown.buffer.payload() else {
            panic!("source fixture");
        };
        assert!(view.first_viewport_ready());
        assert!(
            view.first_viewport_has_syntax_color(),
            "resumed first frame has syntax"
        );
        let syntax_gate = view.gate_syntax_publication_for_test();
        let away = target("source-resume-away");
        preview.select(away.clone(), 80, 20);
        settle(&mut preview);
        assert_eq!(runtime.request_update(), RequestUpdate::Inactive);
        let retained = preview
            .engine
            .kept
            .iter_mut()
            .find(|old| old.payload().target().same(&selected))
            .unwrap();
        let RetainedPreview::Prepared(candidate, _) = &mut **retained.payload_mut() else {
            panic!("retained source candidate");
        };
        candidate.since = candidate.clock.now() - STYLE_HOLD_LIMIT - Duration::from_secs(1);
        let super::super::navigation::Buffer::Source(view) = candidate.buffer.payload() else {
            panic!("source fixture");
        };
        assert!(!view.first_viewport_ready());
        assert!(!view.first_viewport_has_syntax_color());
        preview.select(selected.clone(), 80, 20);
        assert_ne!(
            runtime.request_update(),
            RequestUpdate::Inactive,
            "the retained A/B/A provider must reactivate before readiness"
        );
        assert!(preview.engine.requested.is_none());
        let renewed = preview.engine.pending.as_ref().unwrap().since;
        assert_eq!(renewed, *clock.lock().unwrap());
        *clock.lock().unwrap() += Duration::from_millis(100);
        for _ in 0..3 {
            preview.poll();
            assert!(!preview.ready_for(&selected));
            assert!(preview.displayed_target().unwrap().same(&away));
            assert_eq!(preview.engine.pending.as_ref().unwrap().since, renewed);
        }
        drop(syntax_gate);
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
        assert_ne!(runtime.request_update(), RequestUpdate::Inactive);
        let shown = preview.engine.auxiliary_shown().unwrap();
        assert!(Arc::ptr_eq(
            &original,
            &shown.buffer.payload().resource_data()
        ));
        let super::super::navigation::Buffer::Source(view) = shown.buffer.payload() else {
            panic!("source fixture");
        };
        assert!(view.first_viewport_ready());
        assert!(
            view.first_viewport_has_syntax_color(),
            "retained A/B/A first frame has syntax"
        );
        assert_eq!(loads.load(Ordering::Relaxed), usize::from(prepared));
    }
}

#[test]
fn suspended_preview_revokes_and_restores_mode_provider_lifecycle() {
    use std::sync::atomic::Ordering;
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::LINK_COMPANION);
    let selected = target("mode-provider-resume");
    preview.select(selected.clone(), 80, 20);
    settle(&mut preview);
    let runtime = crate::document::mode::runtime::test_provider::MODE
        .create_runtime(&selected.key.0, &crate::test_fixtures::catalog());
    let fixture = crate::document::mode::runtime::test_provider::fixture(&selected.key.0);
    let Placement::Auxiliary {
        shown: Some(shown), ..
    } = &mut preview.engine.placement
    else {
        panic!("shown auxiliary");
    };
    let super::super::navigation::Buffer::Document(document) = shown.buffer.payload_mut() else {
        panic!("document fixture");
    };
    runtime.initialize(document.app.buffer.prepared_document().resource());
    document.app.buffer.replace_runtime_for_test(runtime);
    preview.suspend();
    preview.suspend();
    assert_eq!(fixture.suspended.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.resumed.load(Ordering::Relaxed), 0);
    assert!(!fixture.dropped.load(Ordering::Acquire));
    preview.select(selected.clone(), 80, 20);
    settle(&mut preview);
    assert!(preview.ready_for(&selected));
    assert_eq!(fixture.resumed.load(Ordering::Relaxed), 1);
    preview.select(selected.clone(), 80, 20);
    settle(&mut preview);
    assert_eq!(fixture.resumed.load(Ordering::Relaxed), 1);
    preview.select(target("mode-provider-away"), 80, 20);
    settle(&mut preview);
    assert_eq!(fixture.suspended.load(Ordering::Relaxed), 2);
    assert_eq!(fixture.resumed.load(Ordering::Relaxed), 1);
    assert!(!fixture.dropped.load(Ordering::Acquire));
    preview.select(selected.clone(), 80, 20);
    assert_eq!(
        fixture.resumed.load(Ordering::Relaxed),
        2,
        "A/B/A must reactivate the retained provider before restoring it"
    );
    settle(&mut preview);
    assert!(preview.ready_for(&selected));
    preview.select(selected, 80, 20);
    settle(&mut preview);
    assert_eq!(fixture.resumed.load(Ordering::Relaxed), 2);
    assert!(!fixture.dropped.load(Ordering::Acquire));
}

#[test]
fn passive_companion_rejects_ready_superseded_publication_while_picker_follows() {
    for (options, follows) in [
        (PreviewOptions::LINK_COMPANION, false),
        (PreviewOptions::FIND_FILE, true),
    ] {
        let mut preview = AuxiliaryPreview::for_test(options);
        let old = target("superseded-ready");
        let current = target("current-intent");
        preview.select(old.clone(), 80, 20);
        settle(&mut preview);
        let Placement::Auxiliary { shown, ready, .. } = &mut preview.engine.placement else {
            panic!("auxiliary placement");
        };
        let superseded = shown.take().unwrap();
        *ready = false;
        preview.engine.superseded = Some(superseded);
        preview.engine.selected = Some(current);
        preview.engine.follow_run(None);
        assert_eq!(preview.engine.auxiliary_shown().is_some(), follows);
        assert_eq!(preview.engine.superseded.is_none(), follows);
        if follows {
            assert!(preview.displayed_target().unwrap().same(&old));
        }
    }
}

#[test]
fn a_finished_old_selection_cannot_publish_or_be_accepted() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let old = target("old-selection");
    let current = target("current-selection");
    preview.select(old.clone(), 80, 20);
    preview.engine.worker.as_ref().unwrap().wait_finished();
    preview.select(current.clone(), 80, 20);
    assert!(preview.accept(80, 20).is_none());
    settle(&mut preview);
    assert!(!preview.ready_for(&old));
    assert!(preview.ready_for(&current));
    let (key, _provider) = preview.accept(80, 20).unwrap();
    assert_eq!(key, current.key);
    assert!(preview.engine.selected.is_none());
    assert!(preview.engine.auxiliary_shown().is_none());
    assert!(preview.engine.worker.is_none());
}

#[test]
fn resize_invalidates_ready_and_inflight_geometry() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let selected = target("resized-preview");
    preview.select(selected.clone(), 80, 20);
    preview.engine.worker.as_ref().unwrap().wait_finished();
    preview.resize(32, 10);
    assert!(preview.accept(32, 10).is_none());
    settle(&mut preview);
    assert_eq!(fitted(&mut preview), (32, 11));
    preview.resize(100, 24);
    assert!(!preview.ready_for(&selected));
    assert!(preview.frame_layout().is_some());
    settle(&mut preview);
    assert_eq!(fitted(&mut preview), (100, 25));
}

#[test]
fn cancelling_releases_ready_and_completed_worker_candidates() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let selected = target("cancelled-preview");
    preview.select(selected.clone(), 80, 20);
    preview.engine.worker.as_ref().unwrap().wait_finished();
    preview.clear();
    assert!(!preview.poll());
    assert!(!preview.waiting());
    assert!(preview.engine.worker.is_none());
    assert!(preview.accept(80, 20).is_none());
    preview.select(selected.clone(), 80, 20);
    settle(&mut preview);
    assert!(preview.ready_for(&selected));
    preview.clear();
    assert!(preview.frame_layout().is_none());
    assert!(preview.accept(80, 20).is_none());
}

#[test]
fn prefetch_uses_shared_admission_and_preserves_prepared_rows() {
    use crate::event_trace::{self as trace, Origin, Record};
    if !crate::test_fixtures::run_isolated(
        "tui::preview::tests::prefetch_uses_shared_admission_and_preserves_prepared_rows",
        |_| {},
    ) {
        return;
    }
    let mut reader = trace::start_session(256, 64, Instant::now()).unwrap();
    let nav = pointer_host();
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.set_timing_owner(nav.selected_window_ref());
    preview.clock_for_test();
    preview.select(target("prefetch-origin"), 80, 20);
    settle(&mut preview);
    assert!(!preview.engine.picker().current_line);
    let file =
        crate::test_fixtures::FixtureDir::new(&[("neighbour.py", b"def neighbour(): pass\n")]);
    let path = file.path().join("neighbour.py");
    let resource =
        crate::loading::read_file_snapshot(&path, &crate::worker::WorkerPermit::for_test())
            .unwrap();
    let mut neighbour = target("prefetch-next");
    neighbour.key = (path, None);
    neighbour.text = None;
    neighbour.landing = Landing::Source(SourceHint {
        stamp: resource.file_stamp.clone().unwrap(),
        byte: 0,
    });
    preview.prefetch_after_present([None, Some(neighbour.clone())]);
    preview.settle_prefetch_for_test();
    assert_eq!(preview.engine.kept.len(), 1);
    let preparation_entries = match &**preview.engine.kept[0].payload() {
        RetainedPreview::Prepared(candidate, _) => {
            let super::super::navigation::Buffer::Source(view) = candidate.buffer.payload() else {
                panic!("source preview expected");
            };
            let height = super::super::buffer::Fit::frame_layout(&**view)
                .rects
                .body
                .height;
            view.assert_preview_syntax_bounds_for_test(height, false);
            assert!(candidate.configured.unwrap().picker.current_line);
            assert!(
                candidate.configured.unwrap().picker == preview.engine.picker_for(Some(&neighbour))
            );
            candidate.readiness_entries
        }
        _ => panic!("a speculative result keeps its prepared candidate"),
    };
    let load = preview.gate_requests_for_test();
    let validation = preview.gate_validation_for_test();
    preview.select(neighbour.clone(), 80, 20);
    preview.poll();
    assert!(preview.ready_for(&neighbour));
    assert!(!preview.foreground_pending_for_test());
    assert!(!load.1.load(std::sync::atomic::Ordering::Acquire));
    assert!(!validation.1.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(
        preview.engine.auxiliary_shown().unwrap().readiness_entries,
        preparation_entries
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(!preview.poll());
        }
    });
    assert_eq!(allocations, 0, "warm provisional preview polling allocates");
    // A later exact publication must rearm a retained provisional proof.
    let publication = {
        let shown = preview.engine.auxiliary_shown().unwrap();
        let super::super::navigation::Buffer::Source(view) = shown.buffer.payload() else {
            panic!("source preview expected");
        };
        view.gate_syntax_publication_for_test()
    };
    drop(publication);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let shown = preview.engine.auxiliary_shown().unwrap();
        let super::super::navigation::Buffer::Source(view) = shown.buffer.payload() else {
            panic!("source preview expected");
        };
        if view.waiting_with_provisional(true) {
            break;
        }
        assert!(Instant::now() < deadline, "publication did not arrive");
        std::thread::yield_now();
    }
    preview.poll();
    assert!(
        preview.engine.auxiliary_shown().unwrap().readiness_entries > preparation_entries,
        "a new publication did not rearm the retained proof"
    );
    let owner = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    let layout = paint_auxiliary(&mut preview, &nav, 1);
    preview.stage_paint(owner, layout);
    preview
        .engine
        .commit_paint_at(Some(1), Some(Instant::now()));
    preview.prefetch_after_present([None, None]);
    preview.select(target("prefetch-miss"), 80, 20);
    load.0.store(true, std::sync::atomic::Ordering::Release);
    settle(&mut preview);
    let layout = paint_auxiliary(&mut preview, &nav, 2);
    preview.stage_paint(owner, layout);
    preview
        .engine
        .commit_paint_at(Some(2), Some(Instant::now()));
    trace::flush();
    let mut records = Vec::new();
    while let Ok(batch) = reader.try_recv() {
        records.extend(batch.records[..batch.len].iter().flatten().copied());
    }
    assert_eq!(
        records
            .iter()
            .filter(|record| matches!(
                record,
                Record::EventStarted {
                    origin: Origin::AsyncPreview,
                    ..
                }
            ))
            .count(),
        3,
        "only the three selections create samples; idle work creates none"
    );
    let hits: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            Record::Attribute {
                key: "pere.preview.prefetch_hit",
                value: trace::AttributeValue::Bool(hit),
                ..
            } => Some(*hit),
            _ => None,
        })
        .collect();
    assert_eq!(hits, [true, false]);
}

#[test]
fn speculative_slots_share_eviction_and_idle_attempts_are_finite() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    for index in 0..6 {
        preview.select(target(&format!("kept-{index}")), 80, 20);
        settle(&mut preview);
    }
    assert_eq!(preview.engine.kept.len(), KEPT_LOADS);
    let neighbours = [Some(target("left")), Some(target("right"))];
    preview.prefetch_after_present(neighbours);
    assert_eq!(
        preview.engine.kept.len() + preview.engine.prefetch.as_ref().unwrap().reserved(),
        KEPT_LOADS
    );
    preview.settle_prefetch_for_test();
    preview.prefetch_after_present([None, None]);
    preview.settle_prefetch_for_test();
    assert!(
        preview
            .engine
            .kept
            .iter()
            .any(|old| old.payload().target().same(&target("left")))
    );
    assert!(
        preview
            .engine
            .kept
            .iter()
            .any(|old| old.payload().target().same(&target("right")))
    );
    assert!(
        !preview
            .engine
            .kept
            .iter()
            .any(|old| old.payload().target().same(&target("kept-0")))
    );
    assert_eq!(preview.engine.kept.len(), KEPT_LOADS);
    assert!(
        preview
            .engine
            .prefetch
            .as_ref()
            .unwrap()
            .remaining
            .iter()
            .all(Option::is_none)
    );
    let collections = preview.engine.prefetch_collections;
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            preview.set_prefetch_generation([0; 3]);
            assert!(!preview.needs_prefetch());
            preview.prefetch_after_present([None, None]);
            assert!(!preview.poll());
        }
    });
    assert_eq!(allocations, 0);
    assert!(!preview.prefetch_pending());
    assert_eq!(
        preview.engine.prefetch_collections, collections,
        "exhausted idle work does not re-enter collection"
    );
}

#[test]
fn revoked_speculation_cannot_adopt_or_evict_current_providers() {
    use std::sync::atomic::Ordering;
    for invalidation in [
        "revision",
        "query",
        "folds",
        "resize",
        "faces",
        "owner",
        "selection",
    ] {
        let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
        preview.select(target("current"), 80, 20);
        settle(&mut preview);
        let neighbour = target("obsolete");
        preview.prefetch_after_present([None, Some(neighbour)]);
        preview
            .engine
            .prefetch
            .as_mut()
            .unwrap()
            .job
            .as_mut()
            .unwrap()
            .wait_ready();
        match invalidation {
            "revision" | "query" | "folds" => {
                let index = match invalidation {
                    "revision" => 0,
                    "query" => 1,
                    _ => 2,
                };
                let mut generation = [0; 3];
                generation[index] = 1;
                preview.set_prefetch_generation(generation);
            }
            "resize" => preview.resize(54, 20),
            // Change the captured face generation, without mutating the
            // process-wide face table used by parallel tests.
            "faces" => preview.engine.prefetch.as_mut().unwrap().key.ready.theme = u64::MAX,
            "owner" => {
                let nav = pointer_host();
                preview.set_timing_owner(nav.selected_window_ref());
            }
            "selection" => preview.select(target("different"), 80, 20),
            _ => unreachable!(),
        }
        // The adapter reconciles on the next presentation, even when
        // foreground loading already dropped the speculative job.
        preview.engine.reconcile_prefetch();
        preview.poll();
        assert!(preview.engine.prefetch.is_none(), "{invalidation}");
        assert!(
            !preview
                .engine
                .kept
                .iter()
                .any(|old| old.payload().target().same(&target("obsolete"))),
            "{invalidation}"
        );
    }
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.select(target("cancel-origin"), 80, 20);
    settle(&mut preview);
    let gate = new_test_gate();
    preview.engine.test_prefetch_gate = Some(gate.clone());
    let next = target("foreground");
    preview.prefetch_after_present([None, Some(next.clone())]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gate.1.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let collections = preview.engine.prefetch_collections;
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!preview.poll());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        preview.engine.prefetch_collections, collections,
        "unrelated turns cannot enter an unready speculative job"
    );
    preview.select(next.clone(), 80, 20);
    assert!(
        preview.engine.prefetch.is_none(),
        "foreground load retires the gated job without joining"
    );
    settle(&mut preview);
    assert!(preview.ready_for(&next));
    gate.0.store(true, Ordering::Release);
    preview.poll();
    assert!(
        !preview
            .engine
            .kept
            .iter()
            .any(|old| old.payload().target().same(&next))
    );
}

#[test]
fn changed_kept_preview_reloads_from_disk() {
    let scratch = crate::test_fixtures::FixtureDir::new(&[("a.org", b"* A\noriginal\n")]);
    let mut first = target("file");
    first.key = (scratch.path().join("a.org"), None);
    first.text = None;
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let clock = preview.engine.inject_clock();
    preview.select(first.clone(), 80, 20);
    settle(&mut preview);
    let original = preview
        .engine
        .auxiliary_shown()
        .unwrap()
        .buffer
        .payload()
        .resource_data();
    preview.select(target("away"), 80, 20);
    settle(&mut preview);
    preview.select(first.clone(), 80, 20);
    settle(&mut preview);
    assert!(Arc::ptr_eq(
        &original,
        &preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .payload()
            .resource_data()
    ));
    let loaded_at = preview
        .engine
        .auxiliary_shown()
        .unwrap()
        .kept
        .checked_at()
        .unwrap();
    preview.select(target("away"), 80, 20);
    settle(&mut preview);
    std::fs::write(&first.key.0, "* A\nchanged body\n").unwrap();
    *clock.lock().unwrap() = loaded_at + RETAINED_PREVIEW_AGE;
    preview.select(first.clone(), 80, 20);
    assert!(
        preview.engine.validation.is_none(),
        "the inclusive five-second boundary is young"
    );
    assert!(preview.engine.requested.is_none());
    settle(&mut preview);
    let shown = preview.engine.auxiliary_shown().unwrap();
    assert_eq!(shown.kept.checked_at(), Some(loaded_at));
    assert!(
        shown
            .buffer
            .payload()
            .resource_data()
            .text()
            .unwrap()
            .contains("original")
    );
    preview.select(target("away"), 80, 20);
    settle(&mut preview);
    *clock.lock().unwrap() += Duration::from_nanos(1);
    let gate = preview.engine.gate_requests_for_test();
    preview.select(first.clone(), 80, 20);
    assert!(
        preview.engine.validation.is_some(),
        "reuse did not extend the window"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gate.1.load(std::sync::atomic::Ordering::Acquire) {
        preview.poll();
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!preview.ready_for(&first));
    gate.0.store(true, std::sync::atomic::Ordering::Release);
    settle(&mut preview);
    let resource = preview
        .engine
        .auxiliary_shown()
        .unwrap()
        .buffer
        .payload()
        .resource_data();
    assert!(resource.text().unwrap().contains("changed body"));
    assert!(
        preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .kept
            .checked_at()
            .unwrap()
            > loaded_at
    );
}

#[test]
fn cancelled_validation_cannot_publish_old_selection() {
    use std::sync::atomic::Ordering;
    let scratch = crate::test_fixtures::FixtureDir::new(&[("a.org", b"* A\noriginal\n")]);
    let mut first = target("file");
    first.key = (scratch.path().join("a.org"), None);
    first.text = None;
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let clock = preview.engine.inject_clock();
    preview.select(first.clone(), 80, 20);
    settle(&mut preview);
    preview.select(target("away"), 80, 20);
    settle(&mut preview);
    let gate = preview.gate_validation_for_test();
    *clock.lock().unwrap() += Duration::from_secs(6);
    preview.select(first.clone(), 80, 20);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gate.1.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!preview.ready_for(&first));
    let next = target("next");
    preview.select(next.clone(), 80, 20);
    gate.0.store(true, Ordering::Release);
    settle(&mut preview);
    assert!(preview.ready_for(&next));
    assert!(!preview.ready_for(&first));
}

fn buried_fixture(target: &Target) -> OwnedBuffer {
    let request = Request {
        registry: Arc::new(crate::tui::keymap::registry::Registry::default()),
        target: target.clone(),
        width: 80,
        height: 20,
        picker: PickerRows {
            rows: 0,
            contents_only: false,
            current_line: true,
        },
    };
    load_request(
        &crate::worker::WorkerPermit::for_test(),
        request,
        &PreviewClock::default(),
    )
    .unwrap()
    .buffer
}

#[test]
fn buried_generated_preview_keeps_its_session_provider() {
    let mut generated = target("generated");
    generated.key = (crate::mode::LOG_PATH.into(), None);
    let mut nav = pointer_host();
    let buffer = buried_fixture(&generated);
    assert!(buffer.payload().is_memory_only());
    let original = buffer.payload().resource_data();
    nav.buffers.bury(generated.key.clone(), buffer);
    generated.text = None;
    let mut preview = Preview::new(PreviewOptions::BUFFERS, nav.key());
    preview.select(generated, &mut nav);
    preview.settle(&mut nav);
    assert!(Arc::ptr_eq(&original, &displayed_resource(&nav).unwrap()));
}

#[test]
fn changed_buried_preview_reloads_from_disk() {
    let scratch = crate::test_fixtures::FixtureDir::new(&[("a.org", b"* A\noriginal\n")]);
    let mut first = target("file");
    first.key = (scratch.path().join("a.org"), None);
    first.text = None;
    let mut nav = pointer_host();
    let buffer = buried_fixture(&first);
    nav.buffers.bury(first.key.clone(), buffer);
    let mut preview = Preview::new(PreviewOptions::BUFFERS, nav.key());
    let clock = preview.inject_clock();
    preview.select(first.clone(), &mut nav);
    assert!(
        preview.validation.is_some(),
        "unknown-age buried content validates first"
    );
    preview.settle(&mut nav);
    let validated_at = preview.shown.as_ref().unwrap().kept.checked_at().unwrap();
    let original = displayed_resource(&nav).unwrap();
    preview.select(target("away"), &mut nav);
    preview.settle(&mut nav);
    *clock.lock().unwrap() = validated_at + RETAINED_PREVIEW_AGE;
    let validation_gate = new_test_gate();
    preview.test_validation_gate = Some(validation_gate.clone());
    preview.select(first.clone(), &mut nav);
    assert!(
        preview.validation.is_none(),
        "a returned provider keeps its validation age"
    );
    assert!(preview.requested.is_none());
    preview.settle(&mut nav);
    assert_eq!(
        preview.shown.as_ref().unwrap().kept.checked_at(),
        Some(validated_at)
    );
    assert!(!validation_gate.1.load(std::sync::atomic::Ordering::Acquire));
    validation_gate
        .0
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(Arc::ptr_eq(&original, &displayed_resource(&nav).unwrap()));
    preview.select(target("away"), &mut nav);
    preview.settle(&mut nav);
    std::fs::write(&first.key.0, "* A\nchanged body\n").unwrap();
    *clock.lock().unwrap() += Duration::from_nanos(1);
    let gate = preview.gate_requests_for_test();
    preview.select(first, &mut nav);
    assert!(
        preview.validation.is_some(),
        "a round trip must not renew the age"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gate.1.load(std::sync::atomic::Ordering::Acquire) {
        preview.poll(&mut nav);
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    gate.0.store(true, std::sync::atomic::Ordering::Release);
    preview.settle(&mut nav);
    assert!(
        displayed_resource(&nav)
            .unwrap()
            .text()
            .unwrap()
            .contains("changed body")
    );
}

#[test]
fn changing_selection_retains_the_displayed_provider_and_reuses_its_load() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let first = target("retained-first");
    let second = target("retained-second");
    preview.select(first.clone(), 80, 20);
    settle(&mut preview);
    preview.select(second.clone(), 80, 20);
    assert!(
        preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .target
            .same(&first)
    );
    assert!(preview.frame_layout().is_some());
    assert!(!preview.ready_for(&first));
    assert!(!preview.ready_for(&second));
    assert!(preview.accept(80, 20).is_none());
    settle(&mut preview);
    assert_eq!(preview.engine.kept.len(), 1);
    preview.select(first.clone(), 80, 20);
    assert!(preview.engine.requested.is_none());
    assert!(!preview.engine.worker.as_ref().unwrap().pending());
    settle(&mut preview);
    assert!(preview.ready_for(&first));
    assert_eq!(preview.engine.kept.len(), 1);
}

#[test]
fn resizing_refits_the_same_provider_without_reloading() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let selected = target("retained-resize");
    preview.select(selected.clone(), 80, 20);
    settle(&mut preview);
    let address = |preview: &AuxiliaryPreview| match preview
        .engine
        .auxiliary_shown()
        .unwrap()
        .buffer
        .payload()
    {
        super::super::navigation::Buffer::Document(document) => (&raw const **document) as usize,
        super::super::navigation::Buffer::Source(source) => (&raw const **source) as usize,
    };
    let before = address(&preview);
    preview.resize(32, 10);
    assert!(preview.holding_frame());
    assert!(!preview.ready_for(&selected));
    assert!(preview.accept(32, 10).is_none());
    assert!(preview.engine.requested.is_none());
    assert!(!preview.engine.worker.as_ref().unwrap().pending());
    settle(&mut preview);
    assert!(!preview.holding_frame());
    assert_eq!(address(&preview), before);
    assert!(preview.ready_for(&selected));
    assert_eq!(fitted(&mut preview), (32, 11));
}

#[test]
fn first_selected_candidate_holds_an_empty_pane_until_it_is_complete() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    assert!(!preview.holding_frame());
    let selected = target("first-complete-candidate");
    preview.select(selected.clone(), 54, 14);
    assert!(preview.holding_frame());
    assert!(preview.engine.auxiliary_shown().is_none());
    preview.engine.worker.as_ref().unwrap().wait_finished();
    assert!(preview.holding_frame());
    assert!(preview.poll());
    assert!(!preview.holding_frame());
    assert!(preview.ready_for(&selected));
    preview.clear();
    assert!(!preview.holding_frame());
}

#[test]
fn asynchronous_readiness_releases_loads_and_retains_visible_refit_holds() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    assert_eq!(preview.readiness(), PreviewReadiness::Synchronous);
    preview.set_readiness(PreviewReadiness::Asynchronous);
    let first = target("asynchronous-first");
    preview.select(first.clone(), 54, 14);
    // The host publishes an empty pane and its interaction is not held.
    assert!(preview.waiting());
    assert!(!preview.holding_frame());
    assert!(!preview.interaction_waiting());
    assert!(preview.engine.auxiliary_shown().is_none());
    settle(&mut preview);
    assert!(preview.ready_for(&first));
    // Replacement keeps the complete previous provider without a hold.
    let second = target("asynchronous-second");
    preview.select(second.clone(), 54, 14);
    assert!(!preview.holding_frame());
    assert!(!preview.interaction_waiting());
    assert!(preview.displayed_target().unwrap().same(&first));
    settle(&mut preview);
    assert!(preview.ready_for(&second));
    // A refit of the shown provider still holds the last complete frame.
    preview.resize(40, 12);
    assert!(preview.holding_frame());
    assert!(!preview.interaction_waiting());
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!preview.interaction_waiting());
            assert!(preview.holding_frame());
        }
    });
    assert_eq!(allocations, 0);
    settle(&mut preview);
    assert!(!preview.holding_frame());
}

#[test]
fn asynchronous_clear_releases_the_next_candidate_without_a_provider() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.set_readiness(PreviewReadiness::Asynchronous);
    let first = target("asynchronous-clear-first");
    preview.select(first.clone(), 54, 14);
    assert!(
        !preview.holding_frame(),
        "the host's first pane may be empty"
    );
    let started = preview
        .load_started
        .expect("a pending load starts its grace");
    assert!(preview.in_asynchronous_poll_grace(started));
    assert!(!preview.in_asynchronous_poll_grace(started + ASYNCHRONOUS_POLL_GRACE));
    settle(&mut preview);
    assert!(preview.ready_for(&first));
    assert!(preview.load_started.is_none());
    assert!(!preview.in_asynchronous_poll_grace(started));
    // An error or retry clears the pane; reselecting stays asynchronous
    // even though an earlier provider had completed.
    preview.clear();
    let second = target("asynchronous-clear-second");
    preview.select(second.clone(), 54, 14);
    assert!(!preview.holding_frame());
    assert!(!preview.interaction_waiting());
    settle(&mut preview);
    assert!(!preview.holding_frame());
    assert!(preview.ready_for(&second));
    // A synchronous preview never starts the asynchronous grace.
    let mut synchronous = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    synchronous.select(target("synchronous-no-grace"), 54, 14);
    assert!(synchronous.load_started.is_none());
    assert!(synchronous.holding_frame());
    settle(&mut synchronous);
}

#[test]
fn a_completed_non_waking_load_is_adopted_without_another_frame_interval() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.set_frame_interval(Duration::from_secs(10));
    let first = target("paced-first");
    let second = target("paced-second");
    preview.select(first, 40, 20);
    settle(&mut preview);
    preview.select(second.clone(), 40, 20);
    preview.engine.worker.as_ref().unwrap().wait_finished();
    assert!(preview.poll());
    assert!(preview.engine.pending.is_none());
    // A frame owner can draw this loaded candidate immediately after its
    // own wait, even though the lent interval has not elapsed since first.
    assert!(preview.ready_for(&second));
}

#[test]
#[ignore = "pinned per-thread instruction comparison; run retained native tests"]
fn c905_preview_idle_pass_profile() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.select(target("idle-preview"), 170, 48);
    settle(&mut preview);
    profile_idle_pass("auxiliary", || {
        for _ in 0..3 {
            std::hint::black_box(preview.poll());
        }
    });
}

#[test]
fn settled_auxiliary_skips_readiness_work_until_resize() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let selected = target("settled-proof");
    preview.select(selected.clone(), 100, 30);
    settle(&mut preview);
    preview.poll();
    let before = preview.engine.auxiliary_shown().unwrap().readiness_entries;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!preview.poll());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        preview.engine.auxiliary_shown().unwrap().readiness_entries,
        before
    );
    preview.resize(54, 30);
    settle(&mut preview);
    assert!(preview.ready_for(&selected));
    assert!(preview.engine.auxiliary_shown().unwrap().readiness_entries > before);
}

#[test]
fn auxiliary_warm_idle_poll_does_not_allocate() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.select(target("allocation-preview"), 80, 20);
    settle(&mut preview);
    for _ in 0..8 {
        preview.poll();
    }
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(!preview.poll());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn staged_document_rows_prevent_publication_even_after_the_style_bound() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.select(target("pending-document-geometry"), 80, 20);
    settle(&mut preview);
    let Placement::Auxiliary { shown, .. } = &mut preview.engine.placement else {
        unreachable!();
    };
    let mut pending = shown.take().unwrap();
    let super::super::navigation::Buffer::Document(document) = pending.buffer.payload_mut() else {
        panic!("document fixture");
    };
    document.app.record_resize(32, 10);
    let (_sender, receiver) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    document.stage_rx = Some(receiver.into());
    pending.since = Instant::now() - STYLE_HOLD_LIMIT - Duration::from_secs(1);
    assert!(pending.buffer.geometry_pending());
    assert!(!pending.buffer.view_mut().geometry_pending());
    let (ready, _) = ready_candidate(
        &mut pending,
        (32, 10),
        preview.engine.picker(),
        Duration::ZERO,
    );
    assert!(!ready, "the old document rows must not be published");
    assert!(pending.buffer.geometry_pending());
}

#[test]
fn source_resize_waits_for_expanded_syntax_before_readiness() {
    // Syntect previews colour exact visible rows; a tree-sitter mode's
    // preview colours whole chunks, so the larger viewport is ready.
    let text: String = (0..400).map(|i| format!("def item{i}(): pass\n")).collect();
    let file = crate::test_fixtures::FixtureDir::new(&[("source.py", text.as_bytes())]);
    let selected = Target {
        key: (file.path().join("source.py"), None),
        landing: Landing::Start,
        text: None,
        preparation: None,
        search: None,
    };
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let clock = preview.engine.inject_clock();
    preview.select(selected.clone(), 80, 10);
    settle(&mut preview);
    preview.resize(100, 35);
    let super::super::navigation::Buffer::Source(view) =
        preview.engine.auxiliary_shown().unwrap().buffer.payload()
    else {
        panic!("source fixture");
    };
    assert!(!view.first_viewport_ready());
    assert!(preview.holding_frame());
    assert!(!preview.ready_for(&selected));
    assert!(preview.accept(100, 35).is_none());
    settle(&mut preview);
    let super::super::navigation::Buffer::Source(view) =
        preview.engine.auxiliary_shown().unwrap().buffer.payload()
    else {
        panic!("source fixture");
    };
    assert!(view.first_viewport_ready());
    assert!(preview.ready_for(&selected));
    assert!(!preview.holding_frame());

    let away = target("source-resize-away");
    preview.select(away.clone(), 100, 35);
    settle(&mut preview);
    preview.resize(100, 70);
    settle(&mut preview);
    let retained = preview
        .engine
        .kept
        .iter_mut()
        .find(|old| old.payload().target().same(&selected))
        .unwrap();
    let RetainedPreview::Prepared(candidate, _) = &mut **retained.payload_mut() else {
        panic!("retained source candidate");
    };
    candidate.since = candidate.clock.now() - STYLE_HOLD_LIMIT - Duration::from_millis(100);
    assert!(
        candidate
            .clock
            .now()
            .saturating_duration_since(candidate.since)
            > STYLE_HOLD_LIMIT
    );
    let super::super::navigation::Buffer::Source(view) = candidate.buffer.payload_mut() else {
        panic!("source fixture");
    };
    let syntax_gate = view.gate_syntax_publication_for_test();
    view.suspend_highlighting();
    view.resume_highlighting();
    preview.select(selected.clone(), 100, 70);
    assert!(preview.engine.validation.is_none());
    assert!(preview.engine.requested.is_none());
    preview.poll();
    assert!(preview.displayed_target().unwrap().same(&away));
    assert!(!preview.ready_for(&selected));
    let renewed = preview.engine.pending.as_ref().unwrap().since;
    assert_eq!(renewed, *clock.lock().unwrap());
    *clock.lock().unwrap() += Duration::from_millis(100);
    for _ in 0..3 {
        preview.poll();
        assert_eq!(
            preview.engine.pending.as_ref().unwrap().since,
            renewed,
            "the changed readiness key starts one hold, not one per poll"
        );
        assert!(!preview.ready_for(&selected));
        assert!(preview.displayed_target().unwrap().same(&away));
    }
    drop(syntax_gate);
    settle(&mut preview);
    let super::super::navigation::Buffer::Source(view) =
        preview.engine.auxiliary_shown().unwrap().buffer.payload()
    else {
        panic!("source fixture");
    };
    assert!(view.first_viewport_ready());
    assert!(preview.ready_for(&selected));
    assert!(!preview.holding_frame());
}

struct PreparedFixture {
    identity: PreparationIdentity,
    loads: Arc<std::sync::atomic::AtomicUsize>,
}
impl TargetPreparation for PreparedFixture {
    fn identity(&self) -> PreparationIdentity {
        self.identity
    }
    fn prepare(
        &self,
        permit: &crate::worker::WorkerPermit,
        request: &Request,
    ) -> Result<super::super::navigation::Buffer, String> {
        self.loads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        load_without_preparation(permit, request)
    }
}

#[test]
fn prepared_target_cache_requires_matching_producer_revision_and_options() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let loads = Arc::new(AtomicUsize::new(0));
    let identity = PreparationIdentity {
        producer: crate::command_name::Name::core("preview-fixture"),
        revision: 1,
        options: 0,
    };
    let make = |identity| {
        let mut target = target("prepared-identity");
        target.preparation = Some(Arc::new(PreparedFixture {
            identity,
            loads: loads.clone(),
        }));
        target
    };
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    let first = make(identity);
    preview.select(first.clone(), 80, 20);
    settle(&mut preview);
    assert_eq!(loads.load(Ordering::Relaxed), 1);
    preview.select(target("other-cache-entry"), 80, 20);
    settle(&mut preview);
    preview.select(make(identity), 80, 20);
    settle(&mut preview);
    assert_eq!(
        loads.load(Ordering::Relaxed),
        1,
        "the equivalent immutable request reuses its provider"
    );
    for changed in [
        PreparationIdentity {
            revision: 2,
            ..identity
        },
        PreparationIdentity {
            options: 1,
            ..identity
        },
        PreparationIdentity {
            producer: crate::command_name::Name::core("other-fixture"),
            ..identity
        },
    ] {
        let selected = make(changed);
        preview.select(selected.clone(), 80, 20);
        assert!(!preview.ready_for(&selected));
        assert!(preview.accept(80, 20).is_none());
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
    }
    assert_eq!(loads.load(Ordering::Relaxed), 4);
}

#[test]
fn ordinary_same_buffer_cache_identity_keeps_different_mark_landings() {
    let first = target("ordinary-mark-cache");
    let mut second = first.clone();
    second.landing = Landing::Mark(FileMark::source(
        &first.key.0,
        None,
        Mark::source(None, 2, 1, 0),
    ));
    assert!(first.same_buffer(&second));
    assert!(!first.same(&second));
}

#[test]
fn source_hint_validates_generation_and_utf8_before_making_a_mark() {
    let scratch = crate::test_fixtures::FixtureDir::new(&[("hint.rs", b"intro\n")]);
    let path = scratch.path().join("hint.rs");
    std::fs::write(&path, "intro\n界needle\n").unwrap();
    let permit = crate::worker::WorkerPermit::for_test();
    let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
    let hint = SourceHint {
        stamp: resource.file_stamp.clone().unwrap(),
        byte: 9,
    };
    let mark = hint.resolve(&path, &resource).unwrap();
    let source = mark.source_mark();
    assert_eq!((source.source_line, source.source_column), (2, 2));
    assert!(
        source
            .exact
            .as_ref()
            .unwrap()
            .literal()
            .unwrap()
            .belongs_to(&resource)
    );
    let invalid = SourceHint {
        byte: 7,
        ..hint.clone()
    };
    assert!(invalid.resolve(&path, &resource).is_err());
    std::fs::write(&path, "changed text\n").unwrap();
    let changed = crate::loading::read_file_snapshot(&path, &permit).unwrap();
    assert!(
        hint.resolve(&path, &changed)
            .unwrap_err()
            .contains("changed")
    );
    let first = Target {
        key: (path.clone(), None),
        landing: Landing::Source(hint),
        text: None,
        preparation: None,
        search: None,
    };
    let mut other = first.clone();
    other.landing = Landing::Source(invalid);
    assert!(first.same_buffer(&other));
    assert!(!first.same(&other));
    assert_ne!(first.landing, other.landing);
    other.landing = Landing::Start;
    assert!(!first.same_buffer(&other));
    let later = SourceHint {
        stamp: changed.file_stamp.clone().unwrap(),
        byte: 0,
    };
    other.landing = Landing::Source(later);
    assert!(!first.same_buffer(&other));
}
fn source_target(
    path: &std::path::Path,
    resource: &Arc<crate::resource::ResourceData>,
    byte: usize,
) -> Target {
    Target {
        key: (path.to_owned(), None),
        landing: Landing::Source(SourceHint {
            stamp: resource.file_stamp.clone().unwrap(),
            byte,
        }),
        text: None,
        preparation: None,
        search: None,
    }
}

#[test]
fn cached_occurrences_reuse_resource_and_preparation_then_land_exactly() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let scratch = crate::test_fixtures::FixtureDir::new(&[
        ("cached.org", b"* Heading\nalpha first\nsecond beta\n"),
        ("cached.rs", b"// Heading\n// alpha first\n// second beta\n"),
    ]);
    let permit = crate::worker::WorkerPermit::for_test();
    for name in ["cached.org", "cached.rs"] {
        let path = scratch.path().join(name);
        let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
        let loads = Arc::new(AtomicUsize::new(0));
        let mut first = source_target(
            &path,
            &resource,
            resource.text().unwrap().find("first").unwrap(),
        );
        first.preparation = Some(Arc::new(PreparedFixture {
            identity: PreparationIdentity {
                producer: crate::command_name::Name::core("source-preview-fixture"),
                revision: 1,
                options: 0,
            },
            loads: loads.clone(),
        }));
        let mut later = first.clone();
        let byte = resource.text().unwrap().find("beta").unwrap();
        later.landing = Landing::Source(SourceHint {
            stamp: resource.file_stamp.clone().unwrap(),
            byte,
        });
        let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
        preview.select(first.clone(), 80, 20);
        settle(&mut preview);
        let original = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .payload()
            .resource_data();
        preview.select(target("other-cached-file"), 80, 20);
        settle(&mut preview);
        preview.select(later.clone(), 80, 20);
        assert!(preview.engine.requested.is_none());
        assert!(!preview.engine.worker.as_ref().unwrap().pending());
        settle(&mut preview);
        assert_eq!(
            loads.load(Ordering::Relaxed),
            1,
            "{name} preparation is retained"
        );
        assert!(!preview.ready_for(&first));
        assert!(preview.ready_for(&later));
        let shown = preview.engine.auxiliary_shown().unwrap();
        assert!(Arc::ptr_eq(
            &original,
            &shown.buffer.payload().resource_data()
        ));
        let mark = shown.buffer.view().preview_location(&later.key);
        let point = mark.source_mark();
        assert_eq!(
            (point.source_line, point.source_column),
            resource.line_column(byte).unwrap()
        );
        assert_eq!(
            point.exact.as_ref().unwrap().literal().unwrap().byte(),
            byte
        );
    }
}

#[test]
fn shown_window_occurrences_reuse_snapshot_and_keep_exact_selection() {
    let scratch = crate::test_fixtures::FixtureDir::new(&[
        ("window.org", b"* Heading\nalpha first\nsecond beta\n"),
        ("window.rs", b"// Heading\n// alpha first\n// second beta\n"),
    ]);
    let permit = crate::worker::WorkerPermit::for_test();
    for name in ["window.org", "window.rs"] {
        let path = scratch.path().join(name);
        let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
        let first = source_target(
            &path,
            &resource,
            resource.text().unwrap().find("first").unwrap(),
        );
        let byte = resource.text().unwrap().find("beta").unwrap();
        let later = source_target(&path, &resource, byte);
        let mut nav = pointer_host();
        let mut preview = Preview::new(PreviewOptions::FIND_FILE, nav.key());
        preview.select(first.clone(), &mut nav);
        preview.settle(&mut nav);
        let buffer = nav
            .displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer;
        let original = nav.store.resource_data(buffer).unwrap();
        preview.select(later.clone(), &mut nav);
        assert!(preview.requested.is_none());
        assert!(!preview.worker.as_ref().unwrap().pending());
        assert!(preview.shown.as_ref().unwrap().target.same(&later));
        assert!(!preview.is_selected(&first));
        assert!(preview.is_selected(&later));
        assert!(Arc::ptr_eq(
            &original,
            &nav.store.resource_data(buffer).unwrap()
        ));
        let mark = nav.window_mut().preview_location(&later.key);
        let point = mark.source_mark();
        assert_eq!(
            (point.source_line, point.source_column),
            resource.line_column(byte).unwrap()
        );
        assert_eq!(
            point.exact.as_ref().unwrap().literal().unwrap().byte(),
            byte
        );
    }
}

#[test]
fn retained_invalid_occurrence_fails_and_changed_stamp_reloads() {
    let scratch = crate::test_fixtures::FixtureDir::new(&[(
        "invalid.org",
        "* Heading\n界first\n".as_bytes(),
    )]);
    let path = scratch.path().join("invalid.org");
    let permit = crate::worker::WorkerPermit::for_test();
    let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
    let first = source_target(
        &path,
        &resource,
        resource.text().unwrap().find("first").unwrap(),
    );
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.select(first.clone(), 80, 20);
    settle(&mut preview);
    let original = preview
        .engine
        .auxiliary_shown()
        .unwrap()
        .buffer
        .payload()
        .resource_data();
    let before = preview
        .engine
        .auxiliary_shown()
        .unwrap()
        .buffer
        .view()
        .preview_location(&first.key);
    let invalid = source_target(
        &path,
        &resource,
        resource.text().unwrap().find('界').unwrap() + 1,
    );
    preview.select(invalid.clone(), 80, 20);
    assert!(preview.error().unwrap().contains("outside the loaded text"));
    assert!(!preview.ready_for(&invalid));
    assert!(preview.accept(80, 20).is_none());
    assert!(preview.engine.requested.is_none());
    assert!(
        preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .target
            .same(&first)
    );
    assert_eq!(
        preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .view()
            .preview_location(&first.key),
        before
    );
    preview.select(target("invalid-cache-away"), 80, 20);
    settle(&mut preview);
    preview.select(invalid.clone(), 80, 20);
    let deadline = Instant::now() + Duration::from_secs(10);
    while preview.waiting() {
        preview.poll();
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(preview.error().unwrap().contains("outside the loaded text"));
    assert!(preview.accept(80, 20).is_none());
    preview.select(first.clone(), 80, 20);
    settle(&mut preview);
    std::fs::write(&path, "* Changed\nnew beta target\n").unwrap();
    let changed = crate::loading::read_file_snapshot(&path, &permit).unwrap();
    let byte = changed.text().unwrap().find("beta").unwrap();
    let later = source_target(&path, &changed, byte);
    preview.select(later.clone(), 80, 20);
    assert!(preview.engine.requested.is_some());
    settle(&mut preview);
    let shown = preview.engine.auxiliary_shown().unwrap();
    assert!(!Arc::ptr_eq(
        &original,
        &shown.buffer.payload().resource_data()
    ));
    assert!(preview.ready_for(&later));
    let mark = shown.buffer.view().preview_location(&later.key);
    assert_eq!(
        mark.source_mark()
            .exact
            .as_ref()
            .unwrap()
            .literal()
            .unwrap()
            .byte(),
        byte
    );
    // A stamped target cannot fall back to an unrelated snapshot's coordinates.
    std::fs::write(&path, "* Changed again\nthird body\n").unwrap();
    let stale = crate::loading::read_file_snapshot(&path, &permit).unwrap();
    let stale_target = source_target(&path, &stale, 0);
    std::fs::write(&path, "* Changed once more\nfourth body\n").unwrap();
    preview.select(stale_target, 80, 20);
    let deadline = Instant::now() + Duration::from_secs(10);
    while preview.waiting() {
        preview.poll();
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(preview.error().unwrap().contains("changed since search"));
    assert!(!preview.ready_for(&later));
}

#[test]
fn location_preview_spans_cover_only_the_listed_names() {
    let permit = crate::worker::WorkerPermit::for_test();
    // Columns count characters, so the wide prefix moves the bytes.
    let resource = crate::resource::ResourceData::new(
        "é item(item_x);\nitem\nother\n".as_bytes().to_vec(),
        None,
    );
    let spans = |at: &[(usize, usize)], selected| {
        super::super::search_ui::SourceHighlights::locations(
            resource.clone(),
            "item",
            at,
            selected,
            &permit,
        )
        .unwrap()
        .spans
    };
    // `item_x` holds the name but is not listed; a location whose text
    // is no longer the name, or past the text, is left out.
    assert_eq!(
        spans(&[(2, 1), (1, 3), (3, 1), (9, 1), (1, 40)], Some((2, 1))),
        vec![(3, 7, false), (17, 21, true)]
    );
    // A location listed twice stays one span, current if either is.
    assert_eq!(spans(&[(1, 3), (1, 3)], Some((1, 3))), vec![(3, 7, true)]);
}

#[test]
fn content_preview_spans_obey_scope_smartcase_negation_and_current_row() {
    use crate::search_pattern::syntax::{MatchScope, Query};
    let permit = crate::worker::WorkerPermit::for_test();
    let resource = crate::resource::ResourceData::new(
        b"Foo bar\nfoo bar\nFoo bad bar\nFoo\nbar\n".to_vec(),
        None,
    );
    let query = Query::parse("Foo bar !bad");
    let line = super::super::search_ui::SourceHighlights::prepare(
        resource.clone(),
        &query,
        MatchScope::Line,
        Some(0),
        &permit,
    )
    .unwrap();
    assert_eq!(line.spans, vec![(0, 3, true), (4, 7, true)]);
    let file = super::super::search_ui::SourceHighlights::prepare(
        resource.clone(),
        &query,
        MatchScope::File,
        Some(0),
        &permit,
    )
    .unwrap();
    assert!(
        file.spans.is_empty(),
        "file-wide negation excludes the whole candidate"
    );
    let separate = crate::resource::ResourceData::new(b"Foo\nbar\n".to_vec(), None);
    let query = Query::parse("Foo bar");
    assert!(
        super::super::search_ui::SourceHighlights::prepare(
            separate.clone(),
            &query,
            MatchScope::Line,
            None,
            &permit
        )
        .unwrap()
        .spans
        .is_empty()
    );
    assert_eq!(
        super::super::search_ui::SourceHighlights::prepare(
            separate,
            &query,
            MatchScope::File,
            None,
            &permit
        )
        .unwrap()
        .spans,
        vec![(0, 3, false), (4, 7, false)]
    );
}

#[test]
fn content_query_changes_target_identity_without_invalidating_buffer_cache() {
    use crate::search_pattern::syntax::{MatchScope, Query};
    let first = target("content-cache");
    let mut other = first.clone();
    other.search = Some(PreviewSearch::Query(Arc::new(PreviewSearchQuery {
        query: Query::parse("Preview"),
        scope: MatchScope::Line,
    })));
    assert!(!first.same(&other));
    assert!(first.same_buffer(&other));
}
#[test]
fn loaded_document_content_previews_paint_first_frame_and_reuse_provider_for_new_query() {
    use crate::search_pattern::syntax::{MatchScope, Query};
    let scratch = crate::test_fixtures::FixtureDir::new(&[
        (
            "hit.org",
            b"* Heading\nalpha needle omega\nsecond beta line\n",
        ),
        (
            "hit.md",
            b"# Heading\nalpha needle omega\nsecond beta line\n",
        ),
        (
            "hit.rs",
            b"// Heading\n// alpha needle omega\n// second beta line\n",
        ),
    ]);
    let permit = crate::worker::WorkerPermit::for_test();
    for name in ["hit.org", "hit.md", "hit.rs"] {
        let path = scratch.path().join(name);
        let resource = crate::loading::read_file_snapshot(&path, &permit).unwrap();
        let byte = resource.text().unwrap().find("needle").unwrap();
        let mut selected = Target {
            key: (path, None),
            landing: Landing::Source(SourceHint {
                stamp: resource.file_stamp.clone().unwrap(),
                byte,
            }),
            text: None,
            preparation: None,
            search: Some(PreviewSearch::Query(Arc::new(PreviewSearchQuery {
                query: Query::parse("needle"),
                scope: MatchScope::Line,
            }))),
        };
        let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
        preview.select(selected.clone(), 80, 20);
        settle(&mut preview);
        let original = preview
            .engine
            .auxiliary_shown()
            .unwrap()
            .buffer
            .payload()
            .resource_data();
        for (width, height) in [(80, 20), (36, 14)] {
            preview.resize(width, height);
            settle(&mut preview);
            let layout = preview.frame_layout().unwrap();
            let mut canvas = super::super::canvas::Canvas::new(width, height);
            preview.draw_in(&mut canvas, layout).unwrap();
            let mut found = false;
            for row in layout.rects.body.y..layout.rects.body.y + layout.rects.body.height {
                let text = canvas.row_text(row);
                if let Some(column) = text.find("needle") {
                    let column = text[..column].chars().count();
                    assert_eq!(
                        canvas.palette.rgb_of(canvas.row(row)[column].bg),
                        crate::faces::SEARCH_CURRENT_MATCH.bg,
                        "{name} width {width}"
                    );
                    found = true;
                }
            }
            assert!(found, "{name} must display the selected matching line");
            assert!(
                canvas.source_search.is_none(),
                "search effect is scoped to this preview draw"
            );
        }
        selected.search = Some(PreviewSearch::Query(Arc::new(PreviewSearchQuery {
            query: Query::parse("omega"),
            scope: MatchScope::Line,
        })));
        preview.select(selected.clone(), 36, 14);
        assert!(!preview.ready_for(&selected));
        settle(&mut preview);
        assert!(
            Arc::ptr_eq(
                &original,
                &preview
                    .engine
                    .auxiliary_shown()
                    .unwrap()
                    .buffer
                    .payload()
                    .resource_data()
            ),
            "query-only updates retain the loaded provider"
        );
        let layout = preview.frame_layout().unwrap();
        let mut updated = super::super::canvas::Canvas::new(36, 14);
        preview.draw_in(&mut updated, layout).unwrap();
        let mut checked_update = false;
        for row in layout.rects.body.y..layout.rects.body.y + layout.rects.body.height {
            let text = updated.row_text(row);
            if let (Some(needle), Some(omega)) = (text.find("needle"), text.find("omega")) {
                let old_bg = updated
                    .palette
                    .rgb_of(updated.row(row)[text[..needle].chars().count()].bg);
                assert_ne!(
                    old_bg,
                    crate::faces::SEARCH_CURRENT_MATCH.bg,
                    "old query face cleared"
                );
                assert_ne!(
                    old_bg,
                    crate::faces::SEARCH_MATCH.bg,
                    "old query face cleared"
                );
                assert_eq!(
                    updated
                        .palette
                        .rgb_of(updated.row(row)[text[..omega].chars().count()].bg),
                    crate::faces::SEARCH_CURRENT_MATCH.bg,
                    "new query painted on reused provider"
                );
                checked_update = true;
            }
        }
        assert!(checked_update);
        let previous = selected.clone();
        let new_byte = resource.text().unwrap().find("beta").unwrap();
        selected.landing = Landing::Source(SourceHint {
            stamp: resource.file_stamp.clone().unwrap(),
            byte: new_byte,
        });
        selected.search = Some(PreviewSearch::Query(Arc::new(PreviewSearchQuery {
            query: Query::parse("beta"),
            scope: MatchScope::Line,
        })));
        preview.select(selected.clone(), 36, 14);
        assert!(!preview.ready_for(&previous));
        assert!(!preview.ready_for(&selected));
        assert!(preview.holding_frame());
        assert!(preview.engine.requested.is_none());
        assert!(!preview.engine.worker.as_ref().unwrap().pending());
        assert!(Arc::ptr_eq(
            &original,
            &preview
                .engine
                .auxiliary_shown()
                .unwrap()
                .buffer
                .payload()
                .resource_data()
        ));
        settle(&mut preview);
        assert!(preview.ready_for(&selected));
        use super::super::buffer::StorePoint;
        let shown = preview.engine.auxiliary_shown().unwrap().buffer.payload();
        let place = match shown {
            super::super::navigation::Buffer::Document(document) => {
                document.app.point_place().unwrap()
            }
            super::super::navigation::Buffer::Source(view) => view.point_place().unwrap(),
        };
        assert_eq!(
            place.line, 3,
            "a changed first-hit source hint relocates point"
        );
        let layout = preview.frame_layout().unwrap();
        let mut canvas = super::super::canvas::Canvas::new(36, 14);
        preview.draw_in(&mut canvas, layout).unwrap();
        assert!(
            (layout.rects.body.y..layout.rects.body.y + layout.rects.body.height).any(|row| {
                let text = canvas.row_text(row);
                text.find("beta").is_some_and(|column| {
                    canvas
                        .palette
                        .rgb_of(canvas.row(row)[text[..column].chars().count()].bg)
                        == crate::faces::SEARCH_CURRENT_MATCH.bg
                })
            })
        );
    }
}
#[test]
fn displayed_query_preparation_failure_reports_once_without_reloading_provider() {
    let mut preview = AuxiliaryPreview::for_test(PreviewOptions::FIND_FILE);
    preview.select(target("query-failure"), 80, 20);
    settle(&mut preview);
    let Placement::Auxiliary {
        shown: Some(shown),
        ready,
        ..
    } = &mut preview.engine.placement
    else {
        panic!("shown auxiliary")
    };
    let (job, send) = crate::worker::WorkerJob::expired_for_test();
    send.send(Err("injected query failure".to_owned())).unwrap();
    shown.search_job = Some(job);
    *ready = false;
    assert!(preview.poll());
    assert_eq!(
        preview.error(),
        Some("Preview search failed: injected query failure")
    );
    assert!(preview.engine.auxiliary_ready());
    assert!(!preview.poll(), "failure is consumed once");
}

#[test]
fn generated_preview_rejects_changed_input_before_publication() {
    for (mode, present) in [
        (&crate::mode::LOG_MODE, false),
        (&crate::mode::HELP_MODE, false),
        (&crate::mode::INTERACTION_STATS_MODE, false),
        (&crate::mode::INTERACTION_STATS_MODE, true),
    ] {
        for from_generated in [false, true] {
            let mut fixture = crate::tui::preview::GeneratedFixture::new(mode, present);
            let path = if std::ptr::eq(mode, &crate::mode::LOG_MODE) {
                crate::mode::LOG_PATH
            } else if std::ptr::eq(mode, &crate::mode::HELP_MODE) {
                crate::mode::HELP_PATH
            } else {
                crate::mode::INTERACTION_STATS_PATH
            };
            let capture = |fixture: &crate::tui::preview::GeneratedFixture| Target {
                key: (path.into(), None),
                landing: Landing::Start,
                text: None,
                preparation: Some(Arc::new(Retired::new(
                    mode.generator().unwrap().request(&fixture.session()),
                ))),
                search: None,
            };
            let mut nav = pointer_host();
            if from_generated {
                nav.open_generated(std::path::Path::new(path), &fixture.session(), 80, 24);
                nav.finish_generated_for_test(80, 24);
            }
            let before = nav.app.source.to_string();
            let mut preview = Preview::new(PreviewOptions::FIND_FILE, nav.key());
            let gate = new_test_gate();
            preview.test_load_gate = Some(gate.clone());
            preview.select(capture(&fixture), &mut nav);
            crate::test_fixtures::poll_until(
                || {
                    gate.1
                        .load(std::sync::atomic::Ordering::Acquire)
                        .then_some(())
                },
                "preview formatter hold",
            );
            fixture.mutate();
            assert!(preview.generated_obsolete());
            gate.0.store(true, std::sync::atomic::Ordering::Release);
            crate::test_fixtures::poll_until(
                || {
                    preview.poll(&mut nav);
                    preview.requested.is_none().then_some(())
                },
                "obsolete preview collection",
            );
            assert_eq!(&*nav.app.source, before);
            assert!(preview.accept(&mut nav).is_none());
            let fresh = capture(&fixture);
            preview.select(fresh.clone(), &mut nav);
            crate::test_fixtures::poll_until(
                || {
                    preview.poll(&mut nav);
                    preview.shows(&fresh).then_some(())
                },
                "fresh preview publication",
            );
            assert_eq!(
                preview.shown.as_ref().unwrap().target.key.0,
                std::path::Path::new(path)
            );
            assert_eq!(nav.app.buffer.path(), std::path::Path::new(path));
            fixture.mutate();
            assert!(
                !preview.ready_for(&fresh.key),
                "a displayed old generation cannot satisfy Enter"
            );
            // Capturing fresh input must not make the old displayed candidate acceptable.
            preview.select(capture(&fixture), &mut nav);
            assert!(!preview.ready_for(&fresh.key));
            assert!(preview.accept(&mut nav).is_none());
            preview.restore(&mut nav);
            if from_generated {
                assert_eq!(&*nav.app.source, before);
                assert!(
                    nav.refresh_generated(&fixture.session()),
                    "cancelled preview cannot stamp the original as current"
                );
                nav.finish_generated_for_test(80, 24);
            }
        }
    }
}

/// Live generator authorities shared by open and preview ownership regressions.
pub(crate) struct GeneratedFixture {
    pub mode: &'static pere_core::mode::MajorMode,
    pub log: crate::tui::message_log::MessageLog,
    pub keymap: crate::tui::keymap::Keymap,
    pub statistics: Option<(u64, std::sync::Arc<Projection<'static>>)>,
    pub revision: crate::mode::Generation,
}
impl GeneratedFixture {
    pub fn new(mode: &'static pere_core::mode::MajorMode, present: bool) -> Self {
        let mut fixture = Self {
            mode,
            log: Default::default(),
            keymap: crate::tui::keymap::Keymap::document_defaults(crate::test_fixtures::catalog()),
            statistics: None,
            revision: Default::default(),
        };
        if std::ptr::eq(mode, &crate::mode::LOG_MODE) {
            for index in 0..crate::tui::message_log::LOG_LIMIT {
                fixture.log.push(format!("original entry {index}"));
            }
        }
        if present {
            fixture.statistics = Some((
                1,
                std::sync::Arc::new(Projection::plain(
                    "* Statistics\nOriginal frozen report\n".into(),
                )),
            ));
        }
        fixture
    }
    pub fn session(&self) -> crate::mode::SessionData<'_> {
        crate::mode::SessionData {
            keymap: &self.keymap,
            mode: &crate::document::mode::ORG_MODE,
            interaction_statistics: self
                .statistics
                .as_ref()
                .map(|(version, projection)| (*version, projection)),
            statistics_generation: Some(&self.revision),
            ..crate::mode::SessionData::with_log(&self.log)
        }
    }
    pub fn mutate(&mut self) {
        if std::ptr::eq(self.mode, &crate::mode::LOG_MODE) {
            self.log
                .push(format!("Latest immutable input {}", self.log.generation()));
        } else if std::ptr::eq(self.mode, &crate::mode::HELP_MODE) {
            let namespace = format!("fresh-input-{}", self.keymap.bindings_revision());
            let next = self
                .keymap
                .registration_source()
                .prepare_registration(&namespace, &[], Vec::new())
                .unwrap();
            self.keymap.publish_registration(next);
        } else {
            let version = self
                .statistics
                .as_ref()
                .map_or(1, |(version, _)| version + 1);
            self.statistics = Some((
                version,
                std::sync::Arc::new(Projection::plain(
                    "* Statistics\nLatest immutable input\n".into(),
                )),
            ));
            self.revision.advance();
        }
    }
}

#[test]
fn generated_capture_is_constant_cost_and_retains_immutable_input() {
    for (mode, present) in [
        (&crate::mode::LOG_MODE, false),
        (&crate::mode::HELP_MODE, false),
        (&crate::mode::INTERACTION_STATS_MODE, false),
        (&crate::mode::INTERACTION_STATS_MODE, true),
    ] {
        let mut fixture = GeneratedFixture::new(mode, present);
        let session = fixture.session();
        let (request, allocations) =
            crate::alloc_count::count_allocations(|| mode.generator().unwrap().request(&session));
        assert_eq!(
            allocations, 1,
            "one immutable formatter owner; capture cannot format"
        );
        let expected = request.prepare_for_test();
        assert!(request.current());
        fixture.mutate();
        assert!(
            !request.current(),
            "owner mutation invalidates admission independently of a later request"
        );
        let actual = request.prepare_for_test();
        assert_eq!(actual.projection.text, expected.projection.text);
        assert_eq!(
            actual.projection.literal_view().iter().collect::<Vec<_>>(),
            expected
                .projection
                .literal_view()
                .iter()
                .collect::<Vec<_>>()
        );
        assert_eq!(actual.projection.appearance, expected.projection.appearance);
        let fresh = mode.generator().unwrap().request(&fixture.session());
        assert!(fresh.current());
        assert_ne!(request.identity(), fresh.identity());
    }
}

#[test]
fn obsolete_loaded_and_prepared_generated_previews_retire_off_ui() {
    struct Probe {
        input: Retired<crate::mode::GeneratedRequest>,
        dropped: std::sync::mpsc::Sender<(std::thread::ThreadId, bool)>,
    }
    impl TargetPreparation for Probe {
        fn current(&self) -> bool {
            self.input.current()
        }
        fn identity(&self) -> PreparationIdentity {
            TargetPreparation::identity(&self.input)
        }
        fn prepare(
            &self,
            permit: &crate::worker::WorkerPermit,
            request: &Request,
        ) -> Result<super::super::navigation::Buffer, String> {
            TargetPreparation::prepare(&self.input, permit, request)
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            let _ = self.dropped.send((
                std::thread::current().id(),
                crate::worker::WorkerPermit::current().is_some(),
            ));
        }
    }
    for prepared in [false, true] {
        let mut fixture = GeneratedFixture::new(&crate::mode::LOG_MODE, false);
        let mut nav = pointer_host();
        let before = nav.app.source.to_string();
        let mut preview = Preview::new(PreviewOptions::BUFFERS, nav.key());
        let (send, received) = std::sync::mpsc::channel();
        let input = crate::mode::LOG_MODE
            .generator()
            .unwrap()
            .request(&fixture.session());
        let target = Target {
            key: (crate::mode::LOG_PATH.into(), None),
            landing: Landing::End,
            text: None,
            search: None,
            preparation: Some(Arc::new(Probe {
                input: Retired::new(input),
                dropped: send,
            })),
        };
        let request = Request {
            registry: nav.registry.clone(),
            target,
            width: 80,
            height: 20,
            picker: preview.picker(),
        };
        let mut loaded =
            crate::worker::WorkerJob::spawn("obsolete preview fixture", move |permit| {
                load_request(permit, request, &PreviewClock::default())
            })
            .wait_result()
            .unwrap();
        loaded.buffer = nav.admit_provider(loaded.buffer);
        let runtime = loaded.buffer.runtime().unwrap();
        if prepared {
            let mut pending = preview.pending_for(
                loaded.target,
                loaded.buffer,
                Kept::Loaded(Some(loaded.checked_at)),
            );
            crate::test_fixtures::poll_until(
                || {
                    ready_candidate(
                        &mut pending,
                        (80, 20),
                        preview.picker(),
                        preview.frame_interval,
                    )
                    .0
                    .then_some(())
                },
                "prepared obsolete fixture",
            );
            fixture.mutate();
            assert!(!preview.install(Some(&mut nav), pending));
        } else {
            let slot = std::sync::Mutex::new(Some(loaded));
            let mut worker =
                LatestWorker::spawn("obsolete loaded fixture", move |_, _: Request| {
                    Ok(slot.lock().unwrap().take().unwrap())
                });
            worker.request(Request {
                registry: nav.registry.clone(),
                target: self::target("unrelated"),
                width: 80,
                height: 20,
                picker: preview.picker(),
            });
            worker.wait_finished();
            preview.worker = Some(worker);
            fixture.mutate();
            preview.poll(&mut nav);
        }
        assert!(
            nav.store.availability(runtime).is_err(),
            "lease is revoked immediately on UI"
        );
        let (thread, worker_owned) = received.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(thread, std::thread::current().id());
        assert!(
            worker_owned,
            "the complete rejected payload is owned by the retirement drain"
        );
        assert_eq!(&*nav.app.source, before);
    }
}

#[test]
fn generated_settled_preview_updates_start_fresh_budgets() {
    let mut fixture = GeneratedFixture::new(&crate::mode::LOG_MODE, false);
    let generator = crate::mode::LOG_MODE.generator().unwrap();
    let mut nav = pointer_host();
    let mut preview = Preview::new(PreviewOptions::BUFFERS, nav.key());
    let mut target = self::target("settled-generated-preview");
    target.key = (crate::mode::LOG_PATH.into(), None);
    target.text = None;
    target.preparation = Some(Arc::new(Retired::new(
        generator.request(&fixture.session()),
    )));
    preview.select(target, &mut nav);
    preview.settle(&mut nav);
    for _ in 0..12 {
        fixture.mutate();
        preview.recapture_generated(&mut nav, &fixture.session());
        preview.settle(&mut nav);
        let expected = generator.request(&fixture.session()).prepare_for_test();
        assert_eq!(&*nav.app.source, expected.projection.text.as_ref());
        assert!(!preview.generated_obsolete());
    }
    preview.restore(&mut nav);
}

#[test]
fn same_buffer_mark_preview_cannot_publish_global_marks() {
    let (mut nav, drawer, _, _, _) = local_mark_fixture(100);
    let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
    preview.select(drawer, &mut nav);
    let mark = nav.window().command_mark().unwrap();
    nav.window_mut().push_mark(mark);
    assert!(nav.global_marks.snapshot().is_empty());
    preview.restore(&mut nav);
    nav.assert_live_mark_writers_bound();
    let origin = nav.window().command_mark().unwrap();
    nav.window_mut().push_mark(origin);
    assert_eq!(
        nav.global_marks.snapshot().len(),
        1,
        "the restored UI writer publishes"
    );
}

#[test]
fn retained_provider_preview_cannot_publish_global_marks() {
    let mut next = target("retained-writer");
    next.key = (crate::mode::LOG_PATH.into(), None);
    let mut nav = pointer_host();
    let buffer = buried_fixture(&next);
    nav.global_marks.bind_view(
        buffer.view(),
        &next.key.0,
        None,
        crate::tui::mark_ring::ReturnTarget::Resource,
    );
    nav.buffers.bury(next.key.clone(), buffer);
    next.text = None;
    let mut preview = Preview::new(PreviewOptions::BUFFERS, nav.key());
    preview.select(next, &mut nav);
    preview.settle(&mut nav);
    let mark = nav.window().command_mark().unwrap();
    nav.window_mut().push_mark(mark);
    assert!(nav.global_marks.snapshot().is_empty());
    preview.restore(&mut nav);
    nav.assert_live_mark_writers_bound();
    let origin = nav.window().command_mark().unwrap();
    nav.window_mut().push_mark(origin);
    assert_eq!(nav.global_marks.snapshot().len(), 1);
}

#[test]
fn cancelling_a_mark_preview_restores_only_publication_permission() {
    let (mut nav, drawer, _, _, _) = local_mark_fixture(54);
    let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
    preview.select(drawer, &mut nav);
    let mark = nav.window().command_mark().unwrap();
    nav.window_mut().push_mark(mark);
    let retained = nav.window().own_marks();
    preview.restore(&mut nav);
    nav.assert_live_mark_writers_bound();
    assert_eq!(
        nav.window().own_marks(),
        retained,
        "binding restore does not restore a mark snapshot"
    );
    let origin = nav.window().command_mark().unwrap();
    nav.window_mut().push_mark(origin);
    assert_eq!(nav.global_marks.snapshot().len(), 1);
}

#[test]
fn accepting_a_retained_preview_binds_only_at_real_installation() {
    let mut next = target("accepted-writer");
    next.key = (crate::mode::LOG_PATH.into(), None);
    let mut nav = pointer_host();
    let buffer = buried_fixture(&next);
    nav.buffers.bury(next.key.clone(), buffer);
    next.text = None;
    let key = next.key.clone();
    let mut preview = Preview::new(PreviewOptions::BUFFERS, nav.key());
    preview.select(next, &mut nav);
    preview.settle(&mut nav);
    let (accepted, buffer) = preview
        .accept(&mut nav)
        .expect("retained provider accepted");
    assert_eq!(accepted, key);
    assert!(
        nav.global_marks.snapshot().is_empty(),
        "preview acceptance publishes no mark"
    );
    assert!(nav.accept_picked(accepted, buffer));
    nav.assert_live_mark_writers_bound();
    let before = nav.window().own_marks().len();
    let mark = nav.window().command_mark().unwrap();
    nav.window_mut().push_mark(mark.clone());
    assert_eq!(nav.window().own_marks().len(), before + 1);
    let entries = nav.global_marks.snapshot();
    assert_eq!(entries.last().unwrap().path, key.0);
    nav.window_mut().push_mark(mark);
    assert_eq!(
        nav.global_marks.snapshot(),
        entries,
        "one entry for a run of pushes in the installed buffer"
    );
}
