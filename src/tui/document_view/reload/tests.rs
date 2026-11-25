use super::*;
use crate::document::literals::Literals;
use crate::position::Affinity;
use crate::position::Snapshot;
use crate::tui::{keymap::Command, mark_state};
use crate::worker::WorkerJob;

#[test]
fn c307_content_capture_rejects_same_byte_changed_affinity() {
    let mut app = App::new("* H\nselected body\n", Path::new("affinity.org"), 54, 30);
    app.start_search(1);
    app.search_mut().unwrap().query = "selected".into();
    app.select_search_match(false);
    app.wait_for_search_work();
    app.take_search();
    let position = app.source_point().unwrap();
    let byte = position.byte();
    let changed_affinity = match position.affinity() {
        Affinity::Before => Affinity::After,
        Affinity::After => Affinity::Before,
    };
    let state = State::capture(&mut app, false);
    assert!(state.still_current(&mut app, false, false));
    app.point = app
        .buffer
        .prepared_document()
        .position(byte, changed_affinity);
    assert!(!state.still_current(&mut app, false, false));
}

#[test]
fn c307_exact_saved_marks_rebase_by_occurrence_or_refuse_ambiguity() {
    use crate::document::origins::{Mapping, Origins, Run};
    use crate::document::prepared_text::Projection;
    let member = Arc::new(Snapshot {
        path: PathBuf::from("member.org"),
        resource: crate::resource::ResourceData::new("λ selected\n".as_bytes().to_vec(), None),
    });
    let make = |text: &str| {
        let rows = text
            .match_indices("λ selected\n")
            .map(|(start, row)| Run {
                prepared: start..start + row.len(),
                source: member.clone(),
                mapping: Mapping::Copied { start: 0 },
            })
            .collect();
        OutlineDocument::from_projection(
            &crate::document::mode::ORG_MODE,
            Projection {
                anchors: Default::default(),
                appearance: Vec::new(),
                actions: Default::default(),
                text: std::borrow::Cow::Borrowed(text),
                literals: Literals::default(),
                source_spans: Vec::new(),
                origins: Some(Origins::new(text, rows).unwrap()),
            },
        )
        .unwrap()
    };
    let old = make("* H\nλ selected\n");
    let mut previous = App::from_document(&old, Path::new("host.org"), 54, 30);
    previous.start_search(1);
    previous.search_mut().unwrap().query = "selected".into();
    previous.select_search_match(false);
    previous.wait_for_search_work();
    previous.take_search();
    let saved = previous.current_mark().unwrap();
    previous.buffer.marks().push(saved.clone());
    let state = State::capture(&mut previous, false);
    let permit = WorkerPermit::for_test();
    let new = make("* New\npreamble\nλ selected\n");
    let map = Map::new(&state, &new, &[], &permit).unwrap();
    let mapped = map.unique_mark(saved.clone(), &permit).unwrap().unwrap();
    let position = mapped.exact.unwrap();
    let position = position.prepared().unwrap();
    assert_eq!(
        new.resolve_position(position).unwrap().line_column(),
        (1, 11)
    );
    assert_eq!(
        position.byte(),
        new.find("selected").unwrap() + "selected".len()
    );
    let repeated = make("* H\nλ selected\n* Again\nλ selected\n");
    let map = Map::new(&state, &repeated, &[], &permit).unwrap();
    assert!(map.unique_mark(saved, &permit).unwrap().is_none());
}

fn mark_at(app: &mut App, byte: usize) -> Mark {
    app.point = app
        .buffer
        .prepared_document()
        .position(byte, Affinity::Before);
    app.current_mark().unwrap()
}

#[test]
fn saved_marks_rebase_by_unique_line_or_clamp_without_guessing() {
    let permit = WorkerPermit::for_test();
    let path = Path::new("saved.org");
    let old = "* A\nsame\nsame\nunique line\n";
    let mut app = App::new(old, path, 40, 12);
    let unique = mark_at(&mut app, old.find("unique").unwrap() + 3);
    let repeated = mark_at(&mut app, old.rfind("same").unwrap() + 2);
    let blank_heading = Mark {
        heading_offset: Some(0),
        line_in_heading: 1,
        ..repeated.clone()
    };
    // A unique insertion before the mark moves it by exactly that much.
    let inserted = format!("one\ntwo\n{old}");
    let target = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &inserted, path);
    let moved = rebase_saved_mark(unique.clone(), path, &target, &permit).unwrap();
    assert_eq!((moved.source_line, moved.source_column), (6, 4));
    assert_eq!(
        moved.exact.as_ref().unwrap().prepared().unwrap().byte(),
        inserted.find("unique").unwrap() + 3
    );
    assert_eq!(moved.heading_offset, None);
    // Repeated lines cannot anchor a changed file: the saved line is
    // clamped, with no byte, heading anchor or column kept.
    let changed = format!("{old}more\n");
    let target = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &changed, path);
    let lost = rebase_saved_mark(blank_heading, path, &target, &permit).unwrap();
    assert!(lost.exact.is_none() && lost.heading_offset.is_none());
    assert_eq!((lost.source_line, lost.source_column), (3, 1));
    let tiny = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "* A\n", path);
    let clamped = rebase_saved_mark(repeated.clone(), path, &tiny, &permit).unwrap();
    assert_eq!(clamped.source_line, 1);
    // An unchanged file keeps each byte even on repeated lines.
    let target = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, old, path);
    let same = rebase_saved_mark(repeated.clone(), path, &target, &permit).unwrap();
    assert_eq!(
        same.exact.as_ref().unwrap().prepared().unwrap().byte(),
        old.rfind("same").unwrap() + 2
    );
    assert_eq!(same.source_line, repeated.source_line);
    // The target's own positions are already exact.
    let current = rebase_saved_mark(same.clone(), path, &target, &permit).unwrap();
    assert_eq!(current, same);
}

/// Org text prepared from a member whose physical lines differ from the
/// prepared ones, as an include or a sanitized row would.
fn transformed(text: &str, member: &Arc<Snapshot>) -> OutlineDocument {
    use crate::document::origins::{Mapping, Origins, Run};
    use crate::document::prepared_text::Projection;
    let rows = text
        .match_indices("λ selected\n")
        .map(|(start, row)| Run {
            prepared: start..start + row.len(),
            source: member.clone(),
            mapping: Mapping::Copied { start: 0 },
        })
        .collect();
    OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: std::borrow::Cow::Borrowed(text),
            literals: Literals::default(),
            source_spans: Vec::new(),
            origins: Some(Origins::new(text, rows).unwrap()),
        },
    )
    .unwrap()
}

#[test]
fn a_mode_change_converts_positions_through_their_origins() {
    let permit = WorkerPermit::for_test();
    let member = Arc::new(Snapshot {
        path: PathBuf::from("member.org"),
        resource: crate::resource::ResourceData::new("λ selected\n".as_bytes().to_vec(), None),
    });
    let old = transformed("* H\nλ selected\n", &member);
    let mut app = App::from_document(&old, Path::new("member.org"), 54, 30);
    let byte = old.find("selected").unwrap();
    let prepared = mark_at(&mut app, byte);
    assert_eq!(
        prepared.source_line, 2,
        "prepared line, not the physical one"
    );
    // Prepared Org position to the raw source view: the physical byte.
    let saved = FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: PathBuf::from("member.org"),
        revision: None,
        mark: prepared,
    };
    let literal = saved.source_mark();
    assert_eq!((literal.source_line, literal.source_column), (1, 3));
    let exact = literal
        .exact
        .as_ref()
        .unwrap()
        .literal()
        .expect("copied bytes prove the byte");
    assert!(exact.belongs_to(&member.resource));
    assert_eq!(exact.byte(), "λ ".len());
    // And back: the literal byte finds its prepared byte in another
    // preparation of the same member, whatever its prepared lines.
    let target = transformed("* New\npreamble\nλ selected\n", &member);
    let back =
        rebase_saved_mark(literal.clone(), Path::new("member.org"), &target, &permit).unwrap();
    assert_eq!(back.source_line, 3);
    assert_eq!(
        back.exact.unwrap().prepared().unwrap().byte(),
        target.find("selected").unwrap()
    );
    // With no proof (no exact position) only the physical coordinates
    // remain: a literal-less saved mark stays as saved.
    let bare = Mark {
        exact: None,
        heading_offset: None,
        line_in_heading: 0,
        source_line: literal.source_line,
        source_column: literal.source_column,
        visual_row: 0,
        screen_offset: 0,
    };
    assert_eq!(
        rebase_saved_mark(bare.clone(), Path::new("member.org"), &target, &permit).unwrap(),
        bare
    );
}

#[test]
fn restored_isearch_line_faces_follow_mapped_interior_origin() {
    let permit = WorkerPermit::for_test();
    let path = Path::new("origin-reload.org");
    let old = format!(
        "* Heading\n- needle BEFORE\n- gap\n- needle ORIGIN {} needle\n- gap\n- needle AFTER\n",
        "padding ".repeat(7)
    );
    let inserted = format!("intro\n\n{old}");
    for width in [100, 54] {
        let mut previous = App::new(&old, path, width, 30);
        let row = previous.view.row_for_line(4).unwrap();
        previous.set_point_row(row);
        previous.set_prepared_point_from_row_byte(
            row,
            previous.view.plain_row(row).find("ORIGIN").unwrap(),
        );
        previous.start_search(1);
        previous.search_mut().unwrap().query = "needle".into();
        previous.refresh_search();
        previous.wait_for_search_work();
        previous.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        for (text, origin, expected) in [
            (
                &inserted,
                6,
                vec![(4, true), (6, false), (6, false), (8, false)],
            ),
            (&old, 4, vec![(2, true), (4, false), (4, false), (6, false)]),
        ] {
            let state = State::capture(&mut previous, false);
            let target = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, text, path);
            let mut restored = App::from_document(&target, path, width, 30);
            let map = Map::new(&state, &target, &[], &permit).unwrap();
            state
                .restore_with_map(&mut restored, &map, &permit, true)
                .unwrap();
            let mark = restored.search().unwrap().origin_mark.as_ref().unwrap();
            assert_eq!(mark.source_line, origin);
            assert!(mark.source_column > 1);
            let mut canvas = Canvas::new(width, 30);
            restored.draw(&mut canvas).unwrap();
            let rect = restored.frame_layout().panel.candidates;
            assert_eq!(
                crate::tui::search_ui::result_line_faces(&canvas, rect.y..rect.y + rect.height),
                expected
            );
            previous = restored;
        }
    }
}

#[test]
fn changed_content_retains_preview_intent_and_can_disable_it() {
    let permit = WorkerPermit::for_test();
    let path = Path::new("preview-reload.org");
    for width in [100, 54] {
        let old = "* Root\n[[file:old.org][Old target]]\n";
        let new = "* Root\n[[file:new.org][New target]]\n";
        let mut previous = App::new(old, path, width, 30);
        previous.set_point_row(previous.view.row_for_line(2).unwrap());
        previous.toggle_link_preview();
        previous.poll_link_preview(false, std::time::Duration::ZERO);
        let state = State::capture(&mut previous, false);
        let target = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, new, path);
        let mut refreshed = App::from_test_document(&target, path, width, 30);
        let map = Map::new(&state, &target, &[], &permit).unwrap();
        state
            .restore_with_map(&mut refreshed, &map, &permit, true)
            .unwrap();
        assert!(refreshed.link_preview.is_some());
        assert!(!refreshed.link_preview_waiting());
        assert_eq!(
            crate::tui::buffer::LineLinks::preview_link(&refreshed, true)
                .unwrap()
                .target,
            "file:new.org"
        );
        refreshed.poll_link_preview(false, std::time::Duration::ZERO);
        assert!(refreshed.frame_layout().link_preview.is_some());
        refreshed.toggle_link_preview();
        refreshed.reflow(width, 30);
        assert!(refreshed.link_preview.is_none());
        assert!(refreshed.frame_layout().link_preview.is_none());
    }
}

#[test]
fn preview_toggle_invalidates_pending_refresh_without_placement_change() {
    let mut app = App::new("* Root\n", Path::new("preview-toggle.org"), 100, 30);
    let off = State::capture(&mut app, false);
    app.toggle_link_preview();
    assert!(!off.still_current(&mut app, false, true));
    let on = State::capture(&mut app, false);
    app.toggle_link_preview();
    assert!(!on.still_current(&mut app, false, true));
}

#[test]
fn shared_refresh_keeps_peer_preview_modes_independent() {
    let permit = WorkerPermit::for_test();
    let path = Path::new("peer-preview-reload.org");
    let old = "* Root\n[[file:old.org][Target]]\n";
    let mut primary = App::new(old, path, 100, 30);
    let mut peer = primary.attached_view(54, 30, None);
    primary.toggle_link_preview();
    primary.poll_link_preview(false, std::time::Duration::ZERO);
    let state = State::capture(&mut primary, false);
    let peer_state = State::capture_window(&mut peer, false, &state);
    let target = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* Root\n[[file:new.org][Target]]\n",
        path,
    );
    let map = Map::new(&state, &target, &[&peer_state], &permit).unwrap();
    let mut refreshed = App::from_document(&target, path, 100, 30);
    state
        .restore_with_map(&mut refreshed, &map, &permit, true)
        .unwrap();
    let mut refreshed_peer = refreshed.attached_view(54, 30, None);
    peer_state
        .restore_with_map(&mut refreshed_peer, &map, &permit, false)
        .unwrap();
    assert!(refreshed.link_preview.is_some());
    assert!(refreshed_peer.link_preview.is_none());
    assert!(refreshed_peer.frame_layout().link_preview.is_none());
}

#[test]
fn replaced_document_and_virtual_packet_release_tree_reservation_after_hide() {
    let permit = WorkerPermit::for_test();
    for name in ["outline-reload.org", "pere+cards://list"] {
        let path = Path::new(name);
        let old = OutlineDocument::from_source(
            &crate::document::mode::ORG_MODE,
            "* First\nbody\n* Second\nbody\n",
            path,
        );
        let mut primary = App::from_document(&old, path, 100, 30);
        let mut peer = primary.attached_view(54, 30, None);
        primary.enter_tree();
        peer.enter_tree();
        // A visible companion may remain open while contents has focus.
        window::companion_command(&mut peer, keymap::Command::ToggleTree);
        assert!(primary.tree_visible);
        assert!(!peer.tree_visible);
        assert!(peer.tree_cache.as_ref().unwrap().state.shown);

        let state = State::capture(&mut primary, false);
        let peer_state = State::capture_window(&mut peer, false, &state);
        let target = OutlineDocument::from_source(
            &crate::document::mode::ORG_MODE,
            "* Added\nnew body\n* First\nbody\n* Second\nbody\n",
            path,
        );
        let map = Map::new(&state, &target, &[&peer_state], &permit).unwrap();
        let mut refreshed = App::from_document(&target, path, 100, 30);
        state
            .restore_with_map(&mut refreshed, &map, &permit, true)
            .unwrap();
        let mut refreshed_peer = refreshed.attached_view(54, 30, None);
        peer_state
            .restore_with_map(&mut refreshed_peer, &map, &permit, false)
            .unwrap();

        for (app, focused) in [(&mut refreshed, true), (&mut refreshed_peer, false)] {
            assert_eq!(app.tree_visible, focused);
            assert!(app.tree_cache.as_ref().unwrap().state.shown);
            assert!(!app.companion_preview);
            assert!(window::companion_command(app, keymap::Command::HideTree));
            assert!(!app.tree_visible);
            assert!(!app.tree_cache.as_ref().unwrap().state.shown);
            assert!(app.frame_layout().companion.is_none());
        }
    }
}

#[test]
fn changed_content_keeps_the_viewport_inside_narrowing() {
    let permit = WorkerPermit::for_test();
    let path = Path::new("narrowed-reload.org");
    for width in [100, 54] {
        let old = "#+title: Before\n* Earlier\nearlier body\n* Focus\nfocus body\n** Child\nchild body\n* Later\nlater body\n";
        let new = format!("inserted preamble\n{old}");
        let mut previous = App::new(old, path, width, 30);
        previous.select_heading(old.find("* Focus").unwrap());
        previous.zoom_content().unwrap();
        let state = State::capture(&mut previous, false);
        let target = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &new, path);
        let mut refreshed = App::from_document(&target, path, width, 30);
        let map = Map::new(&state, &target, &[], &permit).unwrap();
        state
            .restore_with_map(&mut refreshed, &map, &permit, true)
            .unwrap();
        assert_eq!(refreshed.narrowed_to, Some(new.find("* Focus").unwrap()));
        let rows = refreshed.window_rows();
        assert!(rows.start > 0);
        assert!(refreshed.top >= rows.start);
        assert!(refreshed.top <= rows.max_top(motion::EndRule::Flush));
        assert_eq!(refreshed.current_mark().unwrap().source_line, 5);
    }
}

#[test]
fn changed_content_keeps_the_focused_heading_folded() {
    let permit = WorkerPermit::for_test();
    let path = Path::new("folded-reload.org");
    for width in [100, 54] {
        let old = "* Before\nbody\n* Focus\nfocus body\n** Child\nchild body\n* After\nlast\n";
        let new = "inserted preamble\n* Before\nbody\n* Focus\nfocus body\n** Child\nchild body\n* After\nlast\n";
        let mut previous = App::new(old, path, width, 30);
        let focused = old.find("* Focus").unwrap();
        previous
            .folded
            .set(focused, Some(crate::folds::Fold::Subtree));
        previous.synchronize_buffer_state();
        previous.reflow(width, 30);
        previous.set_point_row(previous.view.row_for_line(3).unwrap());
        let state = State::capture(&mut previous, false);
        let target = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, new, path);
        let mut refreshed = App::from_document(&target, path, width, 30);
        let map = Map::new(&state, &target, &[], &permit).unwrap();
        state
            .restore_with_map(&mut refreshed, &map, &permit, true)
            .unwrap();
        assert_eq!(refreshed.current_mark().unwrap().source_line, 4);
        assert_eq!(
            refreshed.folded.get(new.find("* Focus").unwrap()),
            Some(crate::folds::Fold::Subtree)
        );
        assert!(refreshed.view.row_for_line(5).is_none());
    }
}

#[test]
fn search_transfer_section_to_whole_keeps_canonical_undo_and_return() {
    let job = WorkerJob::spawn("Section search transfer", |permit| {
        let raw = "#+title: Whole\n* A\na body\n* B\n** B1\nb1 body\n** B2\nb2 body\n* C\nc body\n";
        let path = Path::new("section-transfer.org");
        let document = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, raw, path);
        let start = raw.find("* B\n").unwrap();
        let end = raw.find("* C\n").unwrap();
        let mut partial = App::from_document(&document.section(start..end), path, 80, 24);
        partial.source_byte_base = start;
        partial.source_line_base = raw[..start].lines().count();
        partial.folded.set(0, Some(crate::folds::Fold::Subtree));
        partial.synchronize_buffer_state();
        partial.reflow(80, 24);
        partial.start_outline_search();
        partial.search_mut().unwrap().query = "B2".into();
        partial.search_mut().unwrap().input_cursor = 1;
        partial.refresh_search();
        partial.wait_for_search_work();
        let state = State::capture(&mut partial, true);
        let mut whole = App::from_document_with_runtime(
            &document,
            path,
            80,
            24,
            partial.buffer.runtime().clone(),
        );
        let map = Map::new(&state, &document, &[], permit)?;
        state.restore_with_map(&mut whole, &map, permit, true)?;
        let search = whole.search().unwrap();
        assert_eq!(search.input_cursor, 1);
        assert_eq!(
            search.origin_folded.as_ref().unwrap().get(start),
            Some(crate::folds::Fold::Subtree)
        );
        assert!(
            whole.outline[search.matches[search.selected]]
                .path
                .ends_with("B2")
        );
        whole.cancel_search();
        assert_eq!(whole.folded.get(start), Some(crate::folds::Fold::Subtree));
        assert_eq!(whole.current_mark().unwrap().source_line, 4);
        Ok(())
    });
    job.wait_result().unwrap();
}

#[test]
fn layout_transfer_peers_share_one_buffer_capture_and_cancel_before_restore() {
    let path = Path::new("transfer.org");
    let mut primary = App::new("* First\nbody\n* Second\nother\n", path, 100, 30);
    let mut peer = App::from_document_with_runtime(
        primary.buffer.prepared_document(),
        path,
        54,
        12,
        primary.buffer.runtime().clone(),
    );
    let state = State::capture(&mut primary, false);
    let peer_state = State::capture_window(&mut peer, false, &state);
    assert!(Arc::ptr_eq(&state.buffer, &peer_state.buffer));
    let target = primary.buffer.prepared_document().clone();
    let (ready, started) = std::sync::mpsc::channel();
    let (send, recv) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let job = WorkerJob::spawn("Transfer restore cancellation", move |permit| {
        let map = Map::new(&state, &target, &[&peer_state], permit).unwrap();
        ready.send(()).unwrap();
        wait.recv().unwrap();
        peer.cursor = 2;
        let before = (
            peer.cursor,
            peer.top,
            std::ptr::from_ref(peer.buffer.shared_state()),
        );
        let result = peer_state.restore_with_map(&mut peer, &map, permit, false);
        send.send((
            result.err(),
            (peer.cursor, peer.top) == (before.0, before.1),
            std::ptr::from_ref(peer.buffer.shared_state()) == before.2,
        ))
        .unwrap();
        Ok(())
    });
    started.recv().unwrap();
    drop(job);
    release.send(()).unwrap();
    let (error, same_position, same_shared_state) = recv.recv().unwrap();
    assert_eq!(error.as_deref(), Some("cancelled"));
    assert!(same_position);
    assert!(same_shared_state);
}

#[test]
fn reload_drops_an_unprovable_current_mark_without_promoting_older_history() {
    let path = Path::new("release-note.org");
    let text = "* Release notes\nReview the parser before release.\nTemporary review annotation.\n";
    let mut app = App::new(text, path, 100, 30);
    let older = mark_at(&mut app, text.find("parser").unwrap());
    app.buffer.marks().push(older);
    let current = mark_at(&mut app, text.find("Temporary").unwrap());
    app.buffer.marks().push(current);
    app.buffer.marks().activate(true);
    let state = State::capture(&mut app, false);
    let target = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* Release notes\nReview the parser before release.\n",
        path,
    );
    let permit = WorkerPermit::for_test();
    let map = Map::new(&state, &target, &[], &permit).unwrap();
    let mut next = App::from_document(&target, path, 100, 30);
    state
        .restore_with_map(&mut next, &map, &permit, true)
        .unwrap();
    assert!(next.buffer.marks().last().is_none());
    let history = next.buffer.marks().capture();
    assert_eq!(history.older.len(), 1);
    assert_eq!(history.older[0].source_line, 2);
    assert!(!next.buffer.marks().active());
    let point = next.current_mark().unwrap();
    mark_state::run(&mut next, Command::SetMark, true);
    assert!(
        next.buffer
            .marks()
            .last()
            .is_some_and(|mark| mark.same_location(&point))
    );
    assert!(next.buffer.marks().active());
    assert_eq!(next.buffer.marks().capture().older, history.older);
}
