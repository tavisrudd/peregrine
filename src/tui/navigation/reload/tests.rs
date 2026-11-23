use super::*;
use crate::document::literals::Literals;
use crate::document::prepared_text::Projection;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::position::Affinity;
use crate::position::LineMap;
use crate::position::Snapshot;
use crate::tui::outline_tree::TreeEntries;
use crate::tui::outline_tree::TreeSearchOwner;
use crate::tui::tests::support::file_link;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::borrow::Cow;
use std::time::Duration;
struct File {
    root: PathBuf,
    path: PathBuf,
}
impl File {
    fn new(name: &str, text: &str) -> Self {
        let root = crate::test_fixtures::fixture_temp_root()
            .join(format!("pere-reload-{name}-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join(name);
        fs::write(&path, text).unwrap();
        Self { root, path }
    }
    fn nav(&self) -> Navigation {
        let link = file_link(self.path.clone());
        let (document, _) = load_document_goal(&link, None).unwrap();
        Navigation::new(
            App::from_prepared(&document, &self.path, 100, 30),
            None,
            false,
            self.path.clone(),
        )
    }
}
impl Drop for File {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn pending(nav: &mut Navigation) -> PendingVisit {
    let Some(Visit::Pending(pending)) = nav.reload(100, 30) else {
        panic!("reload did not start")
    };
    pending
}
fn result(pending: &PendingVisit) -> Result<Opened, String> {
    pending.job.wait_result()
}
fn finish(nav: &mut Navigation, pending: PendingVisit) -> bool {
    let opened = result(&pending).unwrap();
    nav.finish_reload(*pending.reload.unwrap(), opened)
}

#[test]
fn card_mode_and_title_follow_guarded_metadata_replacement() {
    let initial = "#+title: Reload review\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: STARTED\n:END:\n* Body\nText.\n";
    let file = File::new("card-metadata.org", initial);
    let mut nav = file.nav();
    assert!(nav.is_card());
    assert!(pere_text::strip_ansi(&nav.app.rows()[0]).starts_with("Title: STARTED Reload review"));
    for replacement in [
        initial.replace("STARTED", "DONE"),
        initial.replace(":CARD_ID: C483\n", ""),
        initial.replace(":TODO_STATE: STARTED\n", ""),
        initial.replace("STARTED", "WAITING"),
    ] {
        fs::write(&file.path, &replacement).unwrap();
        let request = pending(&mut nav);
        assert!(finish(&mut nav, request));
        let is_card = nav.is_card();
        let expected = if !replacement.contains(":CARD_ID:") {
            None
        } else if replacement.contains(":TODO_STATE: DONE") {
            Some("DONE")
        } else if replacement.contains(":TODO_STATE: WAITING") {
            Some("WAITING")
        } else {
            None
        };
        assert_eq!(is_card, replacement.contains(":CARD_ID:"));
        let prefix = expected.map_or_default(|state| format!("{state} "));
        assert!(
            pere_text::strip_ansi(&nav.app.rows()[0])
                .starts_with(&format!("Title: {prefix}Reload review"))
        );
        assert!(!nav.app.rows()[0].contains("STARTED"));
    }
}

#[test]
fn reload_preserves_late_and_replaced_attachment_incarnations() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let file = File::new(
        "attachment-race.org",
        "* Alpha\nalpha body\n* Beta\nbeta body\n",
    );
    let mut nav = file.nav();
    let old = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    let late = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(3),
    };
    nav.attach_window(old, 54, 12).unwrap();
    let captured = nav.attached_windows[&old].attachment.incarnation();
    let reload = pending(&mut nav);
    let prepared = result(&reload).unwrap();
    // Reusing the same WindowRef and runtime cannot revive the captured
    // attachment's state; a later attachment must also survive admission.
    nav.attach_window(old, 40, 10).unwrap();
    nav.attach_window(late, 60, 14).unwrap();
    let replaced = nav.attached_windows[&old].attachment.incarnation();
    assert_ne!(captured, replaced);
    assert!(!nav.finish_reload(*reload.reload.unwrap(), prepared));
    for (reference, size) in [(old, (40, 10)), (late, (60, 14))] {
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &peer.view else {
            panic!("document peer");
        };
        assert_eq!((doc.app.width, doc.app.height), size);
    }
}

#[test]
fn reload_rebases_document_peer_without_replacing_shared_buffer_owners() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let text = "* Alpha\nalpha body\n* Beta\nbeta body\n";
    let file = File::new("peer-anchors.org", text);
    let mut nav = file.nav();
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &mut peer.view else {
        panic!("document peer");
    };
    let beta = doc
        .app
        .outline
        .iter()
        .find(|entry| entry.path == "Beta")
        .unwrap()
        .offset;
    doc.app.select_heading(beta);
    doc.app.zoom_content().unwrap();
    let point = doc.app.current_mark().unwrap();
    fs::write(&file.path, format!("inserted preamble\n{text}")).unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    let shared = nav.app.buffer.shared_state() as *const _;
    let primary_marks = nav.app.buffer.marks().clone();
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &mut peer.view else {
        panic!("reloaded document peer");
    };
    assert_eq!(shared, std::ptr::from_ref(doc.app.buffer.shared_state()));
    assert_eq!(
        doc.app.current_mark().unwrap().source_line,
        point.source_line + 1
    );
    assert!(doc.app.narrowed_to.is_some());
    doc.app.buffer.marks().push(point.clone());
    assert!(primary_marks.snapshot().contains(&point));
}

#[test]
fn reload_rejects_later_peer_navigation_folds_and_marks() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    for action in ["point", "fold", "mark"] {
        let file = File::new(
            &format!("pending-{action}.org"),
            "* Alpha\nalpha body\n* Beta\nbeta body\n",
        );
        let mut nav = file.nav();
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let resource = nav.store.resource_data(nav.selected_id.unwrap()).unwrap();
        fs::write(
            &file.path,
            "* Inserted\nnew body\n* Alpha\nalpha body\n* Beta\nbeta body\n",
        )
        .unwrap();
        let reload = pending(&mut nav);
        let prepared = result(&reload).unwrap();
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &mut peer.view else {
            panic!("document peer");
        };
        let beta = doc
            .app
            .outline
            .iter()
            .find(|entry| entry.path == "Beta")
            .unwrap()
            .offset;
        match action {
            "point" => {
                doc.app.select_heading(beta);
            }
            "fold" => {
                doc.app.select_heading(beta);
                doc.app.set_fold(Some(true));
            }
            "mark" => {
                doc.app.buffer.marks().push(doc.app.current_mark().unwrap());
            }
            _ => unreachable!(),
        }
        let after = doc.app.current_mark();
        assert!(!nav.finish_reload(*reload.reload.unwrap(), prepared));
        assert!(Arc::ptr_eq(
            &resource,
            &nav.store.resource_data(nav.selected_id.unwrap()).unwrap()
        ));
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &peer.view else {
            panic!("retained document peer");
        };
        assert_eq!(doc.app.current_mark(), after);
        if action == "fold" {
            assert!(
                !nav.app
                    .view
                    .plain_rows()
                    .any(|row| row.contains("beta body")),
                "rejected reload must leave canonical folds and rendered rows coherent"
            );
        }
    }
}

#[test]
fn source_reload_resize_keeps_peer_bundle_and_admits_latest_geometry() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let file = File::new("resize-source.txt", "old first\nfocused line\nlast line\n");
    let link = file_link(file.path.clone());
    let view =
        SourceView::open_in_mode(&link, &pere_syntax::prog::FUNDAMENTAL_MODE, 100, 30).unwrap();
    let mut nav = Navigation::new(
        App::new("", &file.path, 100, 30),
        None,
        false,
        file.path.clone(),
    );
    nav.switch_buffer(
        (file.path.clone(), None),
        Buffer::Source(Box::new(view)),
        Leave::FORWARD,
    );
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    fs::write(&file.path, "inserted\nold first\nfocused line\nlast line\n").unwrap();
    let reload = pending(&mut nav);
    let Opened::Reload(prepared) = result(&reload).unwrap() else {
        panic!("reload bundle");
    };
    nav.source_view.as_mut().unwrap().resize(54, 20);
    let resized = crate::tui::async_open::prepare_resized_reload(*prepared, 54, 20)
        .wait_result()
        .unwrap();
    assert!(nav.finish_reload(*reload.reload.unwrap(), resized));
    assert_eq!(nav.source_view.as_ref().unwrap().panel_geometry().0, 54);
    assert!(
        nav.source_view
            .as_ref()
            .unwrap()
            .resource()
            .text()
            .unwrap()
            .contains("inserted")
    );
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Source(view) = &peer.view else {
        panic!("source peer");
    };
    assert_eq!((view.panel_geometry().0, view.panel_geometry().1), (54, 12));
}

#[test]
fn reload_capture_reflows_overlapping_local_and_canonical_fold_edits() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let file = File::new(
        "overlapping-fold.org",
        "* Alpha\nalpha body\n* Beta\nbeta body\n",
    );
    let mut nav = file.nav();
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let beta = nav
        .app
        .outline
        .iter()
        .find(|entry| entry.path == "Beta")
        .unwrap()
        .offset;
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &mut peer.view else {
        panic!("document peer");
    };
    doc.app.select_heading(beta);
    doc.app.set_fold(Some(true));
    // The primary's local edit agrees with the peer, but its previous
    // rendered projection still contains Beta's body.
    nav.app.folded.set(beta, Some(crate::folds::Fold::Subtree));
    assert!(
        nav.app
            .view
            .plain_rows()
            .any(|row| row.contains("beta body"))
    );
    let reload = pending(&mut nav);
    assert!(
        !nav.app
            .view
            .plain_rows()
            .any(|row| row.contains("beta body"))
    );
    drop(reload);
}

#[test]
fn reload_empty_backed_document_accepts_new_content() {
    let file = File::new("empty.org", "");
    let mut nav = file.nav();
    fs::write(&file.path, "* Loaded\nnew content\n").unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert!(nav.app.source.contains("new content"));
}

#[test]
fn reload_forces_new_bytes_keeps_identity_mode_history_and_point() {
    let file = File::new("point.org", "* Parent\nfirst\n\nfocused line\n\nlast\n");
    let mut nav = file.nav();
    nav.app.select_line_for_stage(4);
    let point = nav.location().mark;
    let id = nav.selected_id;
    let mode = nav.major_mode();
    let history = nav.file_history.clone();
    fs::write(
        &file.path,
        "* Parent\nfirst\ninserted line\n\nfocused line\n\nlast\n",
    )
    .unwrap();
    let reload = pending(&mut nav);
    assert!(nav.app.source.contains("focused line"));
    assert!(!nav.app.source.contains("inserted line"));
    assert!(finish(&mut nav, reload));
    assert_eq!(nav.selected_id, id);
    assert_eq!(nav.major_mode(), mode);
    assert_eq!(nav.file_history, history);
    assert_eq!(point.source_line, 4);
    assert_eq!(nav.location().mark.source_line, 5);
    assert_eq!(nav.location().mark.screen_offset, point.screen_offset);
    assert!(nav.app.source.contains("inserted line"));
}

#[test]
fn reload_keeps_distinct_parent_folds_narrowing_and_open_tree() {
    let original =
        "* First\n** Same\nfirst body\n* Second\n** Same\nsecond body\n** Other\nother body\n";
    let file = File::new("anchors.org", original);
    let mut nav = file.nav();
    let same = original.rfind("** Same").unwrap();
    nav.app.folded.set(same, Some(crate::folds::Fold::Subtree));
    nav.app.select_heading(original.find("** Other").unwrap());
    nav.app.zoom_content().unwrap();
    nav.app.enter_tree();
    let selected_path = nav
        .app
        .tree_cache
        .as_ref()
        .and_then(|tree| tree.source_anchor(tree.cursor))
        .and_then(|offset| nav.app.outline.iter().find(|entry| entry.offset == offset))
        .unwrap()
        .path
        .clone();
    fs::write(&file.path, format!("* Added\nnew\n{original}")).unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    let moved = nav.app.source.rfind("** Same").unwrap();
    assert_eq!(nav.app.folded.get(moved), Some(crate::folds::Fold::Subtree));
    assert_eq!(
        nav.app.folded.get(nav.app.source.find("** Same").unwrap()),
        None
    );
    assert!(nav.app.narrowed_to.is_some());
    assert!(nav.app.tree_visible);
    let tree = nav.app.tree_cache.as_ref().unwrap();
    assert!(tree.state.shown);
    let selected = tree.source_anchor(tree.cursor).unwrap();
    assert_eq!(
        nav.app
            .outline
            .iter()
            .find(|entry| entry.offset == selected)
            .unwrap()
            .path,
        selected_path
    );
}

#[test]
fn reload_deleted_narrowing_uses_surviving_parent_then_widens() {
    let file = File::new(
        "removed.org",
        "* Parent\nparent body\n** Child\nchild body\n* End\nend body\n",
    );
    let mut nav = file.nav();
    nav.app
        .select_heading(nav.app.source.find("** Child").unwrap());
    nav.app.zoom_content().unwrap();
    fs::write(&file.path, "* Parent\nparent body\n* End\nend body\n").unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert_eq!(nav.app.narrowed_to, Some(0));
    assert!(nav.app.content_range().1 > nav.app.content_range().0);
    fs::write(&file.path, "* End\nend body\n").unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert_eq!(nav.app.narrowed_to, None);
    assert!(nav.app.view.row_count() > 0);
}

#[test]
fn cancelled_failed_and_superseded_reload_keep_the_usable_snapshot() {
    let file = File::new("transactions.org", "* Old\nold body\n");
    let mut nav = file.nav();
    let id = nav.selected_id.unwrap();
    let old = nav.store.resource_data(id).unwrap();
    fs::write(&file.path, "* First\nfirst body\n").unwrap();
    let cancelled = pending(&mut nav);
    drop(cancelled);
    assert!(nav.app.echo_message.is_none());
    assert!(Arc::ptr_eq(&old, &nav.store.resource_data(id).unwrap()));
    assert!(nav.app.source.contains("old body"));
    let first = pending(&mut nav);
    let first_result = result(&first).unwrap();
    fs::write(&file.path, "* Second\nsecond body\n").unwrap();
    let second = pending(&mut nav);
    assert!(finish(&mut nav, second));
    assert!(!nav.finish_reload(*first.reload.unwrap(), first_result));
    assert!(nav.app.source.contains("second body"));
    let resource = nav.store.resource_data(id).unwrap();
    fs::remove_file(&file.path).unwrap();
    let failed = pending(&mut nav);
    assert!(result(&failed).is_err());
    assert!(Arc::ptr_eq(
        &resource,
        &nav.store.resource_data(id).unwrap()
    ));
    assert!(nav.app.source.contains("second body"));
}

#[test]
fn changed_selection_rejects_old_reload_before_resource_admission() {
    let file = File::new("selection.org", "* Old\nold body\n");
    let mut nav = file.nav();
    fs::write(&file.path, "* New\nnew body\n").unwrap();
    let reload = pending(&mut nav);
    let opened = result(&reload).unwrap();
    let old_id = nav.selected_id.unwrap();
    let old_resource = nav.store.resource_data(old_id).unwrap();
    let other = File::new("other.org", "* Other\nother body\n");
    let next = other.nav();
    nav.switch_buffer(
        (other.path.clone(), None),
        Buffer::Document(Box::new(DocumentBuffer {
            app: next.app,
            source: None,
            stage_rx: None,
            partial_zoom: false,
            fold_return: None,
            theme_stage_generation: None,
        })),
        Leave::STEP,
    );
    assert!(!nav.finish_reload(*reload.reload.unwrap(), opened));
    assert!(Arc::ptr_eq(
        &old_resource,
        &nav.store.resource_data(old_id).unwrap()
    ));
    assert!(nav.app.source.contains("other body"));
}

#[test]
fn reload_reads_atomic_replacement_and_unchanged_files() {
    let file = File::new("replace.org", "* Original\noriginal body\n");
    let mut nav = file.nav();
    let id = nav.selected_id;
    let staged = file.root.join("new.org");
    fs::write(&staged, "* Replacement\nreplacement body\n").unwrap();
    fs::rename(staged, &file.path).unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert!(nav.app.source.contains("replacement body"));
    let before = nav.location();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert_eq!(nav.selected_id, id);
    let after = nav.location();
    assert_eq!(
        (
            &after.path,
            &after.revision,
            after.mark.source_line,
            after.mark.source_column,
            after.mark.screen_offset
        ),
        (
            &before.path,
            &before.revision,
            before.mark.source_line,
            before.mark.source_column,
            before.mark.screen_offset
        )
    );
    let old = before.mark.exact.as_ref().unwrap().prepared().unwrap();
    let new = after.mark.exact.as_ref().unwrap().prepared().unwrap();
    assert_eq!((new.byte(), new.affinity()), (old.byte(), old.affinity()));
    assert_ne!(
        new.revision(),
        old.revision(),
        "reload owns a fresh canonical preparation"
    );
}

#[test]
fn line_anchors_reject_duplicates_on_either_snapshot() {
    let permit = WorkerPermit::for_test();
    let map = LineMap::new("same\nsame\nunique\n", "same\nunique\n", &permit).unwrap();
    assert_eq!(map.mapped_line(1), None);
    assert_eq!(map.mapped_line(2), None);
    assert_eq!(map.mapped_line(3), Some(2));
    let map = LineMap::new("same\n", "same\nsame\n", &permit).unwrap();
    assert_eq!(map.mapped_line(1), None);
}
#[test]
fn layout_transfer_reload_keeps_title_point_and_top() {
    let file = File::new("title.org", "#+title: Selected title\n* Heading\nbody\n");
    let mut nav = file.nav();
    assert!(nav.app.view.source_lines[0].is_none());
    nav.app.set_point_row(0);
    nav.app.top = 0;
    fs::write(
        &file.path,
        "#+title: New title\n* Heading\ninserted\nbody\n",
    )
    .unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert_eq!((nav.app.cursor, nav.app.top), (0, 0));
}

#[test]
fn reload_keeps_the_selected_wrapped_row() {
    let text = format!(
        "* Parent\n{}\n",
        "a long paragraph with distinct words ".repeat(12)
    );
    let file = File::new("wrapped.org", &text);
    let mut nav = file.nav();
    nav.app.reflow(54, 30);
    let first = nav.app.view.row_for_line(2).unwrap();
    nav.app.set_point_row(first + 1);
    let before = nav.app.current_mark().unwrap();
    assert!(before.visual_row > 0);
    let Some(Visit::Pending(reload)) = nav.reload(54, 30) else {
        panic!("reload missing")
    };
    assert!(finish(&mut nav, reload));
    let after = nav.app.current_mark().unwrap();
    assert_eq!(after.source_line, before.source_line);
    assert_eq!(after.visual_row, before.visual_row);
    assert_eq!(after.screen_offset, before.screen_offset);
}

#[test]
fn reload_retains_a_real_files_explicit_fundamental_mode() {
    let file = File::new("explicit.org", "old source\n");
    let mut nav = file.nav();
    let link = file_link(file.path.clone());
    let view =
        SourceView::open_in_mode(&link, &pere_syntax::prog::FUNDAMENTAL_MODE, 100, 30).unwrap();
    let next = nav.mode_provider(Buffer::Source(Box::new(view)).into_owned(&nav.key()));
    nav.show(nav.key(), next);
    let id = nav.selected_id;
    fs::write(&file.path, "new source\n").unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert_eq!(nav.major_mode(), &pere_syntax::prog::FUNDAMENTAL_MODE);
    assert_eq!(nav.selected_id, id);
    assert_eq!(
        nav.source_view.as_ref().unwrap().resource().text().unwrap(),
        "new source\n"
    );
}

/// Point's drawn row: below the top of the file the header covers the
/// first logical row.
fn drawn_row(nav: &Navigation) -> isize {
    nav.app.cursor as isize - nav.app.frame_layout().content_top(nav.app.top) as isize
}

fn press_row(nav: &mut Navigation) -> isize {
    assert!(nav.recenter_or_reload(100, 30).is_none());
    drawn_row(nav)
}

#[test]
fn control_l_recenters_without_a_stale_notice_and_never_rereads() {
    let original = (0..60)
        .map(|n| format!("* Heading {n}\nbody {n}\n"))
        .collect::<String>();
    let file = File::new("press-fresh.org", &original);
    let mut nav = file.nav();
    let offset = nav.app.outline[30].offset;
    nav.app.select_heading(offset);
    fs::write(&file.path, "* Replaced\n").unwrap();
    let centre = press_row(&mut nav);
    assert!(centre > 0 && centre < 29, "{centre}");
    assert_eq!(press_row(&mut nav), 0);
    let bottom = press_row(&mut nav);
    assert!(bottom > centre && bottom < 30, "{bottom}");
    assert_eq!(press_row(&mut nav), centre);
    assert!(nav.app.source.starts_with("* Heading 0"));
}

#[test]
fn control_l_with_a_stale_notice_reloads_once_then_recenters() {
    let original = (0..60)
        .map(|n| format!("* Heading {n}\nbody {n}\n"))
        .collect::<String>();
    let file = File::new("press-stale.org", &original);
    let mut nav = file.nav();
    let offset = nav.app.outline[30].offset;
    nav.app.select_heading(offset);
    // A press mid-cycle: the next run still starts at the centre.
    let centre = press_row(&mut nav);
    fs::write(&file.path, format!("* Inserted\nnew\n{original}")).unwrap();
    assert!(
        nav.app
            .buffer
            .prepared_document()
            .resource()
            .observe_disk(&crate::resource::DiskState::Missing)
    );
    let before = drawn_row(&nav);
    let Some(Visit::Pending(reload)) = nav.recenter_or_reload(100, 30) else {
        panic!("a stale buffer reloads")
    };
    assert!(finish(&mut nav, reload));
    assert!(nav.app.source.starts_with("* Inserted"));
    assert!(!nav.app.buffer.prepared_document().resource().stale());
    assert_eq!(drawn_row(&nav), before);
    assert_eq!(before, centre);
    assert_eq!(press_row(&mut nav), centre);
    assert_eq!(press_row(&mut nav), 0);
}

#[test]
fn control_l_during_a_pending_reload_starts_the_reload_again() {
    let file = File::new("press-pending.org", "* Alpha\nbody\n");
    let mut nav = file.nav();
    nav.app
        .buffer
        .prepared_document()
        .resource()
        .observe_disk(&crate::resource::DiskState::Missing);
    let first = nav.recenter_or_reload(100, 30);
    assert!(matches!(first, Some(Visit::Pending(_))));
    // The loop drops a pending visit on any key; the buffer stays stale.
    drop(first);
    assert!(matches!(
        nav.recenter_or_reload(100, 30),
        Some(Visit::Pending(_))
    ));
}

#[test]
fn control_l_in_a_buffer_that_cannot_reload_recenters() {
    let file = File::new("press-unbacked.org", "* Disk text\n");
    let resource = crate::resource::ResourceData::new(b"* Generated text\n".to_vec(), None);
    let document =
        OutlineDocument::from_resource(&crate::document::mode::ORG_MODE, resource, &file.path)
            .unwrap();
    let app = App::from_document(&document, &file.path, 100, 30);
    let mut nav = Navigation::new(app, None, false, file.path.clone());
    nav.app
        .buffer
        .prepared_document()
        .resource()
        .observe_disk(&crate::resource::DiskState::Missing);
    assert!(nav.recenter_or_reload(100, 30).is_none());
}

#[test]
fn reload_preserves_independent_tree_point_and_recenter_targets_it() {
    let original = (0..40)
        .map(|n| format!("* Heading {n}\nbody {n}\n"))
        .collect::<String>();
    for width in [100, 54] {
        let file = File::new(&format!("tree-{width}.org"), &original);
        let mut nav = file.nav();
        nav.app.reflow(width, 30);
        nav.app.enter_tree();
        let tree = nav.app.tree_cache.as_mut().unwrap();
        tree.cursor = 32;
        tree.top = 20;
        let selected = tree.offsets[32];
        let title = nav.app.source[selected..]
            .lines()
            .next()
            .unwrap()
            .to_owned();
        let contents = (nav.app.cursor, nav.app.top);
        nav.recenter_current();
        assert_eq!((nav.app.cursor, nav.app.top), contents);
        assert_ne!(nav.app.tree_cache.as_ref().unwrap().top, 20);
        let screen = {
            let tree = nav.app.tree_cache.as_ref().unwrap();
            tree.cursor - tree.top
        };
        fs::write(&file.path, format!("* Inserted\nnew\n{original}")).unwrap();
        let Some(Visit::Pending(reload)) = nav.reload(width, 30) else {
            panic!("reload missing")
        };
        assert!(finish(&mut nav, reload));
        let tree = nav.app.tree_cache.as_ref().unwrap();
        assert!(tree.state.shown && nav.app.tree_visible);
        assert_eq!(tree.cursor - tree.top, screen);
        assert_eq!(
            nav.app.source[tree.offsets[tree.cursor]..]
                .lines()
                .next()
                .unwrap(),
            title
        );
    }
}
#[test]
fn mode_switch_rejects_prepared_reload_without_admitting_its_bytes() {
    let file = File::new("mode-switch.org", "* Old\n");
    let mut nav = file.nav();
    let id = nav.selected_id.unwrap();
    let resource = nav.store.resource_data(id).unwrap();
    fs::write(&file.path, "* New\n").unwrap();
    let reload = pending(&mut nav);
    let opened = result(&reload).unwrap();
    let link = file_link(file.path.clone());
    let view = SourceView::from_resource(
        &link,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        100,
        30,
        None,
        resource.clone(),
    )
    .unwrap();
    let next = nav.mode_provider(Buffer::Source(Box::new(view)).into_owned(&nav.key()));
    drop(nav.take_shown());
    nav.show(nav.key(), next);
    assert!(!nav.finish_reload(*reload.reload.unwrap(), opened));
    assert_eq!(nav.major_mode(), &pere_syntax::prog::FUNDAMENTAL_MODE);
    assert!(Arc::ptr_eq(
        &resource,
        &nav.store.resource_data(id).unwrap()
    ));
}

#[test]
fn unbacked_buffer_does_not_reload_a_file_at_its_display_path() {
    let file = File::new("generated.org", "* Disk text\n");
    let resource = crate::resource::ResourceData::new(b"* Generated text\n".to_vec(), None);
    let document =
        OutlineDocument::from_resource(&crate::document::mode::ORG_MODE, resource, &file.path)
            .unwrap();
    let app = App::from_document(&document, &file.path, 100, 30);
    let mut nav = Navigation::new(app, None, false, file.path.clone());
    assert!(nav.reload(100, 30).is_none());
    assert!(nav.app.source.contains("Generated text"));
}
fn provider_nav(
    file: &File,
) -> (
    Navigation,
    Arc<crate::document::mode::runtime::test_provider::Fixture>,
) {
    let resource =
        crate::resource::ResourceData::from_file(fs::read(&file.path).unwrap(), None, &file.path);
    let prepared = OutlineDocument::prepare_resource(
        &crate::document::mode::runtime::test_provider::DERIVED,
        resource,
        &file.path,
        crate::document::Escapes::Dropped,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    let fixture = crate::document::mode::runtime::test_provider::fixture(&file.path);
    let nav = Navigation::new(
        App::from_prepared(&prepared, &file.path, 100, 30),
        None,
        false,
        file.path.clone(),
    );
    (nav, fixture)
}
fn effect(nav: &Navigation, text: &str) -> crate::document::mode::runtime::Content {
    crate::document::mode::runtime::Content {
        resource: nav.app.buffer.resource().clone(),
        projection: Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Owned(text.to_owned()),
            literals: Literals::default(),
            source_spans: Vec::new(),
            origins: Some(crate::document::origins::Origins::new(text, Vec::new()).unwrap()),
        },
        diagnostics: Default::default(),
    }
}
#[test]
fn mode_collection_is_dormant_until_publication_mutation_or_deadline() {
    use std::sync::atomic::Ordering;
    let file = File::new("armed-mode.org", "* Host\nbody\n");
    let (mut nav, fixture) = provider_nav(&file);
    let screen = crate::tui::ScreenSize {
        width: 100,
        height: 30,
    };
    let mut dirty = 0;
    let collect = |nav: &mut Navigation, dirty: &mut u32| {
        crate::tui::poll_loop_mode_update(nav, dirty, screen)
    };
    assert!(collect(&mut nav, &mut dirty).is_none());
    let polls = fixture.polls.load(Ordering::Relaxed);
    let due_queries = fixture.due_queries.load(Ordering::Relaxed);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(collect(&mut nav, &mut dirty).is_none());
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(fixture.polls.load(Ordering::Relaxed), polls);
    assert_eq!(fixture.due_queries.load(Ordering::Relaxed), due_queries);

    // Publication may precede admission while an overlay or pacing owns
    // the frame. Retain the bit until this collector is allowed to run.
    fixture.send(fixture.generation(), Ok(effect(&nav, "* Published\n")));
    dirty |= crate::tui::frame_state::MODE_UPDATE_DIRTY;
    assert!(matches!(
        collect(&mut nav, &mut dirty),
        Some(Visit::Pending(_))
    ));
    assert!(fixture.polls.load(Ordering::Relaxed) > polls);
    assert_ne!(dirty & crate::tui::frame_state::MODE_UPDATE_DIRTY, 0);
    assert!(matches!(
        collect(&mut nav, &mut dirty),
        Some(Visit::Pending(_))
    ));
}

#[test]
fn mode_deadline_is_cached_between_admitted_collections() {
    use std::sync::atomic::Ordering;
    let file = File::new("armed-mode-deadline.org", "* Host\n");
    let (mut nav, fixture) = provider_nav(&file);
    fixture.schedule(Duration::from_secs(60), effect(&nav, "* Scheduled\n"));
    let screen = crate::tui::ScreenSize {
        width: 100,
        height: 30,
    };
    let mut dirty = 0;
    assert!(crate::tui::poll_loop_mode_update(&mut nav, &mut dirty, screen).is_none());
    assert!(nav.mode_poll_due.is_some());
    let queries = fixture.due_queries.load(Ordering::Relaxed);
    for _ in 0..100 {
        assert!(crate::tui::poll_loop_mode_update(&mut nav, &mut dirty, screen).is_none());
    }
    assert_eq!(fixture.due_queries.load(Ordering::Relaxed), queries);
    nav.mode_poll_due = Some(Instant::now());
    assert!(crate::tui::poll_loop_mode_update(&mut nav, &mut dirty, screen).is_none());
    assert!(fixture.due_queries.load(Ordering::Relaxed) > queries);
}

fn provider_pending(nav: &mut Navigation) -> PendingVisit {
    let Some(Visit::Pending(pending)) = nav.poll_mode_update(100, 30) else {
        panic!("provider update must use shared publication");
    };
    pending
}

fn success_message(name: &str, mode: &str, path: &Path, operation: &str) -> String {
    format!(
        "{operation} for buffer {name} ({mode}); {} path {}",
        if operation == "Background mode update succeeded" {
            "updated"
        } else {
            "reloaded"
        },
        crate::paths::display_home_path(path)
    )
}

fn failure_message(name: &str, mode: &str, path: &Path, operation: &str, error: &str) -> String {
    format!(
        "{operation} for buffer {name} ({mode}); {} path {}: {error}",
        if operation == "Background mode update failed" {
            "updating"
        } else {
            "reloading"
        },
        crate::paths::display_home_path(path)
    )
}

fn assert_echo(nav: &Navigation, expected: &str) {
    let echo = nav
        .app
        .echo_message
        .as_ref()
        .expect("reload completion should leave an echo message");
    let text = echo.to_string();
    assert_eq!(text, expected);
    let mut log = crate::tui::message_log::MessageLog::default();
    log.note_current_echo(None, None, nav);
    assert_eq!(log.entries().count(), 1, "the reload echo reaches *log*");
}

fn fail_pending(nav: &mut Navigation, pending: PendingVisit) {
    let error = match result(&pending) {
        Err(error) => error,
        Ok(_) => panic!("pending visit unexpectedly succeeded"),
    };
    let message = pending.failure_message(&error);
    nav.fail_reload(*pending.reload.unwrap(), message);
}

#[test]
fn reload_message_matrix_background_update_success() {
    let file = File::new("mode-update-success.org", "* Original\noriginal body\n");
    let (mut nav, fixture) = provider_nav(&file);
    let ticket = fixture.generation();
    fixture.send(ticket, Ok(effect(&nav, "* Updated\nupdated body\n")));

    let pending = provider_pending(&mut nav);
    assert!(finish(&mut nav, pending));

    let expected = success_message(
        "mode-update-success.org",
        "core/test-derived-mode",
        &file.path,
        "Background mode update succeeded",
    );
    assert_echo(&nav, &expected);
}

#[test]
fn reload_message_matrix_background_update_failure() {
    let file = File::new("mode-update-failure.org", "* Original\nbody\n");
    let (mut nav, fixture) = provider_nav(&file);
    let ticket = fixture.generation();
    fixture.send(ticket, Err("provider fixture failure".to_owned()));

    let pending = provider_pending(&mut nav);
    fail_pending(&mut nav, pending);

    let expected = failure_message(
        "mode-update-failure.org",
        "core/test-derived-mode",
        &file.path,
        "Background mode update failed",
        "provider fixture failure",
    );
    assert_echo(&nav, &expected);
}

#[test]
fn reload_message_matrix_explicit_reload_success() {
    let file = File::new("explicit-reload-success.org", "* Original\nbody\n");
    let mut nav = file.nav();
    fs::write(&file.path, "* Reloaded\nnew body\n").unwrap();

    let pending = pending(&mut nav);
    assert!(finish(&mut nav, pending));

    let expected = success_message(
        "explicit-reload-success.org",
        "core/org-mode",
        &file.path,
        "File reloaded",
    );
    assert_echo(&nav, &expected);
}

#[test]
fn reload_message_matrix_explicit_reload_failure() {
    let file = File::new("explicit-reload-failure.org", "* Original\nbody\n");
    let mut nav = file.nav();
    fs::remove_file(&file.path).unwrap();

    let pending = pending(&mut nav);
    let error = match result(&pending) {
        Err(error) => error,
        Ok(_) => panic!("reload unexpectedly succeeded"),
    };
    let message = pending.failure_message(&error);
    nav.fail_reload(*pending.reload.unwrap(), message);

    let expected = failure_message(
        "explicit-reload-failure.org",
        "core/org-mode",
        &file.path,
        "Explicit reload failed",
        &error,
    );
    assert_echo(&nav, &expected);
}

#[test]
fn provider_search_transfer_cancel_preserves_return_and_peer_fold_edits() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    for direction in [1, -1] {
        let text = "#+title: Search transfer\n* Start\norigin body\n* Hidden\nneedle body\n* Peer\npeer body\n";
        let file = File::new(&format!("provider-search-{direction}.org"), text);
        let (mut nav, fixture) = provider_nav(&file);
        let hidden = nav
            .app
            .outline
            .iter()
            .find(|node| node.path == "Hidden")
            .unwrap()
            .offset;
        nav.app
            .folded
            .set(hidden, Some(crate::folds::Fold::Subtree));
        nav.app.synchronize_buffer_state();
        nav.app.reflow(100, 30);
        nav.app.select_line_for_stage(3);
        let returning = nav.app.current_mark().unwrap();
        nav.app.start_search(direction);
        nav.app.search_mut().unwrap().query = "needle".into();
        nav.app.search_mut().unwrap().input_cursor = 3;
        nav.app.refresh_search();
        nav.app.wait_for_search_work();
        nav.app.wait_for_search_work();
        assert!(!nav.app.folded.contains(&hidden));
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(4),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
            panic!("document peer");
        };
        let peer_key = peer
            .app
            .outline
            .iter()
            .find(|node| node.path == "Peer")
            .unwrap()
            .offset;
        peer.app
            .folded
            .set(peer_key, Some(crate::folds::Fold::Subtree));
        peer.app.synchronize_buffer_state();
        let changed = format!("inserted preamble\n{text}");
        fixture.send(fixture.generation(), Ok(effect(&nav, &changed)));
        let pending = provider_pending(&mut nav);
        let guard = pending.reload.as_ref().unwrap();
        let WindowReloadState::Document(state) = &guard.state else {
            panic!("primary document");
        };
        assert!(
            state.still_current(&mut nav.app, false, false),
            "primary guard"
        );
        for capture in &guard.peers {
            let peer = nav.attached_windows.get_mut(&capture.reference).unwrap();
            assert!(capture.state.still_current(&mut peer.view), "peer guard");
        }
        assert!(finish(&mut nav, pending));
        let search = nav.app.search().unwrap();
        assert_eq!((search.input_cursor, search.direction), (3, direction));
        assert!(
            nav.app
                .view
                .plain_row(search.matches[search.selected])
                .contains("needle")
        );
        nav.app.cancel_search();
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        crate::tui::tests::support::settle_document_search(&mut nav.app);
        assert_eq!(
            nav.app.current_mark().unwrap().source_line,
            returning.source_line + 1
        );
        let hidden = nav
            .app
            .outline
            .iter()
            .find(|node| node.path == "Hidden")
            .unwrap()
            .offset;
        let peer = nav
            .app
            .outline
            .iter()
            .find(|node| node.path == "Peer")
            .unwrap()
            .offset;
        assert_eq!(
            nav.app.folded.get(hidden),
            Some(crate::folds::Fold::Subtree)
        );
        assert_eq!(nav.app.folded.get(peer), Some(crate::folds::Fold::Subtree));
    }
}

#[test]
fn provider_search_deleted_selection_uses_direction_fallback() {
    let text = "* Start\n- origin\n- needle first\n- needle doomed\n- needle later\n";
    let file = File::new("deleted-selected.org", text);
    let (mut nav, fixture) = provider_nav(&file);
    nav.app.select_line_for_stage(2);
    nav.app.start_search(1);
    nav.app.search_mut().unwrap().query = "needle".into();
    nav.app.refresh_search();
    nav.app.wait_for_search_work();
    nav.app.search_mut().unwrap().occurrences.selected = 1;
    let row = nav
        .app
        .search()
        .unwrap()
        .occurrences
        .selected()
        .unwrap()
        .row;
    nav.app
        .preview_search_candidate(crate::tui::SearchMode::Lines, row);
    assert!(nav.app.view.plain_row(nav.app.cursor).contains("doomed"));
    let changed = "* Start\n- origin\n- needle first\n- needle substitute\n- needle later\n";
    fixture.send(fixture.generation(), Ok(effect(&nav, changed)));
    let pending = provider_pending(&mut nav);
    assert!(finish(&mut nav, pending));
    let search = nav.app.search().unwrap();
    assert!(
        nav.app
            .view
            .plain_row(search.occurrences.selected().unwrap().row)
            .contains("first")
    );
    nav.app.cancel_search();
    crate::tui::tests::support::settle_document_search(&mut nav.app);
    assert_eq!(nav.app.current_mark().unwrap().source_line, 2);
}

#[test]
fn provider_tree_search_keeps_input_direction_and_independent_return_nodes() {
    let text = "* Alpha\nalpha body\n* Beta\nbeta body\n* Gamma\ngamma body\n";
    let file = File::new("tree-search-return.org", text);
    let (mut nav, fixture) = provider_nav(&file);
    nav.app.enter_tree();
    nav.app.tree_cache.as_mut().unwrap().cursor = 0;
    nav.app.tree_cache.as_mut().unwrap().top = 0;
    nav.app
        .tree_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    let search = nav.app.tree_search_mut().unwrap();
    search.query = "Beta".into();
    search.input_cursor = 2;
    nav.app.refresh_tree_search();
    fixture.send(
        fixture.generation(),
        Ok(effect(&nav, &format!("inserted preamble\n{text}"))),
    );
    let pending = provider_pending(&mut nav);
    assert!(finish(&mut nav, pending));
    let search = nav.app.tree_search().unwrap();
    assert_eq!((search.input_cursor, search.direction), (2, -1));
    assert_eq!((search.origin_cursor, search.origin_top), (1, 1));
    let selected = search.matches[search.selected];
    let tree = nav.app.tree_cache.as_ref().unwrap();
    let beta = nav
        .app
        .outline
        .iter()
        .find(|node| node.path == "Beta")
        .unwrap()
        .offset;
    assert_eq!(tree.offsets[selected], beta);
    nav.app
        .tree_search_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
    let tree = nav.app.tree_cache.as_ref().unwrap();
    assert_eq!((tree.cursor, tree.top), (1, 1));
    assert_eq!(tree.state.origin.as_ref().unwrap().source_line, 2);
}

#[test]
fn provider_search_return_or_direction_change_retries_one_shot_content() {
    let file = File::new(
        "search-guard.org",
        "* Alpha\nneedle body\n* Beta\nother body\n",
    );
    let (mut nav, fixture) = provider_nav(&file);
    nav.app.start_search(1);
    nav.app.search_mut().unwrap().query = "needle".into();
    nav.app.refresh_search();
    nav.app.wait_for_search_work();
    fixture.send(
        fixture.generation(),
        Ok(effect(
            &nav,
            "inserted\n* Alpha\nneedle body\n* Beta\nother body\n",
        )),
    );
    let pending = provider_pending(&mut nav);
    let opened = result(&pending).unwrap();
    nav.app.search_mut().unwrap().direction = -1;
    assert!(!nav.finish_reload(*pending.reload.unwrap(), opened));
    let pending = provider_pending(&mut nav);
    assert!(finish(&mut nav, pending));
    assert_eq!(nav.app.search().unwrap().direction, -1);
    nav.app.cancel_search();
    crate::tui::tests::support::settle_document_search(&mut nav.app);
    assert!(nav.poll_mode_update(100, 30).is_none());
}

#[test]
fn query_refresh_publication_retries_peer_edits_and_preserves_search_cancel() {
    use crate::document::mode::runtime::RequestUpdate;
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let root = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".cache/peregrine/scratch")
        .join(format!("query-publication-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let file = File {
        path: root.join("host.org"),
        root,
    };
    let member_path = file.root.join("member.org");
    let host = "* Start\nreturn body\n* Results\n#+BEGIN: pere-query :scope \".\" :entries files :query \"(contains GROUPS \\\"C14\\\")\" :format include\n#+END:\n* Peer\npeer body\n";
    let member = "* COMMENT meta\n:PROPERTIES:\n:GROUPS: C14\n:END:\n* Member\nneedle old\n";
    fs::write(&file.path, host).unwrap();
    fs::write(&member_path, member).unwrap();
    let mut nav = file.nav();
    let resource = nav.app.buffer.resource().clone();
    let runtime = nav.app.buffer.runtime().clone();
    let results = nav.app.source.find("* Results").unwrap();
    nav.app
        .folded
        .set(results, Some(crate::folds::Fold::Subtree));
    nav.app.synchronize_buffer_state();
    nav.app.reflow(100, 30);
    nav.app.select_line_for_stage(2);
    let returning = nav.app.current_mark().unwrap();
    nav.app.start_search(1);
    nav.app.search_mut().unwrap().query = "needle".into();
    nav.app.search_mut().unwrap().input_cursor = 6;
    nav.app.refresh_search();
    nav.app.wait_for_search_work();
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(8),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    fs::write(&member_path, member.replace("needle old", "needle updated")).unwrap();
    assert_eq!(nav.request_mode_update(), RequestUpdate::Queued);
    let pending = loop {
        if let Some(Visit::Pending(pending)) = nav.poll_mode_update(100, 30) {
            break pending;
        }
        std::thread::yield_now();
    };
    let opened = result(&pending).unwrap();
    let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
        panic!("document peer");
    };
    let peer_heading = peer
        .app
        .outline
        .iter()
        .find(|node| node.path == "Peer")
        .unwrap()
        .offset;
    peer.app
        .folded
        .set(peer_heading, Some(crate::folds::Fold::Subtree));
    peer.app.synchronize_buffer_state();
    assert!(!nav.finish_reload(*pending.reload.unwrap(), opened));
    // The provider emits once and waits for ack; generic ready retention
    // retries current peer state without a second dependency evaluation.
    let pending = provider_pending(&mut nav);
    assert!(finish(&mut nav, pending));
    assert!(nav.app.source.contains("needle updated"));
    assert!(Arc::ptr_eq(&resource, nav.app.buffer.resource()));
    assert!(runtime.same(nav.app.buffer.runtime()));
    assert_eq!(nav.app.search().unwrap().query, "needle");
    nav.app.cancel_search();
    crate::tui::tests::support::settle_document_search(&mut nav.app);
    assert_eq!(
        nav.app.current_mark().unwrap().source_line,
        returning.source_line
    );
    assert!(nav.app.folded.contains(&results));
    let peer_heading = nav
        .app
        .outline
        .iter()
        .find(|node| node.path == "Peer")
        .unwrap()
        .offset;
    assert!(nav.app.folded.contains(&peer_heading));
    let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
        panic!("document peer");
    };
    assert!(runtime.same(peer.app.buffer.runtime()));
    assert!(peer.app.source.contains("needle updated"));
}
#[test]
fn query_refresh_rejected_and_cancelled_disk_reload_keep_installed_host() {
    use crate::document::mode::runtime::RequestUpdate;
    let root = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".cache/peregrine/scratch")
        .join(format!("query-reload-retirement-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let file = File {
        path: root.join("host.org"),
        root,
    };
    let member_path = file.root.join("member.org");
    let text = "* Start\noriginal host\n#+BEGIN: pere-query :scope \".\" :entries files :query \"(contains GROUPS \\\"C14\\\")\" :format table :columns \"@title\"\n#+END:\n* End\nend body\n";
    let member =
        "#+title: Original member\n* COMMENT meta\n:PROPERTIES:\n:GROUPS: C14\n:END:\n* Content\n";
    fs::write(&file.path, text).unwrap();
    fs::write(&member_path, member).unwrap();
    let mut nav = file.nav();
    let resource = nav.app.buffer.resource().clone();
    let runtime = nav.app.buffer.runtime().clone();
    fs::write(
        &file.path,
        text.replace("original host", "uninstalled disk host"),
    )
    .unwrap();
    let cancelled = pending(&mut nav);
    drop(cancelled); // Cancellation cannot mint a ticket on the old runtime.
    assert!(runtime.same(nav.app.buffer.runtime()));
    let rejected = pending(&mut nav);
    let opened = result(&rejected).unwrap();
    nav.app.select_line_for_stage(2);
    assert!(!nav.finish_reload(*rejected.reload.unwrap(), opened));
    fs::write(
        &member_path,
        member.replace("Original member", "Updated member"),
    )
    .unwrap();
    assert_eq!(nav.request_mode_update(), RequestUpdate::Queued);
    let ready = loop {
        if let Some(Visit::Pending(pending)) = nav.poll_mode_update(100, 30) {
            break pending;
        }
        std::thread::yield_now();
    };
    assert!(finish(&mut nav, ready));
    assert!(nav.app.source.contains("Updated member"));
    assert!(nav.app.source.contains("original host"));
    assert!(!nav.app.source.contains("uninstalled disk host"));
    assert!(Arc::ptr_eq(&resource, nav.app.buffer.resource()));
    assert!(runtime.same(nav.app.buffer.runtime()));
    let accepted = pending(&mut nav);
    assert!(finish(&mut nav, accepted));
    assert!(!runtime.same(nav.app.buffer.runtime()));
    assert!(nav.app.source.contains("uninstalled disk host"));
}

#[test]
fn mode_provider_updates_shared_host_and_managed_peers_without_feature_fields() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let file = File::new(
        "provider-peers.org",
        "* Alpha\nalpha body\n* Beta\nbeta body\n",
    );
    let (mut nav, fixture) = provider_nav(&file);
    let resource = nav.app.buffer.resource().clone();
    let runtime = nav.app.buffer.runtime().clone();
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    nav.app.select_line_for_stage(4);
    let ticket = fixture.generation();
    fixture.send(
        ticket,
        Ok(effect(
            &nav,
            "preamble\n* Alpha\nalpha body\n* Beta\nbeta body\n",
        )),
    );
    let pending = provider_pending(&mut nav);
    assert!(finish(&mut nav, pending));
    assert!(Arc::ptr_eq(&resource, nav.app.buffer.resource()));
    assert!(runtime.same(nav.app.buffer.runtime()));
    assert_eq!(nav.app.current_mark().unwrap().source_line, 5);
    let Buffer::Document(peer) = &nav.attached_window_mut(reference).unwrap().view else {
        panic!("document peer");
    };
    assert!(runtime.same(peer.app.buffer.runtime()));
    assert!(peer.app.source.starts_with("preamble"));
    assert_eq!(
        fixture.suspended.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}
#[test]
fn one_shot_content_retries_changed_peer_and_reports_error_once() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let file = File::new(
        "provider-retry.org",
        "* Alpha\nalpha body\n* Beta\nbeta body\n",
    );
    let (mut nav, fixture) = provider_nav(&file);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(7),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let ticket = fixture.generation();
    fixture.send(
        ticket,
        Ok(effect(&nav, "* Alpha\nchanged body\n* Beta\nbeta body\n")),
    );
    let pending = provider_pending(&mut nav);
    let prepared = result(&pending).unwrap();
    let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
        panic!("document peer")
    };
    peer.app.select_line_for_stage(4);
    let point = peer.app.current_mark().unwrap();
    assert!(!nav.finish_reload(*pending.reload.unwrap(), prepared));
    assert!(nav.app.source.contains("alpha body"));
    // No second provider effect: retry the retained immutable content using
    // the peer's current point rather than the obsolete worker capture.
    let retry = provider_pending(&mut nav);
    assert!(finish(&mut nav, retry));
    assert!(nav.app.source.contains("changed body"));
    let Buffer::Document(peer) = &nav.attached_window_mut(reference).unwrap().view else {
        panic!("document peer")
    };
    assert_eq!(
        peer.app.current_mark().unwrap().source_line,
        point.source_line
    );
    assert!(nav.poll_mode_update(100, 30).is_none());
    let failed_ticket = fixture.generation();
    fixture.send(
        failed_ticket,
        Err("Dependency could not be read".to_owned()),
    );
    let failed = provider_pending(&mut nav);
    let failure = result(&failed).err().expect("producer error");
    nav.fail_reload(*failed.reload.unwrap(), failure);
    assert!(nav.poll_mode_update(100, 30).is_none());
    fixture.send(failed_ticket, Err("Duplicate failure".to_owned()));
    assert!(nav.poll_mode_update(100, 30).is_none());
    assert!(nav.app.source.contains("changed body"));
}

#[test]
fn forced_update_rejects_preview_without_consuming_retained_owner_content() {
    use crate::document::mode::runtime::RequestUpdate;
    use crate::tui::FilePicker;
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let file = File::new("provider-preview-ready.org", "* Alpha\nbody\n");
    let (mut nav, fixture) = provider_nav(&file);
    nav.attach_window(
        WindowRef {
            frame: FrameId(0),
            window: WindowId::at(8),
        },
        54,
        12,
    )
    .unwrap();
    fixture.send(
        fixture.generation(),
        Ok(effect(&nav, "* Updated\nnew body\n")),
    );
    let owner = nav.app.buffer.runtime().clone();
    let pending = provider_pending(&mut nav);
    let prepared = result(&pending).unwrap();
    let other = File::new("provider-preview-other.org", "* Other\nother body\n");
    let session = SessionData::with_log(Box::leak(Box::default()));
    let mut picker =
        FilePicker::marked_buffers(&file.path, std::slice::from_ref(&other.path), nav.key());
    picker.show_selection(&mut nav, &session, 30);
    picker.preview.settle(&mut nav);
    let displayed = nav.displayed_identity.as_ref().unwrap().runtime().unwrap();
    assert_ne!(nav.selected_id, Some(displayed.buffer));
    assert_eq!(nav.request_mode_update(), RequestUpdate::Inactive);
    assert!(
        pending
            .reload
            .as_ref()
            .unwrap()
            .update
            .as_ref()
            .unwrap()
            .applicable(&owner)
    );
    assert!(!nav.finish_reload(*pending.reload.unwrap(), prepared));
    let screen = crate::tui::ScreenSize {
        width: 100,
        height: 30,
    };
    let mut dirty = 0;
    assert!(crate::tui::poll_loop_mode_update(&mut nav, &mut dirty, screen).is_none());
    assert_eq!(dirty & crate::tui::frame_state::MODE_UPDATE_DIRTY, 0);
    picker.preview.restore(&mut nav);
    let Some(Visit::Pending(retry)) =
        crate::tui::poll_loop_mode_update(&mut nav, &mut dirty, screen)
    else {
        panic!("restoration must re-arm retained effects")
    };
    assert!(finish(&mut nav, retry));
    assert!(nav.app.source.contains("new body"));
    assert!(nav.poll_mode_update(100, 30).is_none());
}

#[test]
fn ready_content_survives_temporary_primary_display_change() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let file = File::new("provider-buried-ready.org", "* Alpha\nbody\n");
    let (mut nav, fixture) = provider_nav(&file);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(8),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let owner = nav.app.buffer.runtime().clone();
    let saved = nav.location();
    let ticket = fixture.generation();
    fixture.send(ticket, Ok(effect(&nav, "* Updated\nnew body\n")));
    let pending = provider_pending(&mut nav);
    let prepared = result(&pending).unwrap();
    let other = File::new("provider-other-display.org", "* Other\nother body\n");
    let app = App::new("* Other\nother body\n", &other.path, 100, 30);
    let document = app.buffer.prepared_document().clone();
    nav.switch_buffer(
        (other.path.clone(), None),
        Buffer::Document(Box::new(DocumentBuffer::new(app, document))),
        Leave::FORWARD,
    );
    assert!(!nav.finish_reload(*pending.reload.unwrap(), prepared));
    assert!(nav.app.source.contains("other body"));
    let visit = nav.visit(saved, Return::History, 100, 30);
    nav.finish_visit_for_test(visit, 100, 30);
    assert!(owner.same(nav.app.buffer.runtime()));
    let retry = provider_pending(&mut nav);
    assert!(finish(&mut nav, retry));
    assert!(nav.app.source.contains("new body"));
    let Buffer::Document(peer) = &nav.attached_window_mut(reference).unwrap().view else {
        panic!("document peer")
    };
    assert!(peer.app.source.contains("new body"));
    assert!(nav.poll_mode_update(100, 30).is_none());
}

#[test]
fn provider_late_effects_and_changed_peer_state_cannot_replace_current_content() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let file = File::new(
        "provider-stale.org",
        "* Alpha\nalpha body\n* Beta\nbeta body\n",
    );
    let (mut nav, fixture) = provider_nav(&file);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(3),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let older = fixture.generation();
    let newer = fixture.generation();
    fixture.send(newer, Ok(effect(&nav, "* Latest\nnew body\n")));
    let pending = provider_pending(&mut nav);
    assert!(finish(&mut nav, pending));
    fixture.send(older, Ok(effect(&nav, "* Obsolete\nold body\n")));
    assert!(nav.poll_mode_update(100, 30).is_none());
    assert!(nav.app.source.starts_with("* Latest"));
    assert!(
        nav.app
            .echo_message
            .as_ref()
            .unwrap()
            .to_string()
            .starts_with("Background mode update succeeded for buffer provider-stale.org")
    );
    let ticket = fixture.generation();
    fixture.send(ticket, Ok(effect(&nav, "* Next\nnext body\n")));
    let pending = provider_pending(&mut nav);
    nav.attached_windows.remove(&reference);
    assert!(!finish(&mut nav, pending));
    assert!(nav.app.source.starts_with("* Latest"));
    nav.attach_window(reference, 54, 12).unwrap();
    let old_activation = fixture.generation();
    let source = OutlineDocument::from_resource(
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        nav.app.buffer.resource().clone(),
        &file.path,
    )
    .unwrap();
    let fundamental = App::from_document(&source, &file.path, 100, 30);
    nav.exchange_mode(Buffer::Document(Box::new(DocumentBuffer::new(
        fundamental,
        source,
    ))));
    fixture.send(old_activation, Ok(effect(&nav, "* Old activation\n")));
    let next = nav.mode_views.take(&nav.key()).unwrap();
    nav.exchange_mode(next);
    assert!(nav.poll_mode_update(100, 30).is_none());
    assert_eq!(
        fixture.suspended.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        fixture.resumed.load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}
#[test]
fn included_member_navigation_uses_immutable_snapshots_and_member_coordinates() {
    use crate::document::origins::{Mapping, Origins, Run};
    let file = File::new("provider-includes.org", "* Host\n");
    let (mut nav, _) = provider_nav(&file);
    let first = Arc::new(Snapshot {
        path: file.path.parent().unwrap().join("first/member.org"),
        resource: crate::resource::ResourceData::new(b"* First\nfirst body\n".to_vec(), None),
    });
    let second = Arc::new(Snapshot {
        path: file.path.parent().unwrap().join("second/member.org"),
        resource: crate::resource::ResourceData::new(
            "* Second\n:PROPERTIES:\n:ID: member-target\n:END:\nαβ body\n"
                .as_bytes()
                .to_vec(),
            None,
        ),
    });
    let first_text = first.resource.text().unwrap();
    let second_text = second.resource.text().unwrap();
    let text = format!("{first_text}{second_text}");
    let origins = Origins::new(
        &text,
        vec![
            Run {
                prepared: 0..first_text.len(),
                source: first.clone(),
                mapping: Mapping::Copied { start: 0 },
            },
            Run {
                prepared: first_text.len()..text.len(),
                source: second.clone(),
                mapping: Mapping::Copied { start: 0 },
            },
        ],
    )
    .unwrap();
    let content = crate::document::mode::runtime::Content {
        resource: nav.app.buffer.resource().clone(),
        projection: Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Owned(text),
            literals: Literals::default(),
            source_spans: Vec::new(),
            origins: Some(origins),
        },
        diagnostics: Default::default(),
    };
    let document = OutlineDocument::from_content(
        nav.app.buffer.major_mode(),
        &content,
        &file.path,
        nav.app.buffer.runtime(),
    )
    .unwrap();
    nav.app = App::from_document_with_runtime(
        &document,
        &file.path,
        100,
        30,
        nav.app.buffer.runtime().clone(),
    );
    nav.app.select_line_for_stage(7);
    let location = super::super::super::file_location(&nav.app, None, &file.path, None);
    assert_eq!(location.path, second.path);
    assert_eq!(location.mark.source_line, 5);
    assert_eq!(location.mark.heading_offset, None);
    nav.app.point = Some(
        nav.app
            .buffer
            .prepared_document()
            .position(
                nav.app
                    .buffer
                    .prepared_document()
                    .facts()
                    .source_line_offsets[6]
                    + "αβ".len(),
                Affinity::Before,
            )
            .unwrap(),
    );
    let clicked = nav.app.editor_origin().unwrap();
    assert_eq!(clicked.source.path, second.path);
    assert_eq!(clicked.line_column(), (5, 3));
    fs::create_dir_all(first.path.parent().unwrap()).unwrap();
    fs::create_dir_all(second.path.parent().unwrap()).unwrap();
    assert_eq!(
        super::super::super::link_directory(&first.path).unwrap(),
        first.path.parent().unwrap()
    );
    assert_eq!(
        super::super::super::link_directory(&second.path).unwrap(),
        second.path.parent().unwrap()
    );
    // Neither member exists on disk. The named target must be resolved and
    // rendered from the immutable member snapshot, not from a fresh read.
    let target = InitialTarget::Jump(JumpTarget::Id("member-target".to_owned()));
    let job = nav.follow_snapshot_link(
        second.clone(),
        target,
        "id:member-target".to_owned(),
        100,
        30,
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    let opened = loop {
        if let Some(result) = job.poll() {
            break result.unwrap();
        }
        assert!(Instant::now() < deadline, "snapshot open did not finish");
        std::thread::sleep(Duration::from_millis(1));
    };
    let Opened::Document(opened) = opened else {
        panic!("member document expected");
    };
    assert!(Arc::ptr_eq(
        opened.buffer.app.buffer.resource(),
        &second.resource
    ));
    assert_eq!(opened.buffer.app.current_mark().unwrap().source_line, 1);
    assert_eq!(opened.key.0, second.path);
}

#[test]
fn independent_buffers_share_prepared_facts_but_have_distinct_feature_authorities() {
    let file = File::new("provider-independent.org", "* Alpha\nbody\n");
    let resource =
        crate::resource::ResourceData::from_file(fs::read(&file.path).unwrap(), None, &file.path);
    let prepared = OutlineDocument::prepare_resource(
        &crate::document::mode::runtime::test_provider::MODE,
        resource,
        &file.path,
        crate::document::Escapes::Dropped,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    let first = App::from_prepared(&prepared, &file.path, 100, 30);
    let first_provider = crate::document::mode::runtime::test_provider::fixture(&file.path);
    let second = App::from_document(&prepared.document, &file.path, 54, 12);
    let second_provider = crate::document::mode::runtime::test_provider::fixture(&file.path);
    assert!(Arc::ptr_eq(
        first_provider.input.get().unwrap(),
        prepared.document.resource()
    ));
    assert!(Arc::ptr_eq(
        second_provider.input.get().unwrap(),
        prepared.document.resource()
    ));
    assert!(
        first
            .buffer
            .prepared_document()
            .shares_prepared(second.buffer.prepared_document())
    );
    assert!(!first.buffer.runtime().same(second.buffer.runtime()));
    let created = crate::document::mode::runtime::test_provider::created(&file.path);
    let attached = first.attached_view(54, 12, Some(0..first.source.len()));
    let prepared = crate::tui::preparation::spawn_view_update(&attached)
        .recv()
        .unwrap();
    assert_eq!(
        crate::document::mode::runtime::test_provider::created(&file.path),
        created
    );
    assert!(first.buffer.runtime().same(prepared.buffer.runtime()));
    assert!(first.buffer.runtime().same(attached.buffer.runtime()));
    assert!(
        first
            .buffer
            .prepared_document()
            .shares_prepared(attached.buffer.prepared_document())
    );
    let key = ResourceKey(file.path.clone(), None);
    let mut store = BufferStore::default();
    let ordinary = store
        .register(
            Provisional {
                key: key.clone(),
                payload: first,
            },
            &crate::document::mode::runtime::test_provider::MODE,
        )
        .unwrap();
    store
        .set_canonical(ordinary.lease.runtime().buffer)
        .unwrap();
    let indirect = store
        .register(
            Provisional {
                key,
                payload: second,
            },
            &crate::document::mode::runtime::test_provider::MODE,
        )
        .unwrap();
    assert_ne!(
        ordinary.lease.runtime().buffer,
        indirect.lease.runtime().buffer
    );
    assert!(
        !ordinary
            .payload
            .buffer
            .runtime()
            .same(indirect.payload.buffer.runtime())
    );
}

#[test]
fn reload_preserves_distinct_tree_selection_and_preview() {
    let old =
        "Preamble\n* First\nbody\n* Parent A\n** Repeated\na\n* Parent B\n** Repeated\nb\n* Tail\n";
    let file = File::new("tree-selection-preview.org", old);
    let mut nav = file.nav();
    nav.app.enter_tree();
    let tree = nav.app.tree_cache.as_mut().unwrap();
    tree.cursor = 5;
    tree.top = 3;
    tree.state.previewed = Some(3);
    fs::write(&file.path, format!("Expanded preamble\n{old}")).unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    let tree = nav.app.tree_cache.as_ref().unwrap();
    assert_eq!(
        nav.app.outline[tree.projection.node(tree.cursor).unwrap()].path,
        "Parent B / Repeated"
    );
    assert_eq!(
        nav.app.outline[tree.projection.node(tree.state.previewed.unwrap()).unwrap()].path,
        "Parent A / Repeated"
    );
    assert_eq!(tree.cursor - tree.top, 2);
}

#[test]
fn reload_falls_back_to_old_offset_for_unmatched_tree_nodes() {
    let file = File::new("tree-unmatched.org", "* A\n* Duplicate\n* Duplicate\n");
    let mut nav = file.nav();
    nav.app.enter_tree();
    let tree = nav.app.tree_cache.as_mut().unwrap();
    tree.cursor = 2;
    tree.state.previewed = Some(2);
    let offset = tree.offsets[2];
    fs::write(&file.path, "* Inserted\n* A\n* Duplicate\n").unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    let tree = nav.app.tree_cache.as_ref().unwrap();
    let fallback = tree
        .offsets
        .partition_point(|candidate| *candidate <= offset)
        .saturating_sub(1);
    assert_eq!(tree.cursor, fallback);
    assert_eq!(tree.state.previewed, Some(fallback));
}

#[test]
fn reload_retains_window_display_settings() {
    use crate::tui::window;
    let file = File::new("window-settings.org", "* First\nbody\n* Second\n");
    let mut nav = file.nav();
    nav.app.source_layout = crate::tui::line_wrap::Defaults {
        style: crate::tui::line_wrap::Style::Off,
    };
    nav.app.link_preview_space = window::LinkPreviewSpace::Below;
    nav.app.link_preview_covered = true;
    nav.app.link_preview_min_columns = 77;
    nav.app.recenter = crate::tui::RecenterCycle::advanced();
    nav.app.tree_share = window::TreeShare::new(20, 100);
    nav.app.pointer_tree = Some(true);
    nav.app.companion_preview = true;
    nav.app.picker_rows = Some(3);
    nav.app.picker_contents_only = false;
    fs::write(&file.path, "* First\nchanged\n* Second\n").unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert_eq!(
        nav.app.source_layout,
        crate::tui::line_wrap::Defaults {
            style: crate::tui::line_wrap::Style::Off
        }
    );
    assert_eq!(nav.app.link_preview_space, window::LinkPreviewSpace::Below);
    assert!(nav.app.link_preview_covered);
    assert_eq!(nav.app.link_preview_min_columns, 77);
    assert_eq!(nav.app.recenter, crate::tui::RecenterCycle::default());
    assert_eq!(nav.app.tree_share, window::TreeShare::new(20, 100));
    assert_eq!(nav.app.pointer_tree, Some(true));
    assert!(nav.app.companion_preview);
    assert_eq!(nav.app.picker_rows, Some(3));
    assert!(!nav.app.picker_contents_only);
}

#[test]
fn reload_rejects_changed_tree_preview_and_window_settings() {
    for changed in ["preview", "settings"] {
        let file = File::new(
            &format!("pending-{changed}.org"),
            "* Alpha\n* Beta\n* Gamma\n",
        );
        let mut nav = file.nav();
        nav.app.enter_tree();
        nav.app.tree_cache.as_mut().unwrap().state.previewed = Some(0);
        fs::write(&file.path, "* Inserted\n* Alpha\n* Beta\n* Gamma\n").unwrap();
        let reload = pending(&mut nav);
        let opened = result(&reload).unwrap();
        if changed == "preview" {
            nav.app.tree_cache.as_mut().unwrap().state.previewed = Some(1);
        } else {
            nav.app.pointer_tree = Some(true);
        }
        assert!(
            !nav.finish_reload(*reload.reload.unwrap(), opened),
            "{changed}"
        );
    }
}

#[test]
fn background_reload_preserves_recenter_cycle() {
    let file = File::new("background-recenter.org", "* First\nbody\n");
    let (mut nav, fixture) = provider_nav(&file);
    nav.app.recenter = crate::tui::RecenterCycle::advanced();
    fixture.send(
        fixture.generation(),
        Ok(effect(&nav, "* First\nchanged body\n")),
    );
    let reload = provider_pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert_ne!(nav.app.recenter, crate::tui::RecenterCycle::default());
}

#[test]
fn reload_follows_the_files_fill_column_and_keeps_an_override() {
    let body = format!("* Head\n{}\n", "alpha ".repeat(60));
    let file = File::new(
        "local-fill.org",
        &format!("# -*- fill-column: 50 -*-\n{body}"),
    );
    let mut nav = file.nav();
    assert_eq!(nav.app.paragraph_layout.fill_column(), 50);
    fs::write(&file.path, format!("# -*- fill-column: 60 -*-\n{body}")).unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert_eq!(nav.app.paragraph_layout.fill_column(), 60);
    nav.app.buffer.shared_state().set_fill_column(Some(70));
    nav.app.refresh_buffer_state();
    fs::write(&file.path, format!("# -*- fill-column: 40 -*-\n{body}")).unwrap();
    let reload = pending(&mut nav);
    assert!(finish(&mut nav, reload));
    assert_eq!(nav.app.paragraph_layout.fill_column(), 70);
    nav.app.buffer.shared_state().set_fill_column(None);
    nav.app.refresh_buffer_state();
    assert_eq!(nav.app.paragraph_layout.fill_column(), 40);
}
