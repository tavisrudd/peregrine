use super::super::mark_picker::spawn_full_mark_view;
use crate::document::mode::{Document, MARKDOWN_MODE, ORG_MODE};
use crate::document::{Escapes, MarkdownDocument, prepared_text::Projection};
use crate::test_fixtures::{REGION_CARD, key as press, poll_until, replace_preserving_mtime};
use crate::tui::buffer::{BufferMarks, CommandEffects, SelectedView};
use crate::tui::keymap::Command;
use crate::tui::keymap::registry::{DerivedMode, registered_mode_keymap_with};
use crate::tui::tests::support as appearance;
use crate::tui::tests::support::file_link;
fn test_panel_layout(screen: crate::tui::ScreenSize) -> crate::tui::window::FrameLayout {
    use crate::tui::window::{CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy};

    FrameLayout::single(
        screen,
        PanelRequest {
            active: true,
            rows: ResponsivePolicy::candidate_rows(screen.height, CandidateCapacity::HalfFrame),
        },
        1,
    )
}

use super::*;
use crate::tui::preview::PreviewOptions;
use crate::tui::search_ui::SearchSelection;
use crate::tui::window::{FrameId, WindowId, WindowRef};
use crate::tui::{
    file_link_target,
    file_picker::FilePicker,
    mark_picker::{Action as MarkPickerAction, open_mark_picker, preview_mark},
    message_log::{self, EchoKind, MessageLog},
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use pere_syntax::prog::TEXT_MODE;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const WIDTH: usize = 80;
const HEIGHT: usize = 24;

#[test]
fn entry_loan_follows_the_provider_and_preserves_the_inactive_shell() {
    use crate::directory::DirectorySource;
    use crate::entry_source::{EntryPolicy, EntrySource, OwnedSnapshot};
    use crate::tui::{entry_view::EntryWindow, highlight_excerpt};

    let files = Files::new("entry-loan");
    let source = &DirectorySource {
        highlighter: highlight_excerpt,
    };
    let policy = EntryPolicy::default();
    let entries = EntryWindow::from_snapshot(
        source,
        &crate::mode::DIRECTORY_MODE,
        OwnedSnapshot::new(source.seed(&files.root, policy).unwrap()),
        policy,
        None,
    );
    let mut document = open_document(&files.a);
    document.app.entries = Some(entries);
    let mut buffer = Buffer::Document(Box::new(document));
    assert_eq!(buffer.entry_window().unwrap().root(), files.root);
    let mut source_buffer = Buffer::Source(Box::new(open_source(&files.rust)));
    assert!(source_buffer.entry_window().is_none());

    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    let Buffer::Document(document) = buffer else {
        unreachable!()
    };
    nav.app.entries = document.app.entries;
    assert!(nav.selected_view_mut().entry_window().is_none());
    assert_eq!(nav.app.entries.as_ref().unwrap().root(), files.root);
}

/// A directory with two Org files that link to each other and a Rust
/// file, removed when dropped.
struct Files {
    root: PathBuf,
    a: PathBuf,
    b: PathBuf,
    rust: PathBuf,
}

impl Files {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir()
            .join(format!("pere-nav-{name}-{}", std::process::id()))
            .canonicalize()
            .unwrap_or_else(|_| {
                let root =
                    std::env::temp_dir().join(format!("pere-nav-{name}-{}", std::process::id()));
                fs::create_dir_all(&root).unwrap();
                root.canonicalize().unwrap()
            });
        let mut a = String::from(
            "* Alpha\n:PROPERTIES:\n:ID: alpha-id\n:END:\nalpha body\n** Alpha child\nchild body\n* Beta\n",
        );
        for line in 0..60 {
            a.push_str(&format!("beta paragraph {line}\n\n"));
        }
        a.push_str("* Gamma\n[[file:b.org][to b]]\ngamma body\n");
        fs::write(root.join("a.org"), a).unwrap();
        fs::write(
            root.join("b.org"),
            "* B1\n[[file:a.org::*Gamma][back to gamma]]\nb body\n* B2\nmore\n",
        )
        .unwrap();
        let mut rust = String::from("fn first() {\n");
        for line in 0..80 {
            rust.push_str(&format!("    let item_{line} = {line};\n"));
        }
        rust.push_str("}\nfn second() {}\n");
        fs::write(root.join("code.rs"), rust).unwrap();
        Self {
            a: root.join("a.org"),
            b: root.join("b.org"),
            rust: root.join("code.rs"),
            root,
        }
    }

    /// Switch `nav` to the Rust fixture as a new source buffer.
    fn show_rust(&self, nav: &mut Navigation) {
        nav.switch_buffer(
            (self.rust.clone(), None),
            Buffer::Source(Box::new(open_source(&self.rust))),
            Leave::FORWARD,
        );
    }

    fn folded_beta_navigation(&self) -> (Navigation, usize) {
        let mut nav = navigation_at(&self.a);
        let beta = nav.app.source.find("* Beta").unwrap();
        nav.app.select_heading(beta);
        nav.app.set_fold(Some(true));
        (nav, beta)
    }

    fn split_peer(
        nav: &mut Navigation,
        width: usize,
        height: usize,
    ) -> crate::tui::window::WindowRef {
        use crate::tui::window::{FrameId, WindowId, WindowRef};
        let peer = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(99),
        };
        assert!(nav.split_window(peer, width, height));
        peer
    }
}

/// A link to `path`, optionally with a search spot.
fn link_to(path: &Path, search: Option<&str>) -> FileLink {
    FileLink {
        search: search.map(str::to_owned),
        ..file_link(path)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl DocumentBuffer {
    /// A buffer around `app` with no stage, zoom, fold return or theme
    /// request pending.
    fn bare(app: App, source: Option<OutlineDocument>) -> Self {
        Self {
            app,
            source,
            stage_rx: None,
            partial_zoom: false,
            fold_return: None,
            theme_stage_generation: None,
        }
    }
}

pub(super) fn open_document(path: &Path) -> DocumentBuffer {
    let raw = fs::read_to_string(path).unwrap();
    let document = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &raw, path);
    let app = App::from_document(&document, path, WIDTH, HEIGHT);
    DocumentBuffer::new(app, document)
}

#[test]
fn retained_document_requests_one_theme_stage_and_holds_its_old_rows() {
    use crate::faces::{self, FaceAttributes, Theme};

    let path = Path::new("retained-theme.org");
    let document =
        OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "* Heading\n", path);
    let app = App::from_document(&document, path, WIDTH, HEIGHT);
    let old_generation = app.theme_generation;
    let theme = Theme {
        name: "retained-theme".to_owned(),
        faces: vec![(
            faces::ORG_LEVEL_1,
            FaceAttributes {
                fg: Some(Some([3, 4, 5])),
                ..FaceAttributes::default()
            },
        )],
        ..Theme::default()
    };
    let generation = faces::activate(&[&theme]);
    assert_ne!(old_generation, generation);
    let mut buffer = Buffer::Document(Box::new(DocumentBuffer::new(app, document)));
    assert!(!buffer.geometry_pending());
    buffer.poll_geometry(std::time::Duration::ZERO);
    assert!(
        buffer.geometry_pending(),
        "old rows wait for the themed stage"
    );
    let Buffer::Document(document) = &buffer else {
        unreachable!()
    };
    assert_eq!(document.theme_stage_generation, Some(generation));
    assert_eq!(document.app.theme_generation, old_generation);
    faces::activate(&[]);
}

#[test]
fn failed_retained_theme_stage_is_not_restarted_at_the_same_generation() {
    use crate::faces::{self, FaceAttributes, Theme};

    let path = Path::new("failed-retained-theme.org");
    let document =
        OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "* Heading\n", path);
    let app = App::from_document(&document, path, WIDTH, HEIGHT);
    let theme = Theme {
        name: "failed-retained-theme".to_owned(),
        faces: vec![(
            faces::ORG_LEVEL_1,
            FaceAttributes {
                fg: Some(Some([6, 7, 8])),
                ..FaceAttributes::default()
            },
        )],
        ..Theme::default()
    };
    let generation = faces::activate(&[&theme]);
    let (sender, receiver) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    drop(sender);
    let mut document = DocumentBuffer::new(app, document);
    document.stage_rx = Some(receiver.into());
    document.theme_stage_generation = Some(generation);
    let mut buffer = Buffer::Document(Box::new(document));
    assert!(buffer.geometry_pending());
    assert!(
        buffer.poll_geometry(std::time::Duration::ZERO),
        "failed stage reports its existing notice"
    );
    assert!(!buffer.geometry_pending());
    assert!(!buffer.poll_geometry(std::time::Duration::ZERO));
    let Buffer::Document(document) = &buffer else {
        unreachable!()
    };
    assert!(document.stage_rx.is_none());
    assert_eq!(document.theme_stage_generation, Some(generation));
    faces::activate(&[]);
}

pub(super) fn navigation_at(path: &Path) -> Navigation {
    let document = open_document(path);
    let mut nav = Navigation::new(document.app, None, false, path.to_owned());
    nav.switched_source = document.source;
    nav
}

#[test]
fn parked_file_resource_comes_from_the_requested_displayed_window() {
    use super::super::window::{FrameId, WindowId, WindowRef};

    let files = Files::new("parked-monitor-resource");
    let mut nav = navigation_at(&files.a);
    let parked = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(parked, 54, 12).unwrap();
    let displayed = nav.parked_view(parked).unwrap().resource_data();

    let watched = nav
        .visible_parked_file_resource(parked)
        .expect("a parked file-backed view is watched");
    assert!(Arc::ptr_eq(&displayed, &watched));
    assert!(
        nav.visible_parked_file_resource(WindowRef {
            frame: FrameId(1),
            window: parked.window,
        })
        .is_none()
    );
    assert!(
        nav.visible_parked_file_resource(WindowRef {
            frame: parked.frame,
            window: WindowId::at(3),
        })
        .is_none()
    );
}

#[test]
fn file_monitor_resource_filter_excludes_memory_and_generated_modes() {
    let files = Files::new("monitor-resource-filter");
    let memory = crate::resource::ResourceData::new(b"* Memory\n".to_vec(), None);
    let generated_mode_resource =
        crate::resource::ResourceData::from_file(fs::read(&files.a).unwrap(), None, &files.a);

    assert!(file_resource_for_mode(memory, &crate::document::mode::ORG_MODE).is_none());
    assert!(file_resource_for_mode(generated_mode_resource, &crate::mode::SPECIAL_MODE,).is_none());
}

#[cfg(not(target_os = "wasi"))]
#[test]
fn retained_buffers_do_not_participate_in_idle_readiness() {
    const CASE: &str = "PERE_TEST_RETAINED_WAIT_COVERAGE";
    if std::env::var_os(CASE).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tui::navigation::tests::retained_buffers_do_not_participate_in_idle_readiness",
                "--nocapture",
            ])
            .env(CASE, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let files = Files::new("wait-coverage");
    let mut nav = navigation_at(&files.a);
    let document = open_document(&files.b);
    nav.buffers.bury(
        (files.b.clone(), None),
        Buffer::Document(Box::new(document)),
    );
    crate::tui::key_input::assert_rearmed_wait_for_test();
    nav.mode_views = std::mem::take(&mut nav.buffers);
    crate::tui::key_input::assert_rearmed_wait_for_test();
    nav.mode_views = BufferList::default();
    let log = message_log::MessageLog::default();
    let snapshot =
        crate::document::prepared_text::Projection::plain("* Statistics\nFrozen result\n".into());
    let mut session = SessionData::with_log(&log);
    let snapshot = std::sync::Arc::new(snapshot);
    session.interaction_statistics = Some((1, &snapshot));
    nav.open_generated(
        Path::new(crate::mode::INTERACTION_STATS_PATH),
        &session,
        WIDTH,
        HEIGHT,
    );
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    crate::tui::key_input::assert_rearmed_wait_for_test();
    let visit = nav.bury_buffer(WIDTH, HEIGHT).expect("return to document");
    finish_pending_visit(&mut nav, visit);
    crate::tui::key_input::assert_rearmed_wait_for_test();
    let visit = nav
        .step_buffer(true, None, &session, WIDTH, HEIGHT)
        .expect("retained statistics");
    finish_pending_visit(&mut nav, visit);
    assert_eq!(
        nav.current_path,
        Path::new(crate::mode::INTERACTION_STATS_PATH)
    );
    let visit = nav
        .kill_buffer(&session, WIDTH, HEIGHT)
        .expect("return after closing statistics");
    finish_pending_visit(&mut nav, visit);
    crate::tui::key_input::assert_rearmed_wait_for_test();
}

#[test]
fn split_restores_visible_folded_heading_without_mutating_shared_folds() {
    for (width, height) in [(WIDTH / 2, HEIGHT), (WIDTH, HEIGHT / 2)] {
        let files = Files::new("split-folded-heading");
        let (mut nav, beta) = files.folded_beta_navigation();
        let mark = nav.app.current_mark().unwrap();
        nav.app.push_mark(mark.clone());
        let marks = nav.app.buffer.marks().snapshot();
        let folds = nav.app.buffer.shared_state().search_snapshot().1;
        assert!(folds.contains(&beta));
        let peer = Files::split_peer(&mut nav, width, height);
        let Buffer::Document(peer) = nav.parked_view(peer).unwrap() else {
            panic!("document peer");
        };
        assert_eq!(nav.app.buffer.shared_state().search_snapshot().1, folds);
        assert_eq!(nav.app.folded, folds);
        assert_eq!(peer.app.folded, folds);
        assert_eq!(
            peer.app.current_mark().unwrap().source_line,
            mark.source_line
        );
        assert_eq!(nav.app.buffer.marks().snapshot(), marks);
    }
}

#[test]
fn window_restore_keeps_peer_fold_edits_and_independent_positions() {
    let files = Files::new("restore-peer-folds");
    let (mut nav, beta) = files.folded_beta_navigation();
    let origin = nav.selected;
    let origin_mark = nav.app.current_mark().unwrap();
    let origin_top = nav.app.top;
    let peer = Files::split_peer(&mut nav, WIDTH, HEIGHT);
    assert!(nav.select_parked(peer));
    nav.app.select_heading(0);
    nav.app.set_fold(Some(true));
    let peer_mark = nav.app.current_mark().unwrap();
    let folds = nav.app.buffer.shared_state().search_snapshot().1;
    assert!(folds.contains(&0) && folds.contains(&beta));
    assert!(nav.select_parked(origin));
    nav.app.reflow(WIDTH, HEIGHT);
    assert_eq!(nav.app.folded, folds);
    assert_eq!(
        nav.app.current_mark().unwrap().source_line,
        origin_mark.source_line
    );
    assert_eq!(nav.app.top, origin_top);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert_eq!(nav.app.folded, folds);
    assert_eq!(
        nav.app.current_mark().unwrap().source_line,
        origin_mark.source_line
    );
    assert_eq!(nav.app.top, origin_top);
    assert!(nav.select_parked(peer));
    assert_eq!(
        nav.app.current_mark().unwrap().source_line,
        peer_mark.source_line
    );
    assert_eq!(nav.app.folded, folds);
}

#[test]
fn explicit_mark_landing_reveals_a_folded_heading() {
    use crate::tui::buffer::LandOnMark;
    let files = Files::new("mark-jump-reveals");
    let (mut nav, beta) = files.folded_beta_navigation();
    let mark = nav.location();
    assert!(nav.app.land_on_mark(&mark));
    assert!(!nav.app.folded.contains(&beta));
}

#[test]
fn attached_document_windows_share_canonical_folds_but_keep_projection_and_search() {
    use crate::tui::window::WindowId;
    let files = Files::new("attached-folds");
    let nav = navigation_at(&files.a);
    let mut wide = nav.document_window(WindowId::at(2), 100, 30, None).unwrap();
    let mut phone = nav.document_window(WindowId::at(3), 54, 12, None).unwrap();
    assert_eq!(wide.runtime, phone.runtime);
    assert_eq!(wide.frame_layout().window, WindowId::at(2));
    assert_eq!(phone.frame_layout().window, WindowId::at(3));
    let beta = nav.app.source.find("* Beta").unwrap();
    wide.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading("Beta".into())))
        .unwrap();
    wide.key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Left,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert!(wide.folded.contains(&beta));
    phone.reflow(54, 12);
    assert!(phone.folded.contains(&beta));
    let phone_point = phone.current_mark().unwrap();
    wide.apply_initial_target(&InitialTarget::Jump(JumpTarget::Heading("Alpha".into())))
        .unwrap();
    wide.zoom_content().unwrap();
    assert!(wide.narrow_range.is_some());
    assert!(phone.narrow_range.is_none());
    phone.start_search(1);
    phone.edit_search(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('g'),
        crossterm::event::KeyModifiers::NONE,
    ));
    assert!(wide.search().is_none());
    assert_eq!(phone.search().unwrap().query, "g");
    phone.cancel_search();
    assert!(wide.narrow_range.is_some());
    assert!(phone.narrow_range.is_none());
    assert_eq!(
        phone.current_mark().unwrap().source_line,
        phone_point.source_line
    );
    assert_ne!(wide.width, phone.width);
    // The real asynchronous view-update/adoption retains the same authority.
    let next = super::super::spawn_view_update(&wide)
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    wide.adopt_stage(next);
    phone.reflow(54, 12);
    assert!(wide.folded.contains(&beta));
    assert!(phone.folded.contains(&beta));
    assert!(wide.narrow_range.is_some());
    assert!(phone.narrow_range.is_none());
    assert!(std::sync::Arc::ptr_eq(
        wide.buffer.resource(),
        phone.buffer.resource()
    ));
}

#[test]
fn mark_handle_transfer_preserves_attached_peer_and_fresh_reload_separates_it() {
    let path = Path::new("shared-marks.org");
    let mut original = App::new("* Alpha\nBody\n", path, 80, 24);
    let mark = original.current_mark().unwrap();
    let peer = original.attached_view(54, 12, None);
    original.buffer.marks().push(mark.clone());
    assert!(peer.buffer.marks().shares_storage(original.buffer.marks()));
    assert!(peer.buffer.marks().matches(&vec![mark.clone()].into()));

    let mut replacement = App::new("* Alpha\nBody\n", path, 80, 24);
    replacement.buffer.transfer_marks_from(&mut original.buffer);
    assert!(
        replacement
            .buffer
            .marks()
            .shares_storage(peer.buffer.marks())
    );
    assert!(!original.buffer.marks().shares_storage(peer.buffer.marks()));
    assert!(original.buffer.marks().is_empty());
    assert!(
        replacement
            .buffer
            .marks()
            .matches(&vec![mark.clone()].into())
    );

    replacement.buffer.install_fresh_marks(vec![mark.clone()]);
    assert!(
        !replacement
            .buffer
            .marks()
            .shares_storage(peer.buffer.marks())
    );
    replacement.buffer.marks().clear();
    assert!(peer.buffer.marks().matches(&vec![mark].into()));
}

#[test]
fn stale_attached_window_merges_only_its_own_fold_and_drawer_edits() {
    let files = Files::new("attached-stale-edits");
    let nav = navigation_at(&files.a);
    let mut first = nav
        .document_window(super::super::window::WindowId::at(2), 100, 30, None)
        .unwrap();
    let mut stale = nav
        .document_window(super::super::window::WindowId::at(3), 54, 12, None)
        .unwrap();
    let beta = nav.app.source.find("* Beta").unwrap();
    first.folded.insert(0);
    first.show_drawers.toggle();
    first.reflow(100, 30);
    stale.folded.insert(beta);
    stale.reflow(54, 12);
    first.reflow(100, 30);
    assert!(first.folded.contains(&0));
    assert!(first.folded.contains(&beta));
    assert!(stale.folded.contains(&0));
    assert!(stale.folded.contains(&beta));
    assert_eq!(first.show_drawers, stale.show_drawers);
    assert_ne!(first.show_drawers, nav.app.show_drawers);
}

#[test]
fn attached_partial_stage_keeps_other_windows_canonical_fold_offsets() {
    let files = Files::new("attached-partial");
    let nav = navigation_at(&files.a);
    let beta = nav.app.source.find("* Beta").unwrap();
    let mut whole = nav
        .document_window(super::super::window::WindowId::at(2), 100, 30, None)
        .unwrap();
    let mut partial = nav
        .document_window(
            super::super::window::WindowId::at(3),
            54,
            12,
            Some(beta..nav.app.source.len()),
        )
        .unwrap();
    whole.folded.insert(0);
    whole.reflow(100, 30);
    partial.folded.insert(0);
    partial.reflow(54, 12);
    whole.reflow(100, 30);
    assert!(whole.folded.contains(&0));
    assert!(whole.folded.contains(&beta));
    assert_eq!(partial.source_byte_base, beta);
    let next = spawn_full_mark_view(
        nav.app.buffer.prepared_document().clone(),
        files.a.clone(),
        54,
        12,
    )
    .recv_timeout(Duration::from_secs(5))
    .unwrap();
    partial.adopt_stage(next);
    assert_eq!(partial.source_byte_base, 0);
    assert!(partial.folded.contains(&0));
    assert!(partial.folded.contains(&beta));
    assert!(
        !partial
            .view
            .view
            .plain_rows()
            .any(|row| row.contains("alpha body"))
    );
    whole.reflow(100, 30);
    assert!(whole.folded.contains(&0));
    assert!(whole.folded.contains(&beta));
}

#[test]
fn partial_stage_does_not_restore_another_windows_opened_startup_fold() {
    let files = Files::new("attached-startup-open");
    fs::write(
        &files.a,
        "#+STARTUP: overview\n* Alpha\nalpha body\n* Beta\nbeta body\n",
    )
    .unwrap();
    let nav = navigation_at(&files.a);
    let beta = nav.app.source.find("* Beta").unwrap();
    let mut whole = nav
        .document_window(super::super::window::WindowId::at(2), 100, 30, None)
        .unwrap();
    let mut partial = nav
        .document_window(super::super::window::WindowId::at(3), 54, 12, Some(0..beta))
        .unwrap();
    assert!(whole.folded.contains(&beta));
    whole.folded.remove(&beta);
    whole.reflow(100, 30);
    assert!(!whole.folded.contains(&beta));
    let next = spawn_full_mark_view(
        nav.app.buffer.prepared_document().clone(),
        files.a.clone(),
        54,
        12,
    )
    .recv_timeout(Duration::from_secs(5))
    .unwrap();
    assert!(next.folded.contains(&beta));
    partial.adopt_stage(next);
    assert!(!partial.folded.contains(&beta));
    assert!(
        partial
            .view
            .view
            .plain_rows()
            .any(|row| row.contains("beta body"))
    );
    whole.reflow(100, 30);
    assert!(!whole.folded.contains(&beta));
}

#[test]
fn managed_view_survives_provider_eviction_and_returns_under_same_buffer() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("managed-retention");
    let mut nav = navigation_at(&files.a);
    let independent = App::from_document(nav.app.buffer.prepared_document(), &files.a, 54, 12);
    assert!(!nav.app.buffer.shares_authorities(&independent.buffer));
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(document) = &mut peer.view else {
        panic!("document peer");
    };
    arrange_a(&mut document.app);
    document.app.tree_cache = Some(document.app.build_tree());
    document.app.tree_cache.as_mut().unwrap().state.shown = true;
    document.app.start_search(1);
    document.app.search_mut().unwrap().query = "beta paragraph 30".to_owned();
    document.app.refresh_search();
    let peer_state = document_state(&document.app);
    let peer_mark = document.app.current_mark();
    let peer_tree = document.app.tree_cache.as_ref().map(|tree| {
        (
            tree.cursor,
            tree.top,
            tree.state.shown,
            tree.state.origin.clone(),
        )
    });
    let id = nav.selected_id.unwrap();
    let old_runtime = nav.primary.runtime.unwrap();
    nav.app.push_mark(nav.app.current_mark().unwrap());
    let link = file_link(files.b.clone());
    nav.follow_now(&link).unwrap();
    let key = (files.a.clone(), None);
    drop(nav.buffers.take(&key));
    assert!(nav.store.validate(old_runtime).is_err());
    let window = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &mut window.view else {
        panic!("document")
    };
    assert_eq!(
        doc.app.buffer.marks().len(),
        2,
        "explicit and departure pushes retain both origins"
    );

    nav.follow_now(&file_link(files.a.clone())).unwrap();
    assert_eq!(nav.selected_id, Some(id));
    assert_ne!(
        nav.primary.runtime.unwrap(),
        old_runtime,
        "never revive a disposed lease"
    );
    assert!(nav.store.validate(old_runtime).is_err());
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(document) = &peer.view else {
        panic!("surviving document peer");
    };
    assert_eq!(document_state(&document.app), peer_state);
    assert_eq!(document.app.current_mark(), peer_mark);
    assert_eq!(
        document.app.tree_cache.as_ref().map(|tree| (
            tree.cursor,
            tree.top,
            tree.state.shown,
            tree.state.origin.clone()
        )),
        peer_tree
    );
    assert!(nav.app.folded.contains(&0));
    assert_eq!(nav.app.buffer.marks().len(), 2);
    nav.store.kill(id).unwrap();
    assert!(nav.attached_window_mut(reference).is_err());
}

#[test]
fn managed_document_search_cancel_preserves_other_window_edits() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("managed-search-cancel");
    let mut nav = navigation_at(&files.a);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.app.folded.insert(0);
    nav.app.reflow(100, 30);
    nav.attach_window(reference, 54, 12).unwrap();
    nav.app.start_search(1);
    nav.app.search_mut().unwrap().query = "alpha body".to_owned();
    nav.app.refresh_search();
    nav.app.wait_for_search_work();
    assert!(!nav.app.folded.contains(&0));
    let window = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &mut window.view else {
        panic!("document")
    };
    let beta = doc.app.source.find("* Beta").unwrap();
    doc.app.folded.insert(beta);
    doc.app.reflow(54, 12);
    nav.app.cancel_search();
    crate::tui::tests::support::settle_document_search(&mut nav.app);
    assert!(nav.app.folded.contains(&0), "search reveal is undone");
    assert!(nav.app.folded.contains(&beta), "other window edit survives");
}

#[test]
fn managed_pending_search_cancel_preserves_peer_fold_and_drawers() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("managed-staged-search-cancel");
    let text = format!(
        "* Alpha\n{}* Beta\nbeta body\n",
        "alpha body\n".repeat(7000)
    );
    fs::write(&files.a, text).unwrap();
    let mut nav = navigation_at(&files.a);
    nav.app.folded.insert(0);
    nav.app.reflow(100, 30);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    nav.app.start_search(1);
    nav.app.search_mut().unwrap().query = "alpha body".to_owned();
    nav.app.refresh_search();
    assert!(nav.app.search_work_pending());
    let window = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &mut window.view else {
        panic!("document")
    };
    let beta = doc.app.source.find("* Beta").unwrap();
    doc.app.folded.insert(beta);
    doc.app.set_show_drawers(true);
    nav.app.cancel_search();
    crate::tui::tests::support::settle_document_search(&mut nav.app);
    assert!(nav.app.folded.contains(&0));
    assert!(nav.app.folded.contains(&beta));
    assert!(nav.app.show_drawers);
    assert!(nav.app.search_stage.is_none());
    assert!(!super::super::preparation::run_search_stage(
        &mut nav, false
    ));
    assert!(nav.stage_rx.is_none());
}

#[test]
fn managed_queued_search_preserves_peer_changes_and_generic_stage_intent() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("managed-queued-stage-intent");
    fs::write(
        &files.a,
        format!(
            "* Alpha\n{}* Beta\nbeta body\n",
            "alpha body\n".repeat(7000)
        ),
    )
    .unwrap();
    let mut nav = navigation_at(&files.a);
    nav.app.folded.insert(0);
    nav.app.reflow(100, 30);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    nav.app.start_search(1);
    nav.app.search_mut().unwrap().query = "alpha body".to_owned();
    nav.app.refresh_search();
    assert!(nav.app.search_work_pending());
    let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
        panic!("document")
    };
    let beta = peer.app.source.find("* Beta").unwrap();
    peer.app.folded.insert(beta);
    peer.app.set_show_drawers(true);
    nav.app.wait_for_search_work();
    assert!(!nav.app.folded.contains(&0));
    assert!(nav.app.folded.contains(&beta));
    assert!(
        nav.app.show_drawers,
        "queued query does not restore its stale drawer snapshot"
    );
    nav.stage_rx.take();
    // An explicit visibility change is not replaced with the search's
    // reveal ledger merely because native search remains active.
    let mut changed = nav.app.folded.clone();
    changed.insert(0);
    super::super::preparation::stage_view_change(&mut nav, (false, changed, None));
    assert!(nav.app.folded.contains(&0));
    assert!(nav.app.folded.contains(&beta));
    assert!(!nav.app.show_drawers);
    assert!(nav.app.search().is_some());
}

#[test]
fn managed_queued_tree_preview_uses_resolved_peer_state() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("managed-queued-tree-preview");
    let mut nav = navigation_at(&files.a);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let mut planned = nav.app.folded.clone();
    planned.insert(0);
    let plan = nav
        .app
        .plan_stage((nav.app.show_drawers, planned, None), false);
    let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
        panic!("document")
    };
    let beta = peer.app.source.find("* Beta").unwrap();
    peer.app.folded.insert(beta);
    peer.app.set_show_drawers(true);
    super::super::preparation::stage_planned_view_change(&mut nav, plan);
    let preview = nav.app.viewport_preview.as_ref().expect("bounded preview");
    assert!(
        !preview.lines.iter().any(|line| line.contains("beta body")),
        "preview retains peer fold"
    );
    let (drawers, shown) = nav.app.pending_view.as_ref().unwrap();
    assert!(*drawers);
    assert!(
        shown.contains(&beta),
        "pending baseline is refreshed pre-change state"
    );
    assert!(nav.app.folded.contains(&0));
    assert!(nav.app.folded.contains(&beta));
    assert!(nav.app.show_drawers);
}

#[test]
fn managed_failed_stage_does_not_revoke_admitted_or_peer_edits() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("managed-stage-failure");
    let mut nav = navigation_at(&files.a);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let mut folded = nav.app.folded.clone();
    folded.insert(0);
    super::super::preparation::stage_view_change(&mut nav, (false, folded, None));
    // Finish the actual preparation without installing it, then exercise
    // the real disconnected-result recovery route deterministically.
    drop(nav.stage_rx.take().unwrap().recv().unwrap());
    let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
        panic!("document")
    };
    let beta = peer.app.source.find("* Beta").unwrap();
    peer.app.folded.insert(beta);
    peer.app.set_show_drawers(true);
    let (send, receive) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
    nav.stage_rx = Some(receive.into());
    drop(send);
    assert!(matches!(
        nav.stage_rx.as_ref().unwrap().try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    super::super::preparation::failed_view_stage(&mut nav);
    assert!(nav.stage_rx.is_none());
    assert!(nav.app.pending_view.is_none());
    assert!(nav.app.viewport_preview.is_none());
    assert!(nav.app.folded.contains(&0), "command was already admitted");
    assert!(
        nav.app.folded.contains(&beta),
        "peer edit survives failed rendering"
    );
    assert!(nav.app.show_drawers);
    let Buffer::Document(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
        panic!("document")
    };
    peer.app.refresh_buffer_state();
    assert!(peer.app.folded.contains(&0));
    assert!(peer.app.folded.contains(&beta));
    assert!(peer.app.show_drawers);
}

#[test]
fn managed_visibility_plans_after_refreshing_another_windows_folds() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("managed-fold-planning");
    let mut nav = navigation_at(&files.a);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let window = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &mut window.view else {
        panic!("document window")
    };
    doc.app.folded.insert(0);
    doc.app.reflow(54, 12);
    assert!(nav.app.folded.is_empty(), "primary has not refreshed yet");
    super::super::visibility_dispatch::run_fold_depth(
        &mut nav,
        super::super::ViewCommand::FoldLevel(0),
    );
    let window = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &window.view else {
        panic!("document window")
    };
    assert!(doc.app.folded.is_empty());
    assert!(
        doc.app
            .view
            .plain_rows()
            .any(|row| row.contains("alpha body"))
    );
}

#[test]
fn managed_window_rebinds_active_mode_and_keeps_independent_history() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("managed-window-mode");
    let mut nav = navigation_at(&files.a);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let buffer = nav.selected_id;
    let original = nav.primary.runtime.unwrap();
    nav.attached_window_mut(reference)
        .unwrap()
        .state
        .picker_mode_off = true;
    let independent_mark = nav.location();
    nav.attached_window_mut(reference)
        .unwrap()
        .state
        .file_history
        .push(independent_mark);
    assert!(nav.file_history.is_empty());
    let pending = nav.set_major_mode(&pere_syntax::prog::FUNDAMENTAL_MODE, WIDTH, HEIGHT);
    assert!(matches!(pending, Visit::Pending(_)));
    // Cancellation has not admitted another interpretation.
    drop(pending);
    assert_eq!(
        nav.attached_window_mut(reference).unwrap().state.runtime,
        Some(original)
    );
    let visit = nav.set_major_mode(&pere_syntax::prog::FUNDAMENTAL_MODE, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let active = nav.primary.runtime.unwrap();
    assert_ne!(active, original);
    assert_eq!(active.buffer, original.buffer);
    let window = nav.attached_window_mut(reference).unwrap();
    assert_eq!(window.state.selected_id, buffer);
    assert!(window.state.picker_mode_off);
    assert_eq!(window.state.runtime, Some(active));
    assert_eq!(window.state.file_history.len(), 1);
    let Buffer::Source(view) = &window.view else {
        panic!("mode rebind must change the actual view")
    };
    assert_eq!(
        view.buffer.major_mode(),
        &pere_syntax::prog::FUNDAMENTAL_MODE
    );
    assert_eq!(view.frame_layout().window, WindowId::at(2));
    assert_eq!(view.panel_geometry().0, 54);
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let window = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &window.view else {
        panic!("return to the buffer's active Org mode")
    };
    assert_eq!(
        doc.app.buffer.major_mode(),
        &crate::document::mode::ORG_MODE
    );
    assert_eq!(doc.app.frame_layout().window, WindowId::at(2));
    assert_eq!(window.state.file_history.len(), 1);
}

#[test]
fn resource_mode_worker_reloads_changed_bytes_and_keeps_original_stamp() {
    let files = Files::new("resource-mode-reload");
    let mut nav = navigation_at(&files.a);
    let reference = super::super::window::WindowRef {
        frame: super::super::window::FrameId(0),
        window: super::super::window::WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let old_view = Buffer::Document(Box::new(DocumentBuffer::new(
        nav.app.attached_view(WIDTH, HEIGHT, None),
        nav.app.buffer.prepared_document().clone(),
    )));
    let stale = nav
        .store
        .add_interpretation(
            nav.selected_id.unwrap(),
            old_view,
            &crate::document::mode::ORG_MODE,
        )
        .unwrap();
    let stale = nav.admit_provider(Provider::Registered(stale));
    let original = nav.app.buffer.resource().clone();
    let original_runtime = nav.displayed_identity.as_ref().unwrap().runtime().unwrap();
    let replacement = "* Changed\nnew raw bytes\n";
    fs::write(&files.a, replacement).unwrap();
    let changed = original.modified.unwrap() + Duration::from_secs(2);
    fs::OpenOptions::new()
        .write(true)
        .open(&files.a)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(changed))
        .unwrap();
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    assert!(
        matches!(visit, Visit::Pending(_)),
        "source loading still returns a worker job"
    );
    finish_pending_visit(&mut nav, visit);
    let fresh = &nav.source_view.as_ref().unwrap().buffer.resource();
    assert!(!std::sync::Arc::ptr_eq(fresh, &original));
    assert_eq!(fresh.text().unwrap(), replacement);
    assert_eq!(fresh.modified, Some(changed));
    assert_ne!(original.modified, fresh.modified);
    assert!(original.text().unwrap().contains("Alpha"));
    assert_eq!(
        nav.store.availability(original_runtime),
        Ok(super::super::buffer_store::Availability::Ui)
    );
    assert!(!nav.store.resource_applicable(original_runtime));
    assert!(!nav.store.is_active(original_runtime));
    let canonical = nav.store.resource_data(nav.selected_id.unwrap()).unwrap();
    assert!(std::sync::Arc::ptr_eq(&canonical, fresh));
    let key = (files.a.clone(), None);
    nav.buffers.bury(key.clone(), stale);
    let reused = nav
        .reuse(&key)
        .expect("current attached interpretation remains reusable");
    assert_eq!(reused.runtime().unwrap().buffer, original_runtime.buffer);
    assert_eq!(reused.major_mode(), &pere_syntax::prog::FUNDAMENTAL_MODE);
    assert!(Arc::ptr_eq(&reused.resource_data(), &canonical));
    drop(reused);
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(&**nav.app.buffer.prepared_document(), replacement);
    assert!(std::sync::Arc::ptr_eq(
        nav.app.buffer.resource(),
        &canonical
    ));
    assert!(!std::sync::Arc::ptr_eq(
        nav.app.buffer.resource(),
        &original
    ));
}

#[test]
fn resource_indirect_interpretations_share_facts_without_window_or_fold_state() {
    let files = Files::new("resource-indirect");
    let document = Arc::new(super::super::keymap::registry::Registry::default())
        .file_mark_source(&FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: files.a.clone(),
            revision: None,
            mark: Mark {
                exact: None,
                heading_offset: None,
                line_in_heading: 0,
                source_line: 1,
                source_column: 1,
                visual_row: 0,
                screen_offset: 0,
            },
        })
        .unwrap();
    let untouched_clone = document.clone();
    let first = App::from_document(&document, &files.a, WIDTH, HEIGHT);
    let mut second = App::from_document(&untouched_clone, &files.a, 54, 12);
    assert!(std::sync::Arc::ptr_eq(
        first.buffer.resource(),
        second.buffer.resource()
    ));
    assert!(first.source.shares_backing(&second.source));
    assert!(std::sync::Arc::ptr_eq(&first.facts, &second.facts));
    let original = (first.cursor, first.top, first.narrowed_to);
    second.cursor = heading_row(&second, "Beta");
    second.top = second.cursor.saturating_sub(3);
    second.narrowed_to = Some(second.outline[1].offset);
    second.folded.insert(second.outline[0].offset);
    second.start_search(1);
    assert_eq!((first.cursor, first.top, first.narrowed_to), original);
    assert!(first.search().is_none());
    assert_ne!(first.folded, second.folded);
    let key = ResourceKey(files.a.clone(), None);
    let mut store = BufferStore::default();
    let ordinary = store
        .register(
            Provisional {
                key: key.clone(),
                payload: Buffer::Document(Box::new(DocumentBuffer::new(first, document.clone()))),
            },
            &crate::document::mode::ORG_MODE,
        )
        .unwrap();
    store
        .set_canonical(ordinary.lease.runtime().buffer)
        .unwrap();
    let indirect = store
        .register(
            Provisional {
                key: key.clone(),
                payload: Buffer::Document(Box::new(DocumentBuffer::new(second, document.document))),
            },
            &crate::document::mode::ORG_MODE,
        )
        .unwrap();
    assert_ne!(
        ordinary.lease.runtime().buffer,
        indirect.lease.runtime().buffer
    );
    assert_eq!(store.canonical(&key), Some(ordinary.lease.runtime().buffer));
    assert_eq!(store.resource(indirect.lease.runtime().buffer), Ok(&key));
}

fn drive_startup(
    nav: &mut Navigation,
    inputs: &[PathBuf],
    first: &Path,
    timeout: Duration,
    mut observe: impl FnMut(&mut Navigation, Option<StartupUpdate>),
) {
    let mut startup = StartupBuffers::start(inputs, first);
    let deadline = Instant::now() + timeout;
    loop {
        assert!(Instant::now() < deadline, "startup did not finish");
        let update = startup.poll(nav, WIDTH, HEIGHT);
        let finished = matches!(update, Some(StartupUpdate::Finished(_)));
        observe(nav, update);
        if finished {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn startup_buffers_keep_argument_order_focus_and_existing_state() {
    let files = Files::new("startup-order");
    let markdown = files.root.join("note.md");
    fs::write(&markdown, "# Markdown\nOther content.\n").unwrap();
    let alias = files.root.join("first-alias.org");
    std::os::unix::fs::symlink(&files.a, &alias).unwrap();
    let inputs = [
        alias,
        files.b.clone(),
        files.rust.clone(),
        markdown.clone(),
        files.b.clone(),
        files.a.clone(),
    ];
    let mut nav = navigation_at(&files.a);
    let origin = nav.location();
    let mut picker = FilePicker::marked_buffers(&files.a, &nav.buffer_paths(), nav.key());
    assert_eq!(picker.match_count(), 1);
    drive_startup(
        &mut nav,
        &inputs,
        &files.a,
        Duration::from_secs(10),
        |nav, update| {
            if let Some(update) = update {
                match update {
                    StartupUpdate::Failed(error) => panic!("{error}"),
                    StartupUpdate::Finished(paths) => {
                        assert_eq!(
                            paths,
                            [files.b.clone(), files.rust.clone(), markdown.clone()]
                        );
                        return;
                    }
                    StartupUpdate::Reserved => {
                        assert!(picker.refresh_buffers(&nav.buffer_paths()));
                        assert_eq!(picker.match_count(), 4);
                        assert_eq!(picker.selected_path(), Some(files.a.as_path()));
                    }
                    StartupUpdate::Opened(_) => {}
                }
            }
            assert_eq!(nav.location(), origin);
        },
    );
    assert_eq!(
        nav.buffer_paths(),
        [
            files.a.clone(),
            files.b.clone(),
            files.rust.clone(),
            markdown.clone()
        ]
    );
    assert_eq!(nav.location(), origin);
    assert!(nav.file_history.is_empty());
    for path in [files.b.clone(), files.rust.clone(), markdown] {
        assert!(nav.buffers.contains(&(path, None)));
    }
    assert!(!picker.refresh_buffers(&nav.buffer_paths()));
    assert_eq!(picker.selected_path(), Some(files.a.as_path()));
    let messages = MessageLog::default();
    picker.handle(
        Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        None,
        &mut nav,
        &SessionData::with_log(&messages),
        super::super::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        },
        test_panel_layout(super::super::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        }),
    );
    assert_eq!(picker.selected_path(), Some(files.b.as_path()));
}

#[test]
fn startup_reservations_bound_loading_before_a_switch() {
    let files = Files::new("startup-bound");
    let paths: Vec<_> = (0..MAX_WINDOW_BUFFERS + 2)
        .map(|i| {
            let path = files.root.join(format!("extra-{i:03}.org"));
            fs::write(&path, "* Background\n").unwrap();
            path
        })
        .collect();
    let mut inputs = paths.clone();
    inputs.push(paths[0].clone());
    let mut nav = navigation_at(&files.a);
    let mut notices = Vec::new();
    let mut opened = Vec::new();
    let mut switched = false;
    drive_startup(
        &mut nav,
        &inputs,
        &files.a,
        Duration::from_secs(30),
        |nav, update| {
            if let Some(update) = update {
                match update {
                    StartupUpdate::Failed(message) => {
                        notices.push(message);
                        let saved = nav.window_buffers.get(1).unwrap().clone();
                        let visit = nav.visit(saved, Return::History, WIDTH, HEIGHT);
                        finish_pending_visit(nav, visit);
                        switched = true;
                    }
                    StartupUpdate::Finished(paths) => {
                        assert!(paths.is_empty(), "preserve the excess notice");
                    }
                    StartupUpdate::Reserved => panic!("excess should be reported"),
                    StartupUpdate::Opened(path) => opened.push(path),
                }
            }
        },
    );
    assert!(switched);
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("3 extra file(s) skipped"));
    assert_eq!(opened, paths[..MAX_WINDOW_BUFFERS - 1]);
    let mut expected = vec![paths[0].clone(), files.a.clone()];
    expected.extend_from_slice(&paths[1..MAX_WINDOW_BUFFERS - 1]);
    assert_eq!(nav.buffer_paths(), expected);
    for path in &paths[MAX_WINDOW_BUFFERS - 1..] {
        assert!(!nav.buffers.contains(&(path.clone(), None)));
    }
}

#[test]
fn readiness_owner_idle_polls_allocate_nothing() {
    let files = Files::new("readiness-idle-poll");
    let mut nav = navigation_at(&files.a);
    let mut visit = None;
    let size = crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    };
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            assert!(!nav.poll_initial_source(size).unwrap());
            assert!(nav.poll_startup_buffers(size).is_none());
            assert!(nav.poll_open_job().is_none());
            assert!(nav.poll_visit(&mut visit, size).is_none());
        }
    });
    assert_eq!(allocations, 0, "idle navigation readiness polls");
}

#[test]
fn readiness_consumes_initial_source_and_empty_startup_once() {
    let files = Files::new("readiness-empty-completion");
    let size = crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    };
    let mut initial = Navigation::new_initial(
        std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
        App::new("", &files.rust, WIDTH, HEIGHT),
        None,
        false,
        files.rust.clone(),
        true,
    );
    let (job, sender) = crate::worker::WorkerJob::expired_for_test();
    sender.send(Ok(open_source(&files.rust))).unwrap();
    initial.pending_initial_source = Some(job);
    assert!(initial.poll_initial_source(size).unwrap());
    assert!(initial.source_view.is_some());
    assert!(!initial.poll_initial_source(size).unwrap());

    let mut startup = navigation_at(&files.a);
    startup.startup_buffers = Some(StartupBuffers::start(&[], &files.a));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(StartupUpdate::Finished(paths)) = startup.poll_startup_buffers(size) {
            assert!(paths.is_empty(), "empty argument list has no successes");
            break;
        }
        assert!(Instant::now() < deadline, "empty startup did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(startup.startup_buffers.is_none());
    assert!(startup.poll_startup_buffers(size).is_none());
}

#[test]
fn replacing_latest_open_cancels_the_old_worker_and_returns_only_current_result() {
    let files = Files::new("readiness-open-supersession");
    let mut nav = navigation_at(&files.a);
    let origin = nav.location();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (cancelled_tx, cancelled_rx) = std::sync::mpsc::channel();
    nav.pending_source_open = Some(super::super::async_open::OpenJob::spawn(
        "older".to_owned(),
        "test-old-open",
        move |permit| {
            started_tx.send(()).unwrap();
            while !permit.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            cancelled_tx.send(()).unwrap();
            Err("superseded worker completed late".to_owned())
        },
    ));
    started_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("older worker started");
    nav.pending_source_open = Some(super::super::async_open::OpenJob::spawn(
        "current".to_owned(),
        "test-current-open",
        |_| Err("current failure".to_owned()),
    ));

    let deadline = Instant::now() + Duration::from_secs(3);
    let ready = loop {
        if let Some(ready) = nav.poll_open_job() {
            break ready;
        }
        assert!(Instant::now() < deadline, "current open did not complete");
        std::thread::sleep(Duration::from_millis(1));
    };
    let error = ready.result.err().unwrap();
    assert!(error.contains("current failure"));
    assert!(nav.pending_source_open.is_none());
    assert_eq!(nav.location(), origin, "polling does not install or focus");
    cancelled_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("replacing the slot cancels the older worker");
    assert!(nav.poll_open_job().is_none());
}

#[test]
fn failed_pending_visit_is_published_once_without_changing_origin() {
    let files = Files::new("readiness-visit-failure");
    let mut nav = navigation_at(&files.a);
    let origin = nav.location();
    let (job, sender) = crate::worker::WorkerJob::expired_for_test();
    sender
        .send(Err("fixture visit failure".to_owned()))
        .unwrap();
    let mut pending = Some(PendingVisit {
        origin: None,
        saved: origin.clone(),
        route: Return::History,
        job: job.into(),
        reload: None,
    });
    let size = crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    };

    let update = nav.poll_visit(&mut pending, size).unwrap();
    match update {
        VisitUpdate::ReturnFailed(message) => {
            assert!(message.contains("fixture visit failure"));
        }
        _ => panic!("failed visit should report a return failure"),
    }
    assert!(pending.is_none());
    assert_eq!(nav.location(), origin);
    assert!(nav.poll_visit(&mut pending, size).is_none());
}

#[test]
fn startup_reserved_order_survives_out_of_order_results_and_kills() {
    let files = Files::new("startup-completion");
    let mut nav = navigation_at(&files.a);
    nav.reserve_background(&files.b);
    nav.reserve_background(&files.rust);
    let origin = nav.location();
    let source = SourceView::open(&link_to(&files.rust, None), WIDTH, HEIGHT).unwrap();
    nav.keep_background(&files.rust, Buffer::Source(Box::new(source)));
    nav.keep_background(
        &files.b,
        Buffer::Document(Box::new(open_document(&files.b))),
    );
    assert_eq!(
        nav.buffer_paths(),
        [files.a.clone(), files.b.clone(), files.rust.clone()]
    );
    assert_eq!(nav.location(), origin);
    // Killing a reserved buffer must not resurrect it on completion.
    let key = (files.b.clone(), None);
    nav.forget_killed_buffer(&key);
    nav.keep_background(
        &files.b,
        Buffer::Document(Box::new(open_document(&files.b))),
    );
    assert!(!nav.buffers.contains(&key));
    assert_eq!(nav.buffer_paths(), [files.a.clone(), files.rust.clone()]);
}

#[test]
fn startup_failures_do_not_hide_successes_or_claim_failed_files_opened() {
    let files = Files::new("startup-errors");
    let missing = files.root.join("missing.org");
    let inputs = [missing, files.root.clone(), files.b.clone()];
    let mut nav = navigation_at(&files.a);
    let mut errors = Vec::new();
    drive_startup(
        &mut nav,
        &inputs,
        &files.a,
        Duration::from_secs(10),
        |_nav, update| {
            if let Some(update) = update {
                match update {
                    StartupUpdate::Failed(error) => errors.push(error),
                    StartupUpdate::Finished(paths) => {
                        assert_eq!(paths.as_slice(), std::slice::from_ref(&files.b));
                    }
                    StartupUpdate::Reserved | StartupUpdate::Opened(_) => {}
                }
            }
        },
    );
    assert_eq!(errors.len(), 2);
    assert!(errors[0].contains("missing.org"));
    assert!(errors[1].contains("expected a file"));
    assert_eq!(nav.buffer_paths(), [files.a.clone(), files.b.clone()]);
}

#[test]
fn startup_completion_preserves_full_buffers_and_explicit_zoom() {
    let files = Files::new("startup-completion-state");
    for zoom in [false, true] {
        let mut document = open_document(&files.a);
        document.partial_zoom = zoom;
        document.fold_return = Some(FoldReturn {
            exact: None,
            heading_line: 1,
            point_line: 2,
            visual_row: 1,
            screen_offset: 0,
        });
        if zoom {
            document.app.source = "* Zoomed section\n".into();
        }
        let buffer = Buffer::Document(Box::new(document)).completed(&files.a, WIDTH, HEIGHT);
        let Buffer::Document(document) = buffer else {
            panic!("expected document");
        };
        assert_eq!(document.partial_zoom, zoom);
        assert_eq!(document.fold_return.unwrap().point_line, 2);
        assert!(document.stage_rx.is_none());
    }
}

#[test]
fn startup_partial_document_finishes_rendering_only_when_selected() {
    let files = Files::new("startup-partial");
    fs::write(&files.b, "* Background section\nBody text.\n".repeat(4000)).unwrap();
    let mut nav = navigation_at(&files.a);
    nav.reserve_background(&files.b);
    let target = super::super::preview::Target {
        key: (files.b.clone(), None),
        landing: Landing::Start,
        text: None,
        preparation: None,
        search: None,
    };
    let buffer = Arc::new(super::super::keymap::registry::Registry::default())
        .load_buffer(&WorkerPermit::for_test(), &target, WIDTH, HEIGHT, None)
        .unwrap();
    let Buffer::Document(document) = &buffer else {
        panic!("expected document");
    };
    assert!(document.stage_rx.is_none());
    assert!(document.app.source.len() < document.source.as_ref().unwrap().len());
    nav.keep_background(&files.b, buffer);
    let saved = nav.window_buffers.get(1).unwrap().clone();
    let visit = nav.visit(saved, Return::Step, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    assert!(nav.stage_rx.is_some());
}

#[test]
fn startup_notice_fits_unicode_names_and_sanitizes_controls() {
    let names = [PathBuf::from("目录.org"), PathBuf::from("two.md")];
    assert_eq!(
        startup_notice(&names, 54),
        "other files opened in bg: 目录.org, two.md"
    );
    assert_eq!(
        startup_notice(&names, 34),
        "other files opened in bg: 目录.org"
    );
    assert_eq!(startup_notice(&names, 33), "other files opened in bg");
    assert_eq!(startup_notice(&names, 0), "other files opened in bg");
    let notice = startup_notice(&[PathBuf::from("bad\x1b.org")], 54);
    assert!(!notice.contains('\x1b'));
}

#[test]
fn startup_pending_poll_has_no_allocations() {
    let files = Files::new("startup-idle");
    let mut nav = navigation_at(&files.a);
    let (send, recv) = std::sync::mpsc::channel();
    let mut startup = StartupBuffers {
        planning: Some(WorkerJob::spawn("test-startup-pending", move |_| {
            recv.recv().map_err(|error| error.to_string())
        })),
        queue: VecDeque::new(),
        active: None,
        opened: Vec::new(),
        reported_excess: false,
    };
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(startup.poll(&mut nav, WIDTH, HEIGHT).is_none());
        }
    });
    assert_eq!(allocations, 0);
    send.send(Vec::new()).unwrap();
}

type DocumentState = (
    Vec<usize>,
    usize,
    usize,
    bool,
    Option<usize>,
    Option<String>,
);

fn document_state(app: &App) -> DocumentState {
    let mut folded: Vec<_> = app.folded.iter().map(|(offset, _)| offset).collect();
    folded.sort_unstable();
    (
        folded,
        app.cursor,
        app.top,
        app.show_drawers,
        app.narrowed_to,
        app.search().map(|search| search.query.clone()),
    )
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// Fold Alpha, show drawers, narrow to Beta and scroll inside it.
fn arrange_a(app: &mut App) {
    app.set_fold(Some(true));
    app.key(key(KeyCode::Char('d')));
    let beta = app
        .outline
        .iter()
        .find(|item| item.path == "Beta")
        .unwrap()
        .offset;
    app.select_heading(beta);
    app.zoom_content().unwrap();
    app.move_point(30);
    app.top = app.cursor - 5;
}

fn heading_row(app: &App, title: &str) -> usize {
    let offset = app
        .outline
        .iter()
        .find(|item| item.path == title)
        .unwrap()
        .offset;
    app.view
        .headings
        .iter()
        .find(|heading| heading.offset == offset)
        .unwrap()
        .row
}

fn open_source(path: &Path) -> SourceView {
    let link = FileLink {
        path: path.to_owned(),
        revision: None,
        line: Some(1),
        search: None,
        column: None,
    };
    let mut view = SourceView::open(&link, WIDTH, HEIGHT).unwrap();
    view.wait_for_outline();
    view
}

impl Navigation {
    /// Follow a document link and finish the job that opens it.
    fn follow_now(&mut self, link: &FileLink) -> io::Result<()> {
        let Follow::Open(mut job) = self.follow_document_link(link, WIDTH, HEIGHT) else {
            return Ok(());
        };
        loop {
            let opened = wait_for_opened(&job);
            match self.finish_open(opened, WIDTH, HEIGHT)? {
                Finished::Next(next) => job = next,
                Finished::Done(_) => return Ok(()),
            }
        }
    }
}

fn wait_for_opened(job: &OpenJob) -> Opened {
    poll_until(|| job.poll(), "open job").unwrap()
}

fn source_result(opened: Opened) -> Provider<Box<SourceView>> {
    let Opened::Source(view, _) = opened else {
        panic!("source view")
    };
    view
}

fn wait_for_source(job: &SourceJob) -> Provider<Box<SourceView>> {
    source_result(poll_until(|| job.poll(), "source job").unwrap())
}

fn wait_for_open(job: &OpenJob) -> Provider<Box<SourceView>> {
    source_result(wait_for_opened(job))
}

/// Show a visit that went off the UI thread.
fn finish_pending_visit(nav: &mut Navigation, visit: Visit) {
    match visit {
        Visit::Pending(pending) => {
            let opened = poll_until(|| pending.job.poll(), "visit job").unwrap();
            match opened {
                Opened::FreshSource(prepared) => {
                    let view = nav.checked_fresh_source(*prepared).unwrap();
                    nav.finish_visit(pending.route, view);
                }
                Opened::Source(view, _) => nav.finish_visit(pending.route, view),
                Opened::Document(document) => nav.finish_visit_document(pending.route, *document),
                Opened::RetainedMode(checked) => {
                    let next = nav.finish_retained_mode(*checked, pending.saved, WIDTH, HEIGHT);
                    finish_pending_visit(nav, next);
                }
                _ => panic!("a visit opens a source view or a document"),
            }
        }
        Visit::Shown => {
            if nav.pending_source_open.as_ref().is_some_and(|job| {
                matches!(
                    job.request(),
                    super::super::async_open::OpenRequest::Generated(_)
                )
            }) {
                nav.finish_generated_for_test(WIDTH, HEIGHT);
            }
        }
        Visit::Failed(_, error) => panic!("{error}"),
    }
}

/// A visit whose file cannot be read again: the job fails and the
/// return is settled as the event loop settles it.
fn fail_pending_visit(nav: &mut Navigation, visit: Visit) {
    let Visit::Pending(pending) = visit else {
        panic!("the file is read off the UI thread");
    };
    let error = poll_until(|| pending.job.poll(), "visit job")
        .err()
        .expect("the file is gone");
    let message = pending.failure_message(&error);
    nav.return_failed(pending.saved, pending.route);
    nav.echo(message);
}

#[test]
fn leaving_a_buffer_keeps_distinct_marks_on_one_displayed_row() {
    let files = Files::new("leave-local-marks");
    let (app, first, second) = crate::tui::mark_ring::test_support::same_row_marks("leave.org");
    app.buffer.marks().push(first.clone());
    app.buffer.marks().push(second.clone());
    let marks = app.buffer.marks().clone();
    let mut nav = Navigation::new(app, None, false, PathBuf::from("leave.org"));
    assert!(nav.attached_windows.is_empty());
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let snapshot = marks.snapshot();
    assert_eq!(snapshot, vec![first, second.clone(), second.clone()]);
    assert_eq!(nav.global_marks.snapshot()[0].mark, second);
    assert_eq!(
        nav.global_marks.snapshot().len(),
        1,
        "departure pushes origin, not older history"
    );
}

#[test]
fn a_global_mark_reopens_on_its_line_after_the_file_changed() {
    let files = Files::new("global-rebase");
    let mut nav = navigation_at(&files.a);
    let row = nav.app.view.row_for_line(69).unwrap();
    nav.app.set_point_row(row);
    let saved = nav.location();
    assert_eq!(saved.mark.source_line, 69);
    assert_eq!(nav.app.source.lines().nth(68), Some("beta paragraph 30"));
    // The buffer is gone: another window shows another file and the
    // text on disk gained lines above the mark.
    let mut text = fs::read_to_string(&files.a).unwrap();
    text.insert_str(0, "inserted one\ninserted two\ninserted three\n");
    fs::write(&files.a, text).unwrap();
    let mut nav = navigation_at(&files.b);
    let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let mark = nav.app.current_mark().unwrap();
    assert_eq!(mark.source_line, 72);
    assert_eq!(nav.app.source.lines().nth(71), Some("beta paragraph 30"));
    assert!(mark.exact.is_some());
}

#[test]
fn a_global_mark_on_a_removed_line_lands_on_its_clamped_line() {
    let files = Files::new("global-removed");
    let mut nav = navigation_at(&files.a);
    let row = nav.app.view.row_for_line(69).unwrap();
    nav.app.set_point_row(row);
    let saved = nav.location();
    let text = fs::read_to_string(&files.a)
        .unwrap()
        .replace("beta paragraph 30\n", "beta paragraph thirty\n");
    fs::write(&files.a, text).unwrap();
    let mut nav = navigation_at(&files.b);
    let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let mark = nav.app.current_mark().unwrap();
    // The anchor is gone: no byte is guessed, the saved line is clamped.
    assert_eq!(mark.source_line, 69);
    assert_eq!(mark.source_column, 1);
}

#[test]
fn deleted_complete_org_and_markdown_buffers_return_from_memory() {
    for open_first in [false, true] {
        let files = Files::new(if open_first {
            "deleted-markdown"
        } else {
            "deleted-org"
        });
        let markdown = files.root.join("notes.md");
        let mut markdown_text = String::from("# Notes\nA retained Markdown paragraph.\n");
        for line in 0..40 {
            markdown_text.push_str(&format!("Paragraph {line}.\n"));
        }
        fs::write(&markdown, markdown_text).unwrap();
        let path = if open_first { &markdown } else { &files.a };
        let mut nav = navigation_at(&files.a);
        if open_first {
            nav.follow_now(&link_to(&markdown, None)).unwrap();
            nav.app
                .set_point_row(nav.app.content_range().1.saturating_sub(2));
            nav.app.keep_point_visible();
            nav.app.top = nav.app.cursor.saturating_sub(4);
        } else {
            arrange_a(&mut nav.app);
        }
        let state = document_state(&nav.app);
        nav.follow_now(&link_to(&files.b, None)).unwrap();
        fs::remove_file(path).unwrap();

        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, *path);
        assert_eq!(document_state(&nav.app), state);
        if open_first {
            assert!(nav.app.source.contains("retained Markdown paragraph"));
        } else {
            assert!(nav.app.source.contains("Alpha"));
        }
    }
}

fn wait_receipt(receipt: &SourceReceipt) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !receipt.ready_for_test() {
        assert!(
            Instant::now() < deadline,
            "resume relinquishes its provider"
        );
        std::thread::yield_now();
    }
}

fn source_recovery_fixture(tag: &str, width: usize) -> (Files, Navigation) {
    let files = Files::new(tag);
    let mut nav = navigation_at(&files.a);
    let mut view = open_source(&files.rust);
    view.resize(width, HEIGHT);
    view.set_fold_for_test(0, true);
    view.go_to(83);
    nav.switch_buffer(
        (files.rust.clone(), None),
        Buffer::Source(Box::new(view)),
        Leave::FORWARD,
    );
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    (files, nav)
}

fn checked_out_receipt(nav: &mut Navigation, key: &BufferKey) -> Arc<SourceReceipt> {
    let provider = nav
        .reuse(key)
        .unwrap()
        .map(|buffer| match buffer {
            Buffer::Source(view) => view,
            _ => panic!("source provider"),
        })
        .begin_work()
        .unwrap_or_else(|_| panic!("UI provider"));
    let active = provider
        .runtime()
        .and_then(|runtime| nav.store.active_runtime(runtime.buffer));
    let receipt = SourceReceipt::new(
        nav.registry.clone(),
        provider,
        nav.buffers.returns_pending.clone(),
        active,
    );
    nav.buffers.recovering.push(receipt.clone());
    receipt
}

#[test]
fn cancelled_source_resume_retains_identity_bytes_and_window_before_and_after_readiness() {
    use super::super::async_open::resume_source_with;
    for width in [100, 54] {
        for completed in [false, true] {
            let (files, mut nav) = source_recovery_fixture("cancel-resume", width);
            let key = (files.rust.clone(), None);
            let original = match nav
                .buffers
                .buried
                .iter_mut()
                .find(|entry| entry.key == key)
                .unwrap()
                .buffer
                .payload_mut()
            {
                Buffer::Source(view) => {
                    if completed {
                        view.zoom_to_target(
                            &JumpTarget::Heading("second".into()),
                            &WorkerPermit::for_test(),
                        )
                        .unwrap();
                        view.named_input_command(Command::ToggleTree);
                    }
                    let capture = super::super::source_view::reload::State::capture(view);
                    (
                        view.view_state(),
                        view.mark(),
                        view.buffer.resource().clone(),
                        capture,
                    )
                }
                _ => panic!("source"),
            };
            let receipt = checked_out_receipt(&mut nav, &key);
            let (entered, ready) = mpsc::channel();
            let (release, held) = mpsc::channel();
            let job = resume_source_with(
                receipt.clone(),
                ResumeTarget::Mark(Mark::source(None, 40, 2, 3)),
                move |_, permit| {
                    entered.send(()).unwrap();
                    held.recv().unwrap();
                    permit.check()
                },
            );
            ready.recv_timeout(Duration::from_secs(10)).unwrap();
            let runtime = receipt.runtime.unwrap();
            if completed {
                release.send(()).unwrap();
                wait_receipt(&receipt);
            }
            drop(job); // Never poll the result channel.
            if !completed {
                release.send(()).unwrap();
            }
            wait_receipt(&receipt);
            nav.poll_source_returns();
            assert!(nav.buffers.recovering.is_empty());
            assert_eq!(
                nav.store.validate(runtime),
                Ok(super::super::buffer_store::Availability::Ui)
            );
            let view = nav
                .buffers
                .buried
                .iter()
                .find(|entry| entry.key == key)
                .unwrap();
            let resource = view.buffer.resource_data();
            // Even disk deletion cannot turn recovery into reopening.
            fs::remove_file(&files.rust).unwrap();
            let saved = nav
                .file_history
                .iter()
                .rev()
                .find(|mark| mark.path == files.rust)
                .unwrap()
                .clone();
            let visit = nav.visit(saved, Return::History, width, HEIGHT);
            finish_pending_visit(&mut nav, visit);
            assert_eq!(shown_runtime(&nav), runtime);
            let view = nav.source_view.as_mut().unwrap();
            assert!(Arc::ptr_eq(view.buffer.resource(), &resource));
            assert_eq!(view.mark(), original.1);
            assert_eq!(view.view_state(), original.0);
            assert!(Arc::ptr_eq(view.buffer.resource(), &original.2));
            assert!(
                original.3.still_current(view, true),
                "retained window layout and companion"
            );
            assert_eq!(nav.current_path, files.rust);
        }
    }
}

#[cfg(unix)]
#[test]
fn changed_source_preparation_keeps_the_original_receipt_on_cancel_and_failure() {
    for failure in [false, true] {
        let (files, mut nav) = source_recovery_fixture("changed-source-receipt", WIDTH);
        let key = (files.rust.clone(), None);
        let saved = nav
            .file_history
            .iter()
            .rev()
            .find(|mark| mark.path == files.rust)
            .unwrap()
            .clone();
        let receipt = checked_out_receipt(&mut nav, &key);
        let runtime = receipt.runtime.unwrap();
        let origin = nav.resource_snapshot().unwrap().0;
        // The old descriptor is already captured; mutate the path synchronously.
        let old_text = fs::read_to_string(&files.rust).unwrap();
        if failure {
            fs::remove_file(&files.rust).unwrap();
            fs::create_dir(&files.rust).unwrap();
        } else {
            let old_modified = fs::metadata(&files.rust).unwrap().modified().unwrap();
            replace_preserving_mtime(
                &files.rust,
                old_text.replace("first", "fresh").as_bytes(),
                old_modified,
            );
        }
        let mut job =
            resume_buried_source(receipt.clone(), ResumeTarget::Mark(saved.source_mark()));
        job.wait_ready();
        if failure {
            assert!(job.poll().unwrap().is_err());
        }
        // A completed fresh result has not consumed the original lease either.
        drop(job);
        wait_receipt(&receipt);
        nav.poll_source_returns();
        assert_eq!(
            nav.store.validate(runtime),
            Ok(super::super::buffer_store::Availability::Ui)
        );
        assert!(
            nav.buffers
                .buried
                .iter()
                .any(|entry| entry.buffer.runtime() == Some(runtime))
        );
        assert!(Arc::ptr_eq(&origin, &nav.resource_snapshot().unwrap().0));
        if failure {
            fs::remove_dir(&files.rust).unwrap();
            fs::write(&files.rust, old_text.replace("first", "fresh")).unwrap();
        }
        let visit = nav.visit(saved, Return::History, WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert!(
            nav.source_view
                .as_ref()
                .unwrap()
                .resource()
                .text()
                .unwrap()
                .contains("fn fresh")
        );
    }
}

#[cfg(unix)]
#[test]
fn a_fresh_source_result_cannot_revive_a_killed_retained_runtime() {
    let (files, mut nav) = source_recovery_fixture("fresh-source-killed", WIDTH);
    let key = (files.rust.clone(), None);
    let receipt = checked_out_receipt(&mut nav, &key);
    let runtime = receipt.runtime.unwrap();
    let old = fs::read_to_string(&files.rust).unwrap();
    let replacement = files.root.join("replacement.rs");
    fs::write(&replacement, old.replace("first", "fresh")).unwrap();
    fs::rename(replacement, &files.rust).unwrap();
    let mut job = resume_buried_source(receipt, ResumeTarget::Keep);
    job.wait_ready();
    nav.store.kill(runtime.buffer).unwrap();
    let Opened::FreshSource(prepared) = job.wait_result().unwrap() else {
        panic!("fresh source candidate")
    };
    assert!(nav.checked_fresh_source(*prepared).is_err());
    assert_eq!(nav.current_path, files.b);
}

#[cfg(unix)]
#[test]
fn fresh_source_resize_retains_origin_and_target_publication_guards() {
    for superseded in [false, true] {
        let (files, mut nav) = source_recovery_fixture("fresh-source-resize-guards", WIDTH);
        let key = (files.rust.clone(), None);
        let saved = nav
            .file_history
            .iter()
            .rev()
            .find(|mark| mark.path == files.rust)
            .unwrap()
            .clone();
        let receipt = checked_out_receipt(&mut nav, &key);
        let runtime = receipt.runtime.unwrap();
        let replacement = files.root.join("replacement.rs");
        let text = fs::read_to_string(&files.rust)
            .unwrap()
            .replace("first", "fresh");
        fs::write(&replacement, text).unwrap();
        fs::rename(replacement, &files.rust).unwrap();
        let Visit::Pending(mut pending) = nav.visit(saved, Return::History, WIDTH, HEIGHT) else {
            panic!("source return")
        };
        pending.job.wait_ready();
        let size = super::super::ScreenSize {
            width: 54,
            height: 20,
        };
        let mut slot = Some(pending);
        assert!(matches!(
            nav.poll_visit(&mut slot, size),
            Some(VisitUpdate::Retrying { .. })
        ));
        slot.as_mut().unwrap().job.wait_ready();
        let selected = if superseded {
            let path = files.root.join("selected.org");
            fs::write(&path, "* Selected\n").unwrap();
            nav.follow_now(&link_to(&path, None)).unwrap();
            path
        } else {
            nav.store.kill(runtime.buffer).unwrap();
            files.b.clone()
        };
        assert!(matches!(
            nav.poll_visit(&mut slot, size),
            Some(VisitUpdate::ReturnFailed(_))
        ));
        assert_eq!(nav.current_path, selected);
    }
}

#[test]
fn source_resume_launch_failure_and_unwind_return_the_lease() {
    use super::super::async_open::resume_source_with;
    for launch in [false, true] {
        let (files, mut nav) = source_recovery_fixture("resume-failure", WIDTH);
        let key = (files.rust.clone(), None);
        let receipt = checked_out_receipt(&mut nav, &key);
        let runtime = receipt.runtime.unwrap();
        if launch {
            WorkerJob::<()>::fail_next_start_for_test();
        }
        let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| {
            panic!("scripted resume unwind")
        });
        assert!(job.wait_result().is_err());
        drop(job);
        wait_receipt(&receipt);
        nav.poll_source_returns();
        assert!(nav.buffers.contains(&key));
        assert_eq!(
            nav.store.validate(runtime),
            Ok(super::super::buffer_store::Availability::Ui)
        );
    }
}

#[test]
fn source_resume_keeps_readiness_until_the_receipt_can_be_taken() {
    use super::super::async_open::resume_source_with;
    let (files, mut nav) = source_recovery_fixture("resume-signal-race", WIDTH);
    let receipt = checked_out_receipt(&mut nav, &(files.rust.clone(), None));
    let runtime = receipt.runtime.unwrap();
    let mut job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| Ok(()));
    job.wait_ready();
    // A cancelled older waiter can briefly take the envelope after its
    // last cancellation check. Readiness must survive that short race.
    let older_waiter = receipt.hold_for_test();
    assert!(job.poll().is_none());
    drop(older_waiter);
    let Opened::Source(view, _) = job.poll().unwrap().unwrap() else {
        panic!("source");
    };
    nav.finish_visit(Return::History, view);
    assert_eq!(shown_runtime(&nav), runtime);
}

#[test]
fn source_resume_deadline_keeps_a_still_running_return_charged() {
    let (files, mut nav) = source_recovery_fixture("resume-deadline", WIDTH);
    let key = (files.rust.clone(), None);
    let receipt = checked_out_receipt(&mut nav, &key);
    let runtime = receipt.runtime.unwrap();
    let running = receipt.hold_for_test();
    let (job, _send) = receipt.expired_job_for_test();
    assert!(matches!(job.poll(), Some(Err(error)) if error.contains("timed out")));
    drop(job);
    nav.poll_source_returns();
    assert_eq!(nav.buffers.recovering.len(), 1);
    assert_eq!(
        nav.store.validate(runtime),
        Ok(super::super::buffer_store::Availability::CheckedOut)
    );
    drop(running);
    nav.poll_source_returns();
    assert!(nav.buffers.recovering.is_empty());
    assert!(nav.buffers.contains(&key));
    assert_eq!(
        nav.store.validate(runtime),
        Ok(super::super::buffer_store::Availability::Ui)
    );
}

#[test]
fn cancelled_source_resume_keeps_managed_peer_folds_unpublished() {
    use super::super::async_open::resume_source_with;
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("resume-peer");
    let text = fs::read_to_string(&files.rust).unwrap().replace(
        "fn second() {}",
        "fn second() {\n    let peer = 1;\n    let more = peer;\n}",
    );
    fs::write(&files.rust, text).unwrap();
    let mut nav = navigation_at(&files.a);
    let mut view = open_source(&files.rust);
    view.set_fold_for_test(0, true);
    view.go_to(83);
    nav.switch_buffer(
        (files.rust.clone(), None),
        Buffer::Source(Box::new(view)),
        Leave::FORWARD,
    );
    let peer_ref = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(peer_ref, 54, 12).unwrap();
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let key = (files.rust.clone(), None);
    let receipt = checked_out_receipt(&mut nav, &key);
    let runtime = receipt.runtime.unwrap();
    let (entered, ready) = mpsc::channel();
    let (release, held) = mpsc::channel();
    let job = resume_source_with(
        receipt.clone(),
        ResumeTarget::Mark(Mark::source(None, 40, 1, 2)),
        move |_, _| {
            entered.send(()).unwrap();
            held.recv().unwrap();
            Ok(())
        },
    );
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    let Buffer::Source(peer) = &mut nav.attached_window_mut(peer_ref).unwrap().view else {
        panic!("peer source");
    };
    peer.refresh_buffer_state();
    assert!(
        peer.view_state().2.contains(&0),
        "attempted landing stays local"
    );
    peer.set_fold_for_test(1, true);
    drop(job);
    release.send(()).unwrap();
    wait_receipt(&receipt);
    nav.poll_source_returns();
    assert_eq!(nav.current_path, files.b);
    let Buffer::Source(peer) = &mut nav.attached_window_mut(peer_ref).unwrap().view else {
        panic!("peer source");
    };
    peer.refresh_buffer_state();
    assert!(peer.view_state().2.contains(&0));
    assert!(peer.view_state().2.contains(&1));
    let saved = nav
        .file_history
        .iter()
        .rev()
        .find(|mark| mark.path == files.rust)
        .unwrap()
        .clone();
    let visit = nav.visit(saved, Return::History, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(shown_runtime(&nav), runtime);
    let view = nav.source_view.as_ref().unwrap();
    assert!(view.view_state().2.contains(&0));
    assert!(view.view_state().2.contains(&1));
}

#[test]
fn repeated_cancelled_source_visits_wait_for_one_receipt() {
    use super::super::async_open::resume_source_with;
    let (files, mut nav) = source_recovery_fixture("resume-repeat", WIDTH);
    let key = (files.rust.clone(), None);
    let receipt = checked_out_receipt(&mut nav, &key);
    let runtime = receipt.runtime.unwrap();
    let (entered, ready) = mpsc::channel();
    let (release, held) = mpsc::channel();
    let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, move |_, _| {
        entered.send(()).unwrap();
        held.recv().unwrap();
        Ok(())
    });
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    drop(job);
    let saved = nav
        .file_history
        .iter()
        .rev()
        .find(|mark| mark.path == files.rust)
        .unwrap()
        .clone();
    for _ in 0..8 {
        let Visit::Pending(pending) = nav.visit(saved.clone(), Return::History, WIDTH, HEIGHT)
        else {
            panic!("waiting for the same receipt");
        };
        assert_eq!(nav.buffers.recovering.len(), 1);
        assert!(!nav.buffers.contains(&key));
        drop(pending);
    }
    let visit = nav.visit(saved, Return::History, WIDTH, HEIGHT);
    release.send(()).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(shown_runtime(&nav), runtime);
    nav.poll_source_returns();
    assert!(nav.buffers.recovering.is_empty());
}

#[test]
fn source_receipt_returns_never_revive_a_killed_runtime() {
    use super::super::async_open::resume_source_with;
    let (files, mut nav) = source_recovery_fixture("resume-killed", WIDTH);
    let key = (files.rust.clone(), None);
    let receipt = checked_out_receipt(&mut nav, &key);
    let runtime = receipt.runtime.unwrap();
    let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| Ok(()));
    wait_receipt(&receipt);
    nav.store.kill(runtime.buffer).unwrap();
    drop(job);
    nav.poll_source_returns();
    assert!(!nav.buffers.contains(&key));
    assert!(nav.buffers.recovering.is_empty());
    assert!(nav.store.validate(runtime).is_err());
}

#[test]
fn source_receipt_rejects_a_replaced_resource_without_a_late_landing() {
    use super::super::async_open::resume_source_with;
    for cancelled in [false, true] {
        let (files, mut nav) = source_recovery_fixture("resume-replaced", WIDTH);
        let key = (files.rust.clone(), None);
        let receipt = checked_out_receipt(&mut nav, &key);
        let old = receipt.runtime.unwrap();
        let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| Ok(()));
        wait_receipt(&receipt);
        fs::write(&files.rust, "fn replacement() {}\n").unwrap();
        nav.finish_source_open(open_source(&files.rust));
        let replacement = shown_runtime(&nav);
        let mark = nav.location();
        assert_ne!(old, replacement);
        if !cancelled {
            let Opened::Source(view, _) = job.wait_result().unwrap() else {
                panic!("source");
            };
            nav.finish_visit(Return::History, view);
        }
        drop(job);
        nav.poll_source_returns();
        assert!(nav.store.validate(old).is_err());
        assert_eq!(shown_runtime(&nav), replacement);
        assert_eq!(nav.location().mark, mark.mark);
        assert!(!nav.buffers.contains(&key));
        assert!(nav.buffers.recovering.is_empty());
    }
}

#[test]
fn source_receipt_rejects_a_changed_active_nonce_even_with_the_same_bytes() {
    use super::super::async_open::resume_source_with;
    for dispose in [false, true] {
        let (files, mut nav) = source_recovery_fixture("resume-nonce-replaced", WIDTH);
        let key = (files.rust.clone(), None);
        let resource = nav
            .buffers
            .buried
            .iter()
            .find(|entry| entry.key == key)
            .unwrap()
            .buffer
            .resource_data();
        let receipt = checked_out_receipt(&mut nav, &key);
        let old = receipt.runtime.unwrap();
        let job = resume_source_with(receipt.clone(), ResumeTarget::Keep, |_, _| Ok(()));
        wait_receipt(&receipt);
        let replacement = nav
            .store
            .add_interpretation(old.buffer, (), &pere_lang::modes::RUST_MODE)
            .unwrap();
        let replacement_runtime = replacement.lease.runtime();
        nav.store
            .admit_resource(replacement_runtime, resource)
            .unwrap();
        nav.store.activate(replacement_runtime).unwrap();
        if dispose {
            drop(replacement);
        }
        drop(job);
        nav.poll_source_returns();
        assert!(!nav.buffers.contains(&key));
        assert!(nav.buffers.recovering.is_empty());
        assert!(nav.store.validate(old).is_err());
        assert_eq!(nav.current_path, files.b);
    }
}

#[test]
fn source_receipt_capacity_falls_back_to_a_fresh_open_without_an_error() {
    let files = Files::new("resume-capacity");
    let mut nav = navigation_at(&files.a);
    let mut guards = Vec::new();
    for index in 0..MAX_BURIED {
        let path = files.root.join(format!("held-{index}.rs"));
        fs::write(&path, "fn held() {}\n").unwrap();
        let provider = nav.admit_provider(Provider::provisional(
            (path.clone(), None).into(),
            Buffer::Source(Box::new(open_source(&path))),
        ));
        nav.buffers.bury((path.clone(), None), provider);
        let receipt = checked_out_receipt(&mut nav, &(path, None));
        guards.push(receipt.hold_for_test());
    }
    assert_eq!(nav.buffers.recovering.len(), MAX_BURIED);
    nav.buffers.bury(
        (files.rust.clone(), None),
        Buffer::Source(Box::new(open_source(&files.rust))),
    );
    assert!(nav.buffers.buried.is_empty());
    let mut saved = nav.location();
    saved.path = files.rust.clone();
    saved.mark.exact = None;
    saved.mark.source_line = 40;
    saved.mark.source_column = 1;
    let visit = nav.visit(saved, Return::History, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.rust);
    assert_eq!(nav.source_view.as_ref().unwrap().mark().source_line, 40);
    assert!(nav.source_view.as_ref().unwrap().resume_origin.is_none());
    drop(guards);
    nav.poll_source_returns();
    assert!(nav.buffers.recovering.is_empty());
    assert!(nav.buffers.buried.len() <= MAX_BURIED);
}

#[test]
fn idle_source_receipt_collection_does_not_scan_or_allocate() {
    let (files, mut nav) = source_recovery_fixture("resume-idle", WIDTH);
    let receipt = checked_out_receipt(&mut nav, &(files.rust.clone(), None));
    // Deliberately hold the slot: idle collection must not enter its mutex.
    let (_, allocations) = receipt.with_locked_slot_for_test(|| {
        crate::alloc_count::count_allocations(|| {
            for _ in 0..1000 {
                nav.poll_source_returns();
            }
        })
    });
    assert_eq!(allocations, 0);
    assert_eq!(receipt.recover_probes_for_test(), 0);
    assert_eq!(nav.buffers.recovering.len(), 1);
    drop(receipt);
}

#[test]
fn a_deleted_source_buffer_restarts_its_worker_from_retained_bytes() {
    let files = Files::new("deleted-source");
    let mut nav = navigation_at(&files.a);
    let mut source = open_source(&files.rust);
    source.restore_external_mark(Mark::source(None, 40, 1, 3));
    nav.switch_buffer(
        (files.rust.clone(), None),
        Buffer::Source(Box::new(source)),
        Leave::FORWARD,
    );
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    fs::remove_file(&files.rust).unwrap();

    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    let Visit::Pending(pending) = visit else {
        panic!("a buried source is prepared from its retained bytes");
    };
    let opened = pending.job.wait_result().unwrap();
    let Opened::Source(view, _) = opened else {
        panic!("the retained source worker returns a source view");
    };
    nav.finish_visit(pending.route, view);
    let restored = nav.source_view.as_mut().unwrap();
    assert_eq!(restored.mark().source_line, 40);
    assert!(
        restored
            .buffer
            .resource()
            .text()
            .unwrap()
            .contains("fn first")
    );
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
}

#[test]
fn incomplete_deleted_buffer_fails_without_replacing_the_current_view() {
    let files = Files::new("deleted-incomplete");
    let mut nav = navigation_at(&files.a);
    nav.partial_zoom = true;
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    fs::remove_file(&files.a).unwrap();

    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    fail_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    assert!(nav.app.source.contains("B1"));
    assert!(nav.app.echo_message.as_deref().is_some_and(|message| {
        message.contains("Could not reopen file") && message.contains("a.org")
    }));
}

#[test]
fn an_evicted_deleted_buffer_fails_then_older_history_still_opens() {
    let files = Files::new("deleted-evicted");
    let markdown = files.root.join("older.md");
    fs::write(
        &markdown,
        "# Older\nThis history entry remains available.\n",
    )
    .unwrap();
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&markdown, None)).unwrap();
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    nav.follow_now(&link_to(&files.b, None)).unwrap();

    for index in 0..MAX_BURIED {
        let path = files.root.join(format!("filler-{index}.org"));
        fs::write(&path, "* Filler\n").unwrap();
        nav.buffers.bury(
            (path.clone(), None),
            Buffer::Document(Box::new(open_document(&path))),
        );
    }
    assert!(!nav.buffers.contains(&(files.a.clone(), None)));
    fs::remove_file(&files.a).unwrap();

    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    fail_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    let next = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, next);
    assert_eq!(nav.current_path, markdown);
    assert!(nav.app.source.contains("history entry remains available"));
}

#[cfg(unix)]
#[test]
fn cached_mode_return_rejects_equal_mtime_replacement() {
    let files = Files::new("mode-return-stamp");
    let mut nav = navigation_at(&files.a);
    let old = nav.resource_snapshot().unwrap().0;
    assert!(ptr::eq(nav.header(), &nav.app.header));
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let text = old.text().unwrap().replace("Alpha", "Other");
    replace_preserving_mtime(&files.a, text.as_bytes(), old.modified.unwrap());
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    assert!(matches!(visit, Visit::Pending(_)));
    assert_eq!(nav.major_mode(), &pere_syntax::prog::FUNDAMENTAL_MODE);
    // Naming updates both the inactive document shell and the selected source.
    nav.app.frame_id = FrameId(9);
    nav.app.window_id = WindowId::at(9);
    let source = nav.source_view.as_mut().unwrap();
    source.frame_id = FrameId(9);
    source.window_id = WindowId::at(9);
    nav.name_selected_window();
    let source = nav.source_view.as_ref().unwrap();
    assert_eq!(
        (nav.app.frame_id, nav.app.window_id),
        (nav.selected.frame, nav.selected.window)
    );
    assert_eq!(
        (source.frame_id, source.window_id),
        (nav.selected.frame, nav.selected.window)
    );
    let source_header = ptr::from_ref(&source.header);
    assert!(ptr::eq(nav.header(), source_header));
    assert!(ptr::eq(nav.header_mut(), source_header));
    let selected = nav.selected_view();
    assert!(Arc::ptr_eq(selected.resource(), &old));
    assert!(ptr::eq(
        selected.mode_runtime(),
        &nav.source_view.as_ref().unwrap().buffer.runtime
    ));
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.major_mode(), &crate::document::mode::ORG_MODE);
    assert_eq!(nav.resource_snapshot().unwrap().0.text().unwrap(), text);
    assert!(!Arc::ptr_eq(&old, &nav.resource_snapshot().unwrap().0));
}

#[test]
fn retained_document_return_rejects_a_superseded_origin() {
    let files = Files::new("retained-origin");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    let Visit::Pending(mut pending) = visit else {
        panic!("disk freshness runs on the worker")
    };
    pending.job.wait_ready();
    let replacement = files.root.join("selected.org");
    fs::write(&replacement, "* Selected\n").unwrap();
    nav.follow_now(&link_to(&replacement, None)).unwrap();
    let before = nav.resource_snapshot().unwrap().0;
    let mut slot = Some(pending);
    let update = nav.poll_visit(
        &mut slot,
        crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        },
    );
    assert!(matches!(update, Some(super::VisitUpdate::ReturnFailed(_))));
    assert_eq!(nav.current_path, replacement);
    assert!(Arc::ptr_eq(&before, &nav.resource_snapshot().unwrap().0));
}

#[cfg(unix)]
#[test]
fn retained_returns_reject_equal_mtime_replacement_in_every_mode() {
    for name in ["a.org", "previous.md", "code.rs"] {
        let files = Files::new(&format!("stamp-return-{name}"));
        let path = files.root.join(name);
        if name.ends_with(".md") {
            fs::write(&path, "# Before\nbody\n").unwrap();
        }
        let mut nav = navigation_at(&files.b);
        nav.follow_now(&link_to(&path, None)).unwrap();
        let resource = nav.resource_snapshot().unwrap().0;
        let text = resource.text().unwrap().to_owned();
        nav.follow_now(&link_to(&files.b, None)).unwrap();
        let changed = text
            .replace("Alpha", "Other")
            .replace("Before", "After!")
            .replace("first", "fresh");
        assert_ne!(changed, text);
        assert_eq!(changed.len(), text.len());
        replace_preserving_mtime(&path, changed.as_bytes(), resource.modified.unwrap());
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.modified().unwrap(), resource.modified.unwrap());
        assert_eq!(metadata.len(), resource.bytes.len() as u64);
        assert_ne!(
            Some(crate::resource::FileStamp::from_metadata(&metadata)),
            resource.file_stamp
        );
        assert!(!resource.retained_file_is_usable(&path, None, true, &WorkerPermit::for_test()));
        let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
        assert_eq!(nav.current_path, files.b, "validation is asynchronous");
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, path);
        let accepted = nav.resource_snapshot().unwrap().0;
        assert_eq!(accepted.text().unwrap(), changed);
        assert!(!Arc::ptr_eq(&accepted, &resource));
    }
}

#[test]
fn non_missing_metadata_errors_do_not_reuse_buried_memory() {
    let files = Files::new("metadata-error");
    let key = (files.rust.clone(), None);
    let mut buffers = BufferList::default();
    buffers.bury(
        key.clone(),
        Buffer::Source(Box::new(open_source(&files.rust))),
    );
    let moved_root = files.root.with_extension("moved");
    fs::rename(&files.root, &moved_root).unwrap();
    fs::write(&files.root, "not a directory").unwrap();

    let retained = buffers
        .take(&key)
        .expect("extraction performs no filesystem probe");
    let resource = retained.payload().resource_data();
    assert!(!resource.retained_file_is_usable(&key.0, None, true, &WorkerPermit::for_test()));
    fs::remove_file(&files.root).unwrap();
    fs::rename(moved_root, &files.root).unwrap();
}

#[test]
fn a_document_link_leaves_the_window_alone_until_its_job_lands() {
    let files = Files::new("follow-off-thread");
    let mut nav = navigation_at(&files.a);
    let Follow::Open(job) = nav.follow_document_link(&link_to(&files.b, None), WIDTH, HEIGHT)
    else {
        panic!("a file that is not on screen opens in a job");
    };
    // Nothing was read or shown on the calling thread: the window, the
    // history and the buffer list are as they were.
    assert_eq!(nav.current_path, files.a);
    assert!(nav.file_history.is_empty());
    assert!(!nav.buffers.contains(&(files.a.clone(), None)));
    // A superseded or cancelled job changes nothing either.
    drop(job);
    assert_eq!(nav.current_path, files.a);
    assert!(nav.file_history.is_empty());
    // Finishing the job switches exactly as the synchronous follow did.
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert_eq!(nav.current_path, files.b);
    assert_eq!(nav.file_history.len(), 1);
    assert!(nav.buffers.contains(&(files.a.clone(), None)));
}

#[test]
fn changed_permissions_do_not_publish_an_unvalidated_retained_document() {
    use std::os::unix::fs::PermissionsExt;
    let files = Files::new("follow-buried-no-read");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.app.move_point(3);
    let point = nav.app.cursor;
    // a.org is buried; make it unreadable without changing its mtime.
    fs::set_permissions(&files.a, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&files.a).is_ok() {
        // Permissions do not bind this user (root).
        return;
    }
    let accepted = nav.resource_snapshot().unwrap().0;
    let error = nav.follow_now(&link_to(&files.a, None)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(nav.current_path, files.b);
    assert!(Arc::ptr_eq(&accepted, &nav.resource_snapshot().unwrap().0));
    fs::set_permissions(&files.a, fs::Permissions::from_mode(0o644)).unwrap();
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    assert_eq!(nav.current_path, files.a);
    // b.org left its own buffer behind, point and all.
    assert!(nav.buffers.contains(&(files.b.clone(), None)));
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert_eq!(nav.app.cursor, point);
}

#[test]
fn a_failed_link_gives_the_buried_buffer_back() {
    let files = Files::new("follow-failed-buried");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let error = nav
        .follow_now(&link_to(&files.a, Some("*No such heading")))
        .unwrap_err();
    assert!(!error.to_string().is_empty());
    assert_eq!(nav.current_path, files.b);
    assert!(nav.buffers.contains(&(files.a.clone(), None)));
}

#[test]
fn an_org_id_lookup_runs_in_a_job_and_reports_a_missing_id() {
    let files = Files::new("follow-id-lookup");
    let root = files.root.clone();
    let job = OpenJob::spawn(
        "id:org:nowhere".to_owned(),
        "Org ID lookup",
        move |permit| lookup_id(permit, &root, "org:nowhere", &crate::test_fixtures::CATALOG),
    );
    let mut nav = navigation_at(&files.a);
    let opened = wait_for_opened(&job);
    let error = nav
        .finish_open(opened, WIDTH, HEIGHT)
        .err()
        .expect("the ID is nowhere");
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(nav.current_path, files.a);
}

#[test]
fn an_org_id_lookup_searches_the_session_catalogs_org_modes() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[(
        "note.derived",
        b":PROPERTIES:\n:ID: registered-id\n:END:\n* Note\n",
    )]);
    let (keymap, _, _) = super::super::keymap::registry::registered_mode_keymap_for(
        &crate::document::mode::ORG_MODE,
    );
    let catalog = keymap.registry().modes.clone();
    let root = fixture.path().to_owned();
    let job = OpenJob::spawn(
        "id:registered-id".to_owned(),
        "Org ID lookup",
        move |permit| lookup_id(permit, &root, "registered-id", &catalog),
    );
    match wait_for_opened(&job) {
        Opened::Found(found) => assert!(found.resolved.path.ends_with("note.derived")),
        _ => panic!("the registered Org-derived file holds the ID"),
    }
}

#[test]
fn mode_commands_show_the_buffer_again_in_place_keeping_point() {
    let files = Files::new("mode-switch");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.app.move_point(12);
    let line = nav.location().mark.source_line;
    assert!(line > 1);
    let order = window_order(&nav);
    // Org to text-mode: the raw text in the source view.
    let visit = nav.set_major_mode(&pere_syntax::prog::TEXT_MODE, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert!(nav.source_view.is_some(), "text-mode shows the raw text");
    assert_eq!(nav.major_mode(), &pere_syntax::prog::TEXT_MODE);
    assert_eq!(nav.current_path, files.b);
    assert_eq!(nav.location().mark.source_line, line);
    assert_eq!(window_order(&nav), order);
    assert!(!nav.buffers.contains(&(files.b.clone(), None)));
    // And back: org-mode shows the document again.
    let visit = nav.set_major_mode(&crate::document::mode::ORG_MODE, WIDTH, HEIGHT);
    assert!(matches!(visit, Visit::Pending(_)));
    finish_pending_visit(&mut nav, visit);
    assert!(nav.source_view.is_none());
    assert_eq!(nav.major_mode(), &crate::document::mode::ORG_MODE);
    assert_eq!(nav.location().mark.source_line, line);
    assert_eq!(window_order(&nav), order);
    assert!(!nav.buffers.contains(&(files.b.clone(), None)));
    // `q` still goes back to the file before.
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
}

#[test]
fn managed_document_peer_restores_its_independent_mode_view() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("managed-document-mode-state");
    let mut nav = navigation_at(&files.a);
    let reference = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(reference, 54, 12).unwrap();
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &mut peer.view else {
        panic!("document peer");
    };
    arrange_a(&mut doc.app);
    doc.app.start_search(1);
    doc.app.search_mut().unwrap().query = "body".to_owned();
    doc.app.refresh_search();
    let state = document_state(&doc.app);
    let mark = doc.app.current_mark();
    let primary_narrowing = nav.app.narrowed_to;
    for _ in 0..2 {
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
    }
    let peer = nav.attached_window_mut(reference).unwrap();
    let Buffer::Document(doc) = &mut peer.view else {
        panic!("restored document peer");
    };
    assert_eq!(document_state(&doc.app), state);
    assert_eq!(doc.app.current_mark(), mark);
    assert_eq!((doc.app.width, doc.app.height), (54, 12));
    assert_eq!(nav.app.narrowed_to, primary_narrowing);
}

#[test]
fn fundamental_toggle_retains_document_state_and_buffer_identity() {
    let files = Files::new("fundamental-document");
    let mut nav = navigation_at(&files.a);
    arrange_a(&mut nav.app);
    nav.app.tree_visible = true;
    let before = document_state(&nav.app);
    let mark = nav.location();
    let order = window_order(&nav);
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.major_mode(), &pere_syntax::prog::FUNDAMENTAL_MODE);
    let literal = nav.location().source_mark();
    let expected = mark.source_mark();
    assert_eq!(
        (
            literal.source_line,
            literal.source_column,
            literal.screen_offset
        ),
        (
            expected.source_line,
            expected.source_column,
            expected.screen_offset
        )
    );
    assert!(
        literal.exact.is_some(),
        "literal interpretation owns its raw snapshot point"
    );
    assert_eq!(
        expected.exact, literal.exact,
        "a prepared position converts through its copied origin"
    );
    assert_eq!(window_order(&nav), order);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.major_mode(), &crate::document::mode::ORG_MODE);
    assert_eq!(document_state(&nav.app), before);
    assert!(nav.app.tree_visible);
    assert_eq!(nav.location().source_mark(), mark.source_mark());
    assert!(!nav.buffers.contains(&(files.a.clone(), None)));
    assert_eq!(nav.mode_views.buried.len(), 1);
}

#[test]
fn fundamental_toggle_restores_content_selected_source_and_document_modes() {
    let files = Files::new("fundamental-detected-modes");
    for (name, text, expected) in [
        (
            "misleading.rs",
            "# -*- python -*-\ndef answer():\n    return True\n",
            &pere_lang::modes::PYTHON_MODE,
        ),
        (
            "notes",
            "# -*- org -*-\n* Detected\nbody\n",
            &crate::document::mode::ORG_MODE,
        ),
    ] {
        let path = files.root.join(name);
        fs::write(&path, text).unwrap();
        let mut nav = navigation_at(&files.a);
        let next = if expected.document().is_some() {
            Buffer::Document(Box::new(open_document(&path)))
        } else {
            Buffer::Source(Box::new(open_source(&path)))
        };
        nav.switch_buffer((path, None), next, Leave::FORWARD);
        let resource = nav.resource_snapshot().unwrap().0;
        for mode in [&pere_syntax::prog::FUNDAMENTAL_MODE, expected] {
            let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
            finish_pending_visit(&mut nav, visit);
            assert_eq!(nav.major_mode(), mode);
            assert!(Arc::ptr_eq(&nav.resource_snapshot().unwrap().0, &resource));
        }
    }
}

#[test]
fn fundamental_toggle_restores_rust_and_releases_both_providers_on_kill() {
    let files = Files::new("fundamental-rust");
    let path = files.root.join("sample.rs");
    fs::write(&path, "fn first() {}\nfn second() {}\n").unwrap();
    let mut nav = navigation_at(&files.a);
    nav.switch_buffer(
        (path.clone(), None),
        Buffer::Source(Box::new(open_source(&path))),
        Leave::FORWARD,
    );
    use super::super::window::CompanionView;
    let view = nav.source_view.as_mut().unwrap();
    view.restore_external_mark(Mark::source(None, 2, 4, 1));
    view.set_tree_focus(true);
    view.companion_mut().unwrap().shown = true;
    let mark = nav.location();
    let order = window_order(&nav);
    for mode in [
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        &pere_lang::modes::RUST_MODE,
    ] {
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.major_mode(), mode);
        assert_eq!(nav.location().source_mark(), mark.source_mark());
        assert_eq!(window_order(&nav), order);
        let label = super::super::modeline(nav.source_view.as_ref().unwrap(), WIDTH);
        let plain = pere_text::strip_ansi(&label);
        assert!(plain.contains(mode.label));
    }
    let view = nav.source_view.as_ref().unwrap();
    assert!(view.tree_focused() && view.companion().unwrap().shown);
    assert_eq!(nav.mode_views.buried.len(), 1);
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert!(!nav.mode_views.contains(&(path.clone(), None)));
    assert!(!nav.buffers.contains(&(path, None)));
}

#[test]
fn a_special_buffer_keeps_its_mode() {
    let files = Files::new("mode-special");
    let mut nav = navigation_at(&files.a);
    let log_path = PathBuf::from(message_log::LOG_PATH);
    let app = App::new("* INFO one\n", &log_path, WIDTH, HEIGHT);
    nav.switch_buffer(
        (log_path.clone(), None),
        Buffer::Document(Box::new(DocumentBuffer::bare(app, None))),
        Leave::FORWARD,
    );
    let visit = nav.set_major_mode(&pere_syntax::prog::TEXT_MODE, WIDTH, HEIGHT);
    assert!(matches!(visit, Visit::Failed(..)));
    assert_eq!(nav.major_mode(), &crate::mode::LOG_MODE);
}

#[test]
fn history_returns_to_a_buried_document_exactly_as_left() {
    let files = Files::new("history");
    let mut nav = navigation_at(&files.a);
    arrange_a(&mut nav.app);
    // Leave with an isearch open, as a click on a link does.
    nav.app.start_search(1);
    nav.app.search_mut().unwrap().query = "beta".to_owned();
    nav.app.refresh_search();
    nav.app.wait_for_search_work();
    let left = document_state(&nav.app);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert_eq!(nav.current_path, files.b);
    assert!(nav.buffers.contains(&(files.a.clone(), None)));

    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert_eq!(document_state(&nav.app), left);
    assert!(nav.buffers.contains(&(files.b.clone(), None)));
}

#[test]
fn a_directory_link_leaves_the_view_and_names_the_directory() {
    let files = Files::new("directory-link");
    let mut nav = navigation_at(&files.a);
    let link = file_link(files.root.clone());
    let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
        panic!("a directory opened without worker validation");
    };
    let error = loop {
        if let Some(result) = job.poll() {
            break result.err().expect("a directory is not a source buffer");
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    assert!(error.contains("target is a directory: "), "{error}");
    assert_eq!(nav.current_path, files.a);
    assert!(nav.source_view.is_none());
    let read = super::file_link_bytes(&file_link(files.root.clone())).unwrap_err();
    assert!(error.ends_with(&read.to_string()));
}

#[test]
fn following_a_link_back_keeps_the_buried_folds_and_drawers() {
    let files = Files::new("link");
    let mut nav = navigation_at(&files.a);
    arrange_a(&mut nav.app);
    let (folded, _, _, drawers, _, _) = document_state(&nav.app);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.follow_now(&link_to(&files.a, Some("*Gamma"))).unwrap();
    assert_eq!(nav.current_path, files.a);
    let (now_folded, cursor, _, now_drawers, narrowed, _) = document_state(&nav.app);
    assert_eq!(now_folded, folded);
    assert_eq!(now_drawers, drawers);
    // Gamma lies outside the narrowed Beta subtree, so the link widens.
    assert_eq!(narrowed, None);
    assert_eq!(cursor, heading_row(&nav.app, "Gamma"));
    // The history holds both files; `q` goes back to b, then a.
    assert_eq!(nav.file_history.len(), 2);
}

#[test]
fn registered_markdown_links_and_buried_returns_keep_mode_anchors() {
    static PROJECTIONS: AtomicUsize = AtomicUsize::new(0);
    struct CountingMarkdown;
    impl Document for CountingMarkdown {
        fn prepare_with<'a>(
            &self,
            source: &'a str,
            path: Option<&Path>,
            escapes: Escapes,
        ) -> Projection<'a> {
            PROJECTIONS.fetch_add(1, Ordering::Relaxed);
            MarkdownDocument.prepare_with(source, path, escapes)
        }

        fn markdown_dialect(&self) -> bool {
            true
        }
    }
    static CAPABILITIES: &[pere_core::capability::Entry] =
        pere_core::capabilities![dyn Document => &CountingMarkdown];
    fn count_projections(mode: &mut MajorMode) {
        mode.capabilities = CAPABILITIES;
    }
    PROJECTIONS.store(0, Ordering::Relaxed);
    let files = Files::new("registered-markdown-link");
    let path = files.root.join("target.derived");
    let raw = "# First\nFirst body.\n# Remote Heading\nRemote body.\n";
    fs::write(&path, raw).unwrap();
    let (keymap, _, mode) = registered_mode_keymap_with(DerivedMode {
        adjust: count_projections,
        ..DerivedMode::of(&MARKDOWN_MODE)
    });
    let registry = keymap.registry().clone();
    let mut nav = navigation_at(&files.a);
    nav.registry = registry.clone();
    nav.app.configure_registry(registry.clone());
    let link = link_to(&path, Some("#remote-heading"));
    let (prepared, goal) = registry.load_document_goal(&link, None).unwrap();
    assert!(std::ptr::eq(prepared.document.mode(), mode));
    assert!(matches!(
        goal,
        Some(InitialTarget::Jump(JumpTarget::Line(3)))
    ));
    nav.follow_now(&link).unwrap();
    assert!(std::ptr::eq(nav.major_mode(), mode));
    assert_eq!(nav.app.cursor, heading_row(&nav.app, "Remote Heading"));
    // Starting directly in the derived buffer covers land_buried's source=None case.
    let document = nav.app.buffer.prepared_document().clone();
    let mut nav = Navigation::new_resource(
        registry,
        App::from_document(&document, &path, WIDTH, HEIGHT),
        None,
        false,
        (path.clone(), None),
        false,
    );
    assert!(nav.switched_source.is_none());
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    nav.follow_now(&link).unwrap();
    assert!(std::ptr::eq(nav.major_mode(), mode));
    assert_eq!(nav.app.cursor, heading_row(&nav.app, "Remote Heading"));
    assert_eq!(PROJECTIONS.load(Ordering::Relaxed), 2);
}

#[test]
fn markdown_file_links_use_first_anchor_and_projected_multiline_slug() {
    let files = Files::new("markdown-anchor-collisions");
    let path = files.root.join("target.md");
    fs::write(
        &path,
        "# First {#shared}\n# Second {#shared}\n\nFoo\nBar\n=======\n",
    )
    .unwrap();
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&path, Some("#shared"))).unwrap();
    assert_eq!(nav.app.cursor, heading_row(&nav.app, "First"));
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    nav.follow_now(&link_to(&path, Some("#foobar"))).unwrap();
    assert_eq!(nav.app.cursor, heading_row(&nav.app, "Foo Bar"));
}

#[test]
fn history_keeps_one_entry_per_buffer_where_it_was_last_left() {
    let files = Files::new("history-dedup");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.follow_now(&link_to(&files.a, Some("*Gamma"))).unwrap();
    let gamma = nav.location();
    nav.follow_now(&link_to(&files.rust, None)).unwrap();
    // a was left twice; only the later departure, at Gamma, is kept.
    let history: Vec<_> = nav.file_history.iter().map(|e| e.path.clone()).collect();
    assert_eq!(history, [files.b.clone(), files.a.clone()]);
    assert_eq!(nav.file_history[1].mark, gamma.mark);
    // `q` goes back through each buffer once, newest first.
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert_eq!(nav.app.cursor, heading_row(&nav.app, "Gamma"));
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    assert!(nav.bury_buffer(WIDTH, HEIGHT).is_none());
}

#[test]
fn history_drops_its_oldest_entries_past_the_cap() {
    let files = Files::new("history-cap");
    let mut nav = navigation_at(&files.a);
    let location = nav.location();
    for index in 0..MAX_FILE_HISTORY + 5 {
        nav.remember(FileMark {
            path: files.root.join(format!("f{index}.org")),
            ..location.clone()
        });
    }
    assert_eq!(nav.file_history.len(), MAX_FILE_HISTORY);
    assert_eq!(nav.file_history[0].path, files.root.join("f5.org"));
    let newest = files.root.join(format!("f{}.org", MAX_FILE_HISTORY + 4));
    assert_eq!(nav.file_history.last().unwrap().path, newest);
}

#[test]
fn history_of_an_evicted_buffer_keeps_its_line_but_not_its_snapshot() {
    let files = Files::new("history-evicted");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.a, Some("*Gamma"))).unwrap();
    let gamma = nav.location();
    assert!(
        gamma.mark.exact.is_some(),
        "a loaded buffer keeps its exact point"
    );
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let filler: Vec<_> = (0..MAX_BURIED)
        .map(|index| {
            let path = files.root.join(format!("filler-{index}.org"));
            fs::write(&path, "* Filler\n").unwrap();
            path
        })
        .collect();
    for path in &filler[..MAX_BURIED - 2] {
        nav.follow_now(&link_to(path, None)).unwrap();
    }
    // Still buried: the entry keeps its exact position.
    let saved = |nav: &Navigation| {
        nav.file_history
            .iter()
            .chain(nav.window_buffers.iter())
            .filter(|entry| entry.path == files.a)
            .map(|entry| entry.mark.clone())
            .collect::<Vec<_>>()
    };
    assert!(nav.buffers.contains(&(files.a.clone(), None)));
    assert!(saved(&nav).iter().all(|mark| mark.exact.is_some()));
    for path in &filler[MAX_BURIED - 2..] {
        nav.follow_now(&link_to(path, None)).unwrap();
    }
    // Evicted: every saved location of a holds coordinates alone.
    assert!(!nav.buffers.contains(&(files.a.clone(), None)));
    let marks = saved(&nav);
    assert_eq!(marks.len(), 2);
    for mark in marks {
        assert!(mark.exact.is_none());
        assert_eq!(
            (mark.source_line, mark.source_column),
            (gamma.mark.source_line, gamma.mark.source_column)
        );
    }
    // `q` back through the history reopens a at the line it was left on.
    while nav.current_path != files.a {
        let visit = nav.bury_buffer(WIDTH, HEIGHT).expect("history reaches a");
        finish_pending_visit(&mut nav, visit);
    }
    assert_eq!(nav.app.cursor, heading_row(&nav.app, "Gamma"));
}

#[test]
fn bury_restores_a_deleted_history_file_from_its_retained_copy() {
    let files = Files::new("history-gone");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.follow_now(&link_to(&files.a, Some("*Gamma"))).unwrap();
    fs::remove_file(&files.b).unwrap();

    // `q` returns to b.org from its retained document, even after deletion.
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    assert!(nav.app.source.contains("B1"));

    // The next `q` goes further back, and the one after quits.
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert!(nav.bury_buffer(WIDTH, HEIGHT).is_none());
}

#[test]
fn killing_releases_a_source_buffer_but_burying_retains_it() {
    let files = Files::new("kill-versus-bury");
    let path = files.root.join("source.rs");
    fs::write(&path, "fn a() {}\nfn b() {}\n").unwrap();
    let key = (path.clone(), None);
    let mut nav = navigation_at(&files.a);
    let view = open_source(&path);
    let parked = view.highlight_worker_token();
    nav.switch_buffer(key.clone(), Buffer::Source(Box::new(view)), Leave::FORWARD);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert!(nav.buffers.contains(&key));
    assert_eq!(parked.strong_count(), 2);
    let buffer = nav.reuse(&key).unwrap();
    nav.switch_buffer(key.clone(), buffer, Leave::FORWARD);
    nav.global_marks.push(nav.location());
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert!(!nav.buffers.contains(&key));
    assert!(!nav.buffer_paths().contains(&path));
    assert!(!nav.file_history.iter().any(|mark| marks_key(mark, &key)));
    assert!(
        nav.global_marks
            .snapshot()
            .iter()
            .any(|mark| marks_key(mark, &key))
    );
    nav.after_entry_present(super::super::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while parked.strong_count() != 0 {
        assert!(
            Instant::now() < deadline,
            "killing must release the parked worker"
        );
        std::thread::yield_now();
    }
}

#[test]
fn kill_uses_previous_buffer_order_instead_of_file_history() {
    let files = Files::new("kill-previous-order");
    let third = files.root.join("third.org");
    fs::write(&third, "* Third\nthird body\n").unwrap();
    let messages = MessageLog::default();
    let session = SessionData::with_log(&messages);
    let setup = || {
        let mut nav = navigation_at(&files.a);
        nav.follow_now(&link_to(&files.b, None)).unwrap();
        nav.follow_now(&file_link(third.clone())).unwrap();
        let visit = nav
            .step_buffer(false, None, &session, WIDTH, HEIGHT)
            .unwrap();
        finish_pending_visit(&mut nav, visit);
        assert_eq!(nav.current_path, files.a);
        nav
    };
    let mut previous = setup();
    let visit = previous
        .step_buffer(true, None, &session, WIDTH, HEIGHT)
        .unwrap();
    finish_pending_visit(&mut previous, visit);
    let mut killed = setup();
    assert_eq!(killed.file_history.last().unwrap().path, files.b);
    let visit = killed.kill_buffer(&session, WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut killed, visit);
    assert_eq!(killed.current_path, previous.current_path);
    assert_eq!(killed.current_path, third);
}

#[test]
fn kill_cancels_document_jobs_before_the_replacement_frame() {
    let files = Files::new("kill-cancel-document-jobs");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.app.start_search(1);
    nav.app.search_mut().unwrap().query = "body".to_owned();
    nav.app.refresh_search();
    assert!(nav.app.search_work_pending());
    let runtime = nav.mode_runtime().clone();
    let (entered, started) = mpsc::channel();
    let (cancelled, stopped) = mpsc::channel();
    let job = WorkerJob::spawn("Killed tree render", move |permit| {
        entered.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !permit.cancelled() {
            assert!(Instant::now() < deadline, "kill did not cancel tree work");
            std::thread::yield_now();
        }
        cancelled.send(()).unwrap();
        Ok(())
    });
    started.recv_timeout(Duration::from_secs(3)).unwrap();
    nav.app.tree_width = super::super::document_view::TreeWidthRender::Settled { _job: Some(job) };
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    stopped.recv_timeout(Duration::from_secs(3)).unwrap();
    std::assert_matches!(
        runtime.request_update(),
        crate::document::mode::runtime::RequestUpdate::Inactive
    );
    let provider = &nav.disposal.pending().providers[0];
    let Buffer::Document(document) = &***provider else {
        panic!("killed document")
    };
    assert!(!document.app.search_work_pending());
    assert!(document.app.search_work.is_some(), "retain queued results");
    assert!(matches!(
        document.app.tree_width,
        super::super::document_view::TreeWidthRender::Settled { _job: Some(_) }
    ));
    nav.after_entry_present(super::super::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    });
}

#[test]
fn kill_presents_previous_before_worker_disposal_finishes() {
    let files = Files::new("kill-frame-before-drop");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let killed = nav.selected_id.unwrap();
    let resource = Arc::downgrade(nav.app.buffer.resource());
    let (entered, entry) = mpsc::channel();
    let (release, held) = mpsc::channel();
    nav.disposal.gate = Some(Box::new(move || {
        assert!(WorkerPermit::current().is_some());
        entered.send(std::thread::current().id()).unwrap();
        held.recv_timeout(Duration::from_secs(10)).unwrap();
    }));
    let messages = MessageLog::default();
    let session = SessionData::with_log(&messages);
    let visit = nav.kill_buffer(&session, WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert!(nav.store.resource_data(killed).is_none());
    assert!(!nav.buffers.contains(&(files.b.clone(), None)));
    assert!(
        entry.try_recv().is_err(),
        "disposal cannot start before presentation"
    );
    let mut canvas = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
    nav.app.draw(&mut canvas).unwrap();
    let mut presenter = crate::tui::presenter::ScreenPresenter::new(false);
    let mut output = Vec::new();
    presenter.present(&mut output, &mut canvas).unwrap();
    assert!(pere_text::strip_ansi(&canvas.ansi()).contains("Alpha"));
    assert!(
        !output.is_empty(),
        "the replacement frame reached its writer"
    );
    nav.after_entry_present(super::super::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    });
    let drop_thread = entry.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_ne!(drop_thread, std::thread::current().id());
    assert!(
        resource.upgrade().is_some(),
        "the worker is still holding killed state"
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            nav.disposal.after_present();
        }
    });
    assert_eq!(
        allocations, 0,
        "polling pending retirement allocates nothing"
    );
    assert!(
        nav.kill_buffer(&session, WIDTH, HEIGHT).is_none(),
        "last-buffer exit cannot wait for the blocked retirement job"
    );
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while resource.upgrade().is_some() {
        assert!(
            Instant::now() < deadline,
            "disposal releases the actual killed resource"
        );
        std::thread::yield_now();
    }
}

#[test]
fn killing_does_not_reopen_a_killed_buffer_from_older_history() {
    let files = Files::new("kill-history");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    assert_eq!(nav.buffer_paths(), vec![files.b.clone()]);
    assert!(
        nav.kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT
        )
        .is_none()
    );
    // The last buffer stays: the caller ends the session through the
    // shared exit, which still reads the session.
    assert_eq!(nav.buffer_paths(), vec![files.b.clone()]);
    assert!(nav.buffers.buried.is_empty());
}

#[test]
fn marks_of_a_killed_buffer_release_its_document_and_still_reopen_it() {
    let files = Files::new("kill-marks");
    let mut nav = navigation_at(&files.a);
    let row = nav.app.view.row_for_line(69).unwrap();
    nav.app.set_point_row(row);
    let document = Arc::downgrade(nav.app.buffer.prepared_document().resource());
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    let on_a = |nav: &Navigation| {
        nav.global_marks
            .snapshot()
            .iter()
            .filter(|saved| saved.path == files.a)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(on_a(&nav).iter().any(|saved| saved.mark.exact.is_some()));
    let visit = nav
        .kill_buffer(
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    // The ring still lists a's marks, as coordinates that hold no snapshot.
    let marks = on_a(&nav);
    assert!(marks.iter().any(|saved| saved.mark.source_line == 69));
    assert!(marks.iter().all(|saved| saved.mark.exact.is_none()));
    nav.after_entry_present(super::super::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    });
    // Background work started for the buffer may still be finishing.
    let deadline = Instant::now() + Duration::from_secs(10);
    while document.upgrade().is_some() {
        assert!(Instant::now() < deadline, "the killed document is freed");
        std::thread::sleep(Duration::from_millis(1));
    }
    // Jumping to the mark reads a again and lands on its line.
    let saved = marks
        .into_iter()
        .find(|saved| saved.mark.source_line == 69)
        .unwrap();
    let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert_eq!(nav.app.current_mark().unwrap().source_line, 69);
}

#[test]
fn mark_ring_return_keeps_folds_and_lands_on_the_mark() {
    let files = Files::new("mark");
    let mut nav = navigation_at(&files.a);
    arrange_a(&mut nav.app);
    let (folded, cursor, top, drawers, narrowed, _) = document_state(&nav.app);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let saved = nav.global_marks.take().unwrap();
    assert_eq!(saved.path, files.a);
    let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert_eq!(
        document_state(&nav.app),
        (folded, cursor, top, drawers, narrowed, None)
    );
}

#[test]
fn named_mark_pop_returns_across_files_then_uses_local_marks() {
    let files = Files::new("named-mark-pop");
    let mut nav = navigation_at(&files.a);
    let origin = nav.app.current_mark().unwrap();
    let origin_marks = nav.app.buffer.marks().clone();
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert_eq!(origin_marks.last(), Some(origin.clone()));
    assert!(!origin_marks.active());
    assert_eq!(nav.global_marks.snapshot().last().unwrap().mark, origin);
    assert_eq!(nav.current_path, files.b);
    let mut pending_visit = None;
    let screen = crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    };
    crate::tui::run_pop_mark(&mut nav, &mut pending_visit, screen);
    assert!(nav.pending_source_open.is_none());
    if let Some(pending) = pending_visit.take() {
        finish_pending_visit(&mut nav, Visit::Pending(pending));
    }
    assert!(pending_visit.is_none());
    assert_eq!(
        nav.current_path, files.b,
        "local pop never switches buffers"
    );
    let visit = nav
        .step_buffer(
            true,
            None,
            &SessionData::with_log(&MessageLog::default()),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);

    assert!(nav.app.pop_mark());
    assert_eq!(nav.app.current_mark(), Some(origin));
    let before = nav.app.current_mark().unwrap();
    nav.app
        .key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    assert_ne!(nav.app.current_mark(), Some(before.clone()));
    let global_count = nav.global_marks.snapshot().len();
    crate::tui::run_pop_mark(&mut nav, &mut pending_visit, screen);
    assert_eq!(nav.current_path, files.a);
    assert_eq!(nav.app.current_mark(), Some(before));
    assert_eq!(nav.global_marks.snapshot().len(), global_count);
}

/// Accept `selected` as the mark picker does: with the buffer its preview
/// built from `path`'s document, handed over as the fresh one.
fn accept_previewed_mark(
    nav: &mut Navigation,
    path: &Path,
    selected: FileMark,
    ring: Vec<FileMark>,
) -> Visit {
    let preview_document = open_document(path);
    let preview = preview_mark(
        &selected,
        preview_document.source.as_ref().unwrap(),
        WIDTH,
        HEIGHT,
        6,
    );
    let fresh = Buffer::Document(Box::new(DocumentBuffer::new(
        preview,
        preview_document.source.unwrap(),
    )));
    let fresh = fresh.into_owned(&(selected.path.clone(), selected.revision.clone()));
    nav.accept_mark(selected, ring, Some(fresh), WIDTH, HEIGHT)
}

#[test]
fn mark_picker_accept_reuses_the_buried_buffer() {
    let files = Files::new("picker-mark");
    let mut nav = navigation_at(&files.a);
    arrange_a(&mut nav.app);
    let (folded, cursor, _, drawers, _, _) = document_state(&nav.app);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let mut ring = nav.global_marks.snapshot();
    let selected = ring.pop().unwrap();
    assert_eq!(selected.path, files.a);
    // The picker previewed the mark and put the origin back.
    let visit = accept_previewed_mark(&mut nav, &files.a, selected, ring);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    let (now_folded, now_cursor, _, now_drawers, _, _) = document_state(&nav.app);
    assert_eq!(
        (now_folded, now_cursor, now_drawers),
        (folded, cursor, drawers)
    );
    assert_eq!(nav.app.picker_rows, None);
    assert!(nav.buffers.contains(&(files.b.clone(), None)));
}

#[test]
fn q_returns_from_a_file_reached_by_the_mark_picker_or_b() {
    let files = Files::new("picker-quit");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.app.push_mark(nav.app.current_mark().unwrap());
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert!(nav.file_history.is_empty());

    // `r` and Enter on the b.org mark.
    let mut ring = nav.global_marks.snapshot();
    let index = ring.iter().rposition(|mark| mark.path == files.b).unwrap();
    let selected = ring.remove(index);
    let to_b = selected.clone();
    let visit = accept_previewed_mark(&mut nav, &files.b, selected, ring);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);

    // `q` goes back to a.org instead of quitting.
    let visit = nav.bury_buffer(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit.unwrap());
    assert_eq!(nav.current_path, files.a);

    // `b` to the b.org mark records a.org the same way.
    let visit = nav.visit(to_b, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    let visit = nav.bury_buffer(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit.unwrap());
    assert_eq!(nav.current_path, files.a);
    assert!(nav.file_history.is_empty());
}

#[test]
fn the_mark_picker_lists_a_line_recorded_twice_once() {
    let files = Files::new("picker-repeat");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.follow_now(&link_to(&files.a, Some("*Gamma"))).unwrap();
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.app.push_mark(nav.app.current_mark().unwrap());
    // b.org:1 is both in the ring and the buffer's own landing mark.
    let line_of = |saved: &FileMark| (saved.path.clone(), saved.mark.source_line);
    let mut recorded: Vec<_> = nav.global_marks.snapshot().iter().map(line_of).collect();
    recorded.extend(
        nav.app
            .buffer
            .marks()
            .iter()
            .map(|mark| (files.b.clone(), mark.source_line)),
    );
    let mut unique = recorded.clone();
    unique.sort();
    unique.dedup();
    assert!(unique.len() < recorded.len(), "{recorded:?}");

    let startup = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", &files.a);
    let picker = open_mark_picker(
        &mut nav,
        &startup,
        HEIGHT,
        crate::tui::mark_picker::Ring::Global,
    )
    .unwrap();
    let listed: Vec<_> = picker.candidates.iter().map(line_of).collect();
    let mut unique = listed.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), listed.len(), "{listed:?}");
    // The most recent record of b.org:1 is the newest row.
    assert_eq!(listed.last(), Some(&(files.b.clone(), 1)));
}

#[test]
fn a_mark_preview_in_a_short_subtree_shows_the_text_after_it() {
    let files = Files::new("picker-short");
    let document = open_document(&files.a);
    let source = document.source.unwrap();
    // "child body" on line 7 is the only body line of Alpha child.
    let mut app = App::from_document(&source, &files.a, WIDTH, HEIGHT);
    app.set_point_row(
        app.rows()
            .iter()
            .position(|line| pere_text::strip_ansi(line).contains("child body"))
            .unwrap(),
    );
    let saved = FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: files.a.clone(),
        revision: None,
        mark: app.current_mark().unwrap(),
    };
    assert_eq!(saved.mark.source_line, 7);
    let preview = preview_mark(&saved, &source, WIDTH, HEIGHT, 6);
    let rows: Vec<String> = preview
        .rows()
        .iter()
        .map(|line| pere_text::strip_ansi(line))
        .collect();
    assert!(rows[preview.cursor].contains("child body"), "{rows:?}");
    // The rows below the subtree hold Beta, not blanks, down to the
    // bottom of the window.
    let below = &rows[preview.cursor + 1..];
    assert!(below.iter().any(|row| row.contains("Beta")), "{rows:?}");
    assert!(below.len() >= HEIGHT, "{rows:?}");
    // The preview still holds only part of the file.
    assert!(preview.source.len() < source.len());
}

fn show_inspection(nav: &mut Navigation, label: &str, text: &str) {
    let document = crate::document::OutlineDocument::from_projection(
        &crate::mode::INSPECTION_MODE,
        crate::document::prepared_text::Projection::plain(std::borrow::Cow::Owned(text.to_owned())),
    )
    .unwrap();
    let path = PathBuf::from(label);
    let app = App::from_document(&document, &path, WIDTH, HEIGHT);
    nav.switch_buffer(
        (path, None),
        Buffer::Document(Box::new(DocumentBuffer::new(app, document))),
        Leave::FORWARD,
    );
}

#[test]
fn q_restores_a_frozen_inspection_without_reopening_its_label() {
    let files = Files::new("frozen-inspection-return");
    let mut nav = navigation_at(&files.a);
    show_inspection(
        &mut nav,
        "*interaction-contributors*",
        "* Contributors\nretained detail\n",
    );
    let saved = nav.location();
    std::assert_matches!(
        saved.target,
        super::super::mark_ring::ReturnTarget::Retained(_)
    );
    assert!(nav.is_virtual());
    let listed_from = files.root.join("listing-root");
    let listing_location = nav.location_at(&listed_from);
    assert_eq!(listing_location.path, listed_from);
    assert_eq!(
        listing_location.target,
        super::super::mark_ring::ReturnTarget::Resource
    );
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert!(nav.return_target_live(&saved));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(nav.return_target_live(&saved));
        }
    });
    assert_eq!(allocations, 0);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, saved.path);
    assert_eq!(nav.major_mode(), &crate::mode::INSPECTION_MODE);
    assert!(
        nav.global_marks
            .snapshot()
            .iter()
            .any(|mark| mark.path == saved.path)
    );
    assert_eq!(nav.location().target, saved.target);
}

#[test]
fn location_at_preserves_ordinary_document_and_source_locations() {
    let files = Files::new("location-at");
    let mut nav = navigation_at(&files.a);
    assert_eq!(nav.location_at(&files.a), nav.location());
    files.show_rust(&mut nav);
    assert_eq!(nav.location_at(&files.root), nav.location());
}

#[test]
fn evicted_inspection_history_never_starts_a_file_open() {
    let files = Files::new("evicted-inspection-return");
    let mut nav = navigation_at(&files.a);
    let original = nav.location();
    show_inspection(&mut nav, "*interaction-contributors*", "* Old\n");
    let expired = nav.location();
    for index in 0..=MAX_BURIED {
        show_inspection(&mut nav, &format!("*inspection-{index}*"), "* New\n");
    }
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert!(!nav.return_target_live(&expired));
    let visit = nav.visit(expired.clone(), Return::History, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    nav.file_history = vec![original, expired];
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
}

#[test]
fn replaced_inspection_labels_do_not_alias_saved_destinations() {
    let files = Files::new("replaced-inspection-return");
    let mut nav = navigation_at(&files.a);
    show_inspection(&mut nav, "*interaction-contributors*", "* Old\n");
    let old = nav.location();
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    show_inspection(&mut nav, "*interaction-contributors*", "* Replacement\n");
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert!(!nav.return_target_live(&old));
    let visit = nav.visit(old, Return::History, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
}

#[test]
fn inspection_returns_reuse_a_live_peer_after_provider_eviction() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("peer-inspection-return");
    let mut nav = navigation_at(&files.a);
    show_inspection(
        &mut nav,
        "*interaction-contributors*",
        "* Retained by peer\n",
    );
    let saved = nav.location();
    let peer = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(99),
    };
    assert!(nav.split_window(peer, WIDTH, HEIGHT));
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.buffers.buried.clear();
    assert!(nav.return_target_live(&saved));
    let visit = nav.visit(saved.clone(), Return::History, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, saved.path);
    assert_eq!(nav.location().target, saved.target);
    assert_eq!(nav.major_mode(), &crate::mode::INSPECTION_MODE);
}

#[test]
fn retained_return_does_not_land_in_an_older_same_label_window() {
    use super::super::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("same-label-window-return");
    let mut nav = navigation_at(&files.a);
    show_inspection(&mut nav, "*interaction-contributors*", "* Old\n");
    let key = nav.key();
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let old = nav.buffers.take(&key).unwrap();
    show_inspection(&mut nav, "*interaction-contributors*", "* New\n");
    let saved = nav.location();
    let peer = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(99),
    };
    assert!(nav.split_window(peer, WIDTH, HEIGHT));
    assert!(nav.switch_buffer(key, old, Leave::STEP));
    assert_ne!(nav.location().target, saved.target);
    let super::super::mark_ring::ReturnTarget::Retained(id) = saved.target else {
        panic!("retained destination")
    };
    // A peer's accepted provider can be canonical while the selected
    // window still holds its earlier same-label interpretation.
    nav.store.set_canonical(id).unwrap();
    assert!(nav.return_target_live(&saved));
    let visit = nav.visit(saved.clone(), Return::History, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.location().target, saved.target);
}

#[test]
fn inspection_marks_keep_retained_identity_and_stay_buffer_local() {
    let files = Files::new("inspection-own-marks");
    let mut nav = navigation_at(&files.a);
    show_inspection(&mut nav, "*interaction-contributors*", "* Retained\nbody\n");
    let saved = nav.location();
    nav.app.push_mark(saved.mark.clone());
    let document = nav.app.buffer.prepared_document().clone();
    let picker = crate::tui::mark_picker::MarkPicker::new(
        &nav,
        &document,
        crate::tui::mark_picker::Ring::Buffer,
    );
    assert!(
        picker
            .candidates
            .iter()
            .any(|candidate| candidate.target == saved.target)
    );
    let before = nav.window().own_marks();
    let global_before = nav.global_marks.snapshot();
    assert!(matches!(
        nav.accept_mark(saved.clone(), vec![saved.clone()], None, WIDTH, HEIGHT),
        Visit::Shown
    ));
    assert_eq!(nav.global_marks.snapshot(), global_before);
    assert!(global_before.iter().any(|mark| mark.target == saved.target));
    assert_eq!(nav.window().own_marks(), before);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let document = nav.app.buffer.prepared_document().clone();
    let mut global_picker = crate::tui::mark_picker::MarkPicker::new(
        &nav,
        &document,
        crate::tui::mark_picker::Ring::Global,
    );
    global_picker.wait_for_labels();
    let index = global_picker
        .candidates
        .iter()
        .position(|mark| mark.target == saved.target)
        .unwrap();
    assert!(global_picker.matches.contains(&index));
    assert!(global_picker.labels[index].line.contains("Retained"));
    nav.buffers.buried.clear();
    nav.release_unloaded_marks();
    assert!(
        nav.global_marks
            .snapshot()
            .iter()
            .all(|mark| mark.target != saved.target),
        "eviction invalidates a generated buffer's global markers"
    );
}

#[test]
fn retained_mark_preview_cannot_fall_back_to_a_readable_file() {
    let files = Files::new("inspection-preview-fallback");
    let mut nav = navigation_at(&files.a);
    show_inspection(&mut nav, "*interaction-contributors*", "* Retained\n");
    let mut saved = nav.location();
    saved.path = files.b.clone();
    let request = Request {
        registry: Arc::new(crate::tui::keymap::registry::Registry::default()),
        target: super::super::preview::Target {
            key: (files.b.clone(), None),
            landing: Landing::Mark(saved),
            text: None,
            preparation: None,
            search: None,
        },
        width: WIDTH,
        height: HEIGHT,
        picker: super::super::buffer::PickerRows {
            rows: 4,
            contents_only: true,
            current_line: false,
        },
    };
    let result = load_preview(&WorkerPermit::for_test(), &request);
    assert!(matches!(result, Err(error) if error == "Retained buffer is no longer available"));
}

#[test]
fn killed_inspection_returns_are_inert() {
    let files = Files::new("killed-inspection-return");
    let mut nav = navigation_at(&files.a);
    show_inspection(&mut nav, "*interaction-contributors*", "* Old\n");
    let old = nav.location();
    let key = nav.key();
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.forget_killed_buffer(&key);
    assert!(!nav.return_target_live(&old));
    let visit = nav.visit(old, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
}

#[test]
fn q_from_a_file_opened_from_the_log_returns_to_the_log() {
    let files = Files::new("log-return");
    let mut nav = navigation_at(&files.a);
    let mut log = crate::tui::message_log::MessageLog::default();
    log.push_opened(&files.b);
    let log_path = PathBuf::from(message_log::LOG_PATH);
    let document = OutlineDocument::from_projection(mode_for(&log_path), log.org_source()).unwrap();
    let app = App::from_document(&document, &log_path, WIDTH, HEIGHT);
    let link = app.link_hits()[0].target.clone();
    assert!(link.starts_with("file:/"), "{link}");
    nav.switch_buffer(
        (log_path.clone(), None),
        Buffer::Document(Box::new(DocumentBuffer::bare(app, None))),
        Leave::FORWARD,
    );
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert_eq!(nav.current_path, files.b);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, log_path);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
}

#[test]
fn file_picker_previews_and_accepts_the_buried_buffer_as_left() {
    let files = Files::new("picker-file");
    let mut nav = navigation_at(&files.a);
    arrange_a(&mut nav.app);
    let left = document_state(&nav.app);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let history_before_preview = nav.file_history.clone();
    let marks_before_preview = nav.global_marks.snapshot();
    let mut picker = FilePicker::new(&files.b, std::slice::from_ref(&files.a), nav.key());
    picker.query = "a.org".to_owned();
    picker.refresh();
    assert_eq!(picker.selected_path(), Some(files.a.as_path()));
    let messages = MessageLog::default();
    picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    // The preview is the buried buffer itself, shown once its rows on
    // screen are styled.
    assert!(!nav.buffers.contains(&(files.a.clone(), None)));
    picker.preview.settle(&mut nav);
    assert!(picker.preview.ready_for(&(files.a.clone(), None)));
    let (folded, cursor, top, drawers, narrowed, search) = left.clone();
    let (now_folded, now_cursor, now_top, now_drawers, now_narrowed, now_search) =
        document_state(&nav.app);
    assert_eq!(
        (
            now_folded,
            now_cursor,
            now_drawers,
            now_narrowed,
            now_search
        ),
        (folded, cursor, drawers, narrowed, search)
    );
    assert!(now_top <= top);

    // Cancelling puts the previewed buffer back where it was buried.
    picker.preview.restore(&mut nav);
    assert_eq!(nav.current_path, files.b);
    assert_eq!(nav.app.buffer.path(), files.b);
    assert!(nav.buffers.contains(&(files.a.clone(), None)));
    assert_eq!(nav.file_history, history_before_preview);
    assert_eq!(nav.global_marks.snapshot(), marks_before_preview);

    picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    picker.preview.settle(&mut nav);
    let (key, buffer) = picker.preview.accept(&mut nav).unwrap();
    nav.accept_picked(key, buffer);
    assert_eq!(nav.current_path, files.a);
    let (now_folded, now_cursor, now_top, now_drawers, now_narrowed, _) = document_state(&nav.app);
    assert_eq!(
        (now_folded, now_cursor, now_top, now_drawers, now_narrowed),
        (left.0, left.1, left.2, left.3, left.4)
    );
    assert!(nav.buffers.contains(&(files.b.clone(), None)));
    assert_eq!(nav.file_history.last().unwrap().path, files.b);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(
        nav.current_path, files.b,
        "back returns to the pre-picker buffer"
    );
}

#[test]
fn xref_and_source_links_keep_source_folds() {
    use crate::tui::window::{self, CompanionView};
    let files = Files::new("xref");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    let view = nav.source_view.as_mut().unwrap();
    window::focus_companion(view, true, false);
    window::focus_companion(view, false, true);
    view.set_fold_for_test(0, true);
    let (_, _, folded, _) = view.view_state();
    assert_eq!(folded, vec![0]);

    // An xref result in the same file lands in place.
    let origin = nav.current_path.clone();
    let result = format!("file:{}::{}", files.rust.display(), 83);
    let link = file_link_target(&origin, &result).unwrap();
    assert!(matches!(
        nav.follow_source_link(link, WIDTH, HEIGHT).unwrap(),
        Follow::Shown
    ));
    let (point, _, now_folded, _) = nav.source_view.as_ref().unwrap().view_state();
    assert_eq!((point, now_folded), (83, vec![0]));
    assert!(nav.source_view.as_ref().unwrap().companion().unwrap().shown);

    let local = nav.selected_view().region_marks().unwrap().capture();
    let same_target = file_link_target(&origin, &result).unwrap();
    assert!(matches!(
        nav.follow_source_link(same_target, WIDTH, HEIGHT).unwrap(),
        Follow::Shown
    ));
    assert_eq!(
        nav.selected_view().region_marks().unwrap().capture(),
        local,
        "following a source target already at point pushes no origin"
    );

    // Leave for an Org file, then follow an xref result back.
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert!(nav.source_view.is_none());
    let link = file_link_target(&files.b, &result).unwrap();
    let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
        panic!("a buried source view is shown once highlighted");
    };
    nav.finish_source_open(wait_for_open(&job));
    assert_eq!(nav.current_path, files.rust);
    // `x i` and new marks name the file on screen.
    assert_eq!(nav.location().path, files.rust);
    let (point, _, now_folded, _) = nav.source_view.as_ref().unwrap().view_state();
    assert_eq!((point, now_folded), (83, vec![0]));
    assert!(nav.source_view.as_ref().unwrap().companion().unwrap().shown);
}

#[test]
fn summoned_companions_survive_history_links_pickers_marks_and_xref() {
    use crate::tui::window::{self, CompanionView};
    for width in [100, 54] {
        let files = Files::new(&format!("companion-routes-{width}"));
        let mut nav = navigation_at(&files.a);
        window::focus_companion(&mut nav.app, true, false);
        window::focus_companion(&mut nav.app, false, true);
        nav.app.reflow(width, HEIGHT);
        let saved = nav.location();
        let check = |nav: &mut Navigation| {
            nav.app.reflow(width, HEIGHT);
            let tree = nav.app.companion().unwrap();
            assert!(tree.shown);
            assert_eq!((tree.cursor, tree.top), (0, 0));
            assert_eq!(
                nav.app.frame_layout().companion.is_some(),
                width == 100 && nav.app.picker_rows.is_none()
            );
        };
        nav.follow_now(&link_to(&files.b, None)).unwrap();
        let visit = nav.bury_buffer(width, HEIGHT).unwrap();
        finish_pending_visit(&mut nav, visit);
        check(&mut nav);
        nav.follow_now(&link_to(&files.b, None)).unwrap();
        nav.follow_now(&link_to(&files.a, None)).unwrap();
        check(&mut nav);
        nav.follow_now(&link_to(&files.b, None)).unwrap();
        let mut picker = FilePicker::new(&files.b, std::slice::from_ref(&files.a), nav.key());
        picker.query = "a.org".to_owned();
        picker.refresh();
        let messages = MessageLog::default();
        picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
        picker.preview.settle(&mut nav);
        check(&mut nav);
        picker.preview.restore(&mut nav);
        assert_eq!(nav.current_path, files.b);
        let visit = nav.visit(saved, Return::MarkRing, width, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        check(&mut nav);
        let mut view = open_source(&files.rust);
        view.resize(width, HEIGHT);
        window::focus_companion(&mut view, true, false);
        window::focus_companion(&mut view, false, true);
        nav.switch_buffer(
            (files.rust.clone(), None),
            Buffer::Source(Box::new(view)),
            Leave::FORWARD,
        );
        nav.follow_now(&link_to(&files.b, None)).unwrap();
        let link = link_to(&files.rust, None);
        let Follow::Open(job) = nav.follow_source_link(link, width, HEIGHT).unwrap() else {
            panic!("buried source resumes highlighting");
        };
        nav.finish_source_open(wait_for_open(&job));
        let view = nav.source_view.as_mut().unwrap();
        view.resize(width, HEIGHT);
        assert!(view.companion().unwrap().shown);
        assert_eq!(
            (
                view.companion().unwrap().cursor,
                view.companion().unwrap().top
            ),
            (0, 0)
        );
        assert_eq!(view.frame_layout().companion.is_some(), width == 100);
    }
}

#[test]
fn a_new_link_never_shows_an_earlier_links_message() {
    let files = Files::new("stale-echo");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    nav.echo("source symbol \"no/such\" not found".to_owned());
    // Back to the Org file (`q`): the source buffer is buried.
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.app.echo_message, None);
    nav.app.echo_message = Some("Link failed: missing.org".to_owned().into());

    // A later link into the buried source view shows no old message.
    let line = format!("file:{}::line:5", files.rust.display());
    let link = file_link_target(&files.a, &line).unwrap();
    let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
        panic!("a buried source view is shown once highlighted");
    };
    nav.finish_source_open(wait_for_open(&job));
    assert_eq!(nav.source_view.as_ref().unwrap().echo_message(), None);

    // Nor does the Org file the next `q` goes back to.
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.app.echo_message, None);
}

#[test]
fn a_source_line_past_the_end_is_outside_the_file() {
    let files = Files::new("source-line-range");
    let mut nav = navigation_at(&files.a);
    let past = format!("file:{}::line:99999", files.rust.display());
    // A fresh open fails as an Org file's line past the end does.
    let link = file_link_target(&files.a, &past).unwrap();
    let error = SourceView::open(&link, WIDTH, HEIGHT).err().unwrap();
    assert_eq!(error.to_string(), "line 99999 is outside the file");
    // So do the shown view and a buried one; both stay where they were.
    files.show_rust(&mut nav);
    let link = file_link_target(&files.rust, &past).unwrap();
    let error = nav.follow_source_link(link, WIDTH, HEIGHT).err().unwrap();
    assert_eq!(error.to_string(), "line 99999 is outside the file");
    assert_eq!(nav.source_view.as_ref().unwrap().mark().source_line, 1);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    let link = file_link_target(&files.a, &past).unwrap();
    let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
        panic!("retained validation runs on the source worker")
    };
    let error = poll_until(|| job.poll(), "source validation")
        .err()
        .expect("invalid source line fails");
    assert!(error.ends_with("line 99999 is outside the file"), "{error}");
    drop(job);
    assert_eq!(nav.current_path, files.a);
    // The last line is still a target.
    let last = format!("file:{}::line:83", files.rust.display());
    let link = file_link_target(&files.a, &last).unwrap();
    assert!(nav.follow_source_link(link, WIDTH, HEIGHT).is_ok());
}

#[test]
fn xref_results_follow_without_a_synthetic_terminal_event() {
    let files = Files::new("xref-follow");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    let screen = crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    };
    let mut log = crate::tui::message_log::MessageLog::default();
    let same_file = crate::xref::Location {
        path: files.rust.clone(),
        line: 83,
        column: Some(4),
        snippet: String::new(),
    };
    let job = crate::tui::follow_xref(&mut nav, &mut log, &same_file, "second", screen)
        .expect("the shared classifier runs before same-file reuse");
    let crate::tui::navigation::Opened::LinkDestination(destination) = wait_for_opened(&job) else {
        panic!("the xref first returns its classified file destination");
    };
    let mut overlay = crate::tui::overlay::Overlay::None;
    assert!(
        crate::tui::finish_link_destination(
            &mut nav,
            &mut log,
            &mut overlay,
            &mut None,
            *destination,
            screen,
            None,
        )
        .is_none()
    );
    let view = nav.source_view.as_ref().unwrap();
    assert_eq!(view.mark().source_line, 83);
    // Point lands on the result's column.
    assert_eq!(view.xref_context().column, Some(4));
    // A result in an Org file opens it as a document.
    let org = crate::xref::Location {
        path: files.a.clone(),
        line: 129,
        column: None,
        snippet: String::new(),
    };
    let mut overlay = crate::tui::overlay::Overlay::None;
    let job = crate::tui::follow_xref(&mut nav, &mut log, &org, "Gamma", screen).unwrap();
    let crate::tui::navigation::Opened::LinkDestination(destination) = wait_for_opened(&job) else {
        panic!("the xref first returns its classified file destination");
    };
    let continuation = crate::tui::finish_link_destination(
        &mut nav,
        &mut log,
        &mut overlay,
        &mut None,
        *destination,
        screen,
        None,
    )
    .expect("the document target continues through its open job");
    let opened = wait_for_opened(&continuation);
    assert!(nav.finish_open(opened, WIDTH, HEIGHT).is_ok());
    assert_eq!(nav.current_path, files.a);
    assert!(nav.source_view.is_none());
    assert_eq!(nav.app.cursor, heading_row(&nav.app, "Gamma"));
}

#[test]
fn shifted_arrows_are_not_plain_arrows_in_the_source_view() {
    let files = Files::new("shift");
    let mut view = open_source(&files.rust);
    let before = view.view_state();
    for code in [KeyCode::Down, KeyCode::PageDown, KeyCode::Enter] {
        view.handle(Event::Key(KeyEvent::new(code, KeyModifiers::SHIFT)));
    }
    assert_eq!(view.view_state(), before);
    view.handle(Event::Key(key(KeyCode::Down)));
    assert_ne!(view.view_state(), before);
    // Shift still types a character: `G` goes to the end.
    view.handle(Event::Key(KeyEvent::new(
        KeyCode::Char('G'),
        KeyModifiers::SHIFT,
    )));
    assert_eq!(view.mark().source_line, 83);
}

#[test]
fn history_and_marks_return_to_a_buried_source_view_as_left() {
    let files = Files::new("source-return");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    let view = nav.source_view.as_mut().unwrap();
    view.set_fold_for_test(0, true);
    view.go_to(83);
    let left = view.view_state();
    nav.follow_now(&link_to(&files.b, None)).unwrap();

    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.rust);
    assert_eq!(nav.source_view.as_ref().unwrap().view_state(), left);
    assert!(nav.app.source.is_empty());

    // `b` from b.org lands on the source mark in the same buried view.
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let saved = loop {
        let saved = nav.global_marks.take().unwrap();
        if saved.path == files.rust {
            break saved;
        }
    };
    let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let (point, _, folded, _) = nav.source_view.as_ref().unwrap().view_state();
    assert_eq!((point, folded), (83, vec![0]));
}

/// Whether every row of code in the view's first frame, drawn before
/// any further poll of its worker, carries a syntax colour.
fn first_frame_is_highlighted(view: &mut SourceView) -> bool {
    let mut frame = crate::tui::canvas::Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    let code_rows: Vec<usize> = (0..frame.height())
        .filter(|&row| {
            let text = frame.row_text(row);
            text.contains("let item_") || text.contains("fn ")
        })
        .collect();
    !code_rows.is_empty()
        && code_rows
            .iter()
            .all(|&row| appearance::row_has_rgb_foreground(&frame, row))
}

#[test]
fn a_buried_source_view_is_shown_only_once_its_rows_are_highlighted() {
    let files = Files::new("resume-first-frame");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    nav.follow_now(&link_to(&files.b, None)).unwrap();

    // A link into the buried file keeps b.org on screen while the
    // worker highlights the landing rows, then shows them coloured.
    let link = link_to(&files.rust, Some("fn second"));
    let Follow::Open(job) = nav.follow_source_link(link, WIDTH, HEIGHT).unwrap() else {
        panic!("a buried source view must be highlighted off the UI thread");
    };
    assert_eq!(nav.current_path, files.b);
    assert!(nav.source_view.is_none());
    nav.finish_source_open(wait_for_open(&job));
    assert_eq!(nav.current_path, files.rust);
    let view = nav.source_view.as_mut().unwrap();
    assert_eq!(view.mark().source_line, 83);
    assert!(view.link_flash_deadline().is_some(), "the landing pulses");
    assert!(first_frame_is_highlighted(view));

    // `q` back to the buried file is the same: b.org stays until the
    // rows are coloured.
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let Visit::Pending(pending) = nav.bury_buffer(WIDTH, HEIGHT).unwrap() else {
        panic!("a buried source view must be highlighted off the UI thread");
    };
    assert_eq!(nav.current_path, files.b);
    let view = wait_for_source(&pending.job);
    nav.finish_visit(pending.route, view);
    assert_eq!(nav.current_path, files.rust);
    assert!(first_frame_is_highlighted(
        nav.source_view.as_mut().unwrap()
    ));
}

#[test]
fn the_buffer_list_shows_a_buried_source_view_once_its_rows_are_highlighted() {
    // `x b` onto a buried Rust buffer used to paint it plain first.
    let files = Files::new("buffers-buried-source");
    let mut nav = navigation_at(&files.a);
    let mut view = open_source(&files.rust);
    view.restore_external_mark(Mark::source(None, 40, 1, 3));
    let rust = (files.rust.clone(), None);
    nav.switch_buffer(rust.clone(), Buffer::Source(Box::new(view)), Leave::FORWARD);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert!(nav.buffers.contains(&rust));
    let mut picker =
        FilePicker::marked_buffers(&files.b, std::slice::from_ref(&files.rust), nav.key());
    picker.show_selection(&mut nav, &no_session(), HEIGHT);
    // Taken from the list, but b.org stays whole until the rows are
    // coloured.
    assert!(!nav.buffers.contains(&rust));
    assert!(nav.source_view.is_none());
    assert_eq!(nav.app.buffer.path(), files.b);
    picker.preview.settle(&mut nav);
    let view = nav.source_view.as_mut().unwrap();
    assert_eq!(view.mark().source_line, 40, "shown as it was left");
    assert!(first_frame_is_highlighted(view));
    // Its line is highlighted: `x b` previews a location.
    let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
    view.draw(&mut frame).unwrap();
    assert!(appearance::has_background(
        &frame,
        crate::faces::SELECTED_LINE.bg.unwrap()
    ));
    // Cancelling puts it back in the list, as it was left.
    picker.preview.restore(&mut nav);
    assert_eq!(nav.app.buffer.path(), files.b);
    assert!(nav.source_view.is_none());
    let Some(Buffer::Source(view)) = nav.buffers.take(&rust).map(|p| p.split().1) else {
        panic!("the previewed buffer goes back to the list");
    };
    assert_eq!(view.mark().source_line, 40);
}

#[test]
fn the_picker_panel_stays_put_over_a_source_view_left_at_another_size() {
    // The window shows a source file whose placeholder document still
    // has the size the frame had before a resize; the panel is placed
    // from the frame alone, so moving between the origin and a
    // document preview keeps it where it is.
    let files = Files::new("panel-rows");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    nav.app = App::new("", &files.rust, WIDTH, 40);
    let messages = MessageLog::default();
    let mut picker = FilePicker::new(&files.rust, std::slice::from_ref(&files.b), nav.key());
    picker.adjust_viewport(&mut nav, HEIGHT);
    let layout = test_panel_layout(crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    });
    let panel = layout.frame_panel();
    let modeline = |nav: &Navigation| match &nav.source_view {
        Some(view) => view.frame_layout().rects.modeline.y,
        None => nav.app.frame_layout().rects.modeline.y,
    };
    assert_eq!(modeline(&nav), panel.modeline.y, "the source origin");
    picker.query = "b.org".to_owned();
    picker.refresh();
    picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    picker.preview.settle(&mut nav);
    assert_eq!(nav.app.buffer.path(), files.b);
    assert_eq!(modeline(&nav), panel.modeline.y, "a document preview");
    picker.query.clear();
    picker.refresh();
    picker.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    assert!(nav.source_view.is_some());
    assert_eq!(
        modeline(&nav),
        panel.modeline.y,
        "back on the source origin"
    );
    // The mouse hit test reads the same rows as the drawing.
    let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
    picker
        .draw(
            &mut frame,
            crate::tui::ScreenSize {
                width: WIDTH,
                height: HEIGHT,
            },
            layout,
        )
        .unwrap();
    assert!(frame.row_text(panel.prompt.y).contains("Find file"));
}

#[test]
fn each_picker_sets_its_preview_knobs() {
    use crate::tui::preview::PreviewOptions;
    let files = Files::new("preview-knobs");
    let nav = navigation_at(&files.a);
    let find = FilePicker::new(&files.a, &[], nav.key());
    assert_eq!(find.preview.options(), PreviewOptions::FIND_FILE);
    const { assert!(!PreviewOptions::FIND_FILE.current_line) };
    let buffers = FilePicker::marked_buffers(&files.a, &[], nav.key());
    assert_eq!(buffers.preview.options(), PreviewOptions::BUFFERS);
    const { assert!(PreviewOptions::BUFFERS.current_line) };
    let marks = crate::tui::mark_picker::MarkPicker::new(
        &nav,
        &crate::document::OutlineDocument::org(""),
        crate::tui::mark_picker::Ring::Global,
    );
    assert_eq!(marks.preview.options(), PreviewOptions::MARKS);
    const { assert!(PreviewOptions::MARKS.current_line) };
    const { assert!(PreviewOptions::FILE_MARKS.current_line) };
}

#[test]
fn find_file_previews_a_file_without_the_current_line_and_buffers_with_it() {
    let files = Files::new("preview-line");
    let selected_line = |nav: &mut Navigation| {
        let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
        nav.app.draw(&mut frame).unwrap();
        appearance::has_background(&frame, crate::faces::SELECTED_LINE.bg.unwrap())
    };
    let mut nav = navigation_at(&files.a);
    let messages = MessageLog::default();
    let mut find = FilePicker::new(&files.a, std::slice::from_ref(&files.b), nav.key());
    find.query = "b.org".to_owned();
    find.refresh();
    find.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    find.preview.settle(&mut nav);
    assert_eq!(nav.app.buffer.path(), files.b);
    assert!(!selected_line(&mut nav), "x f previews a file in general");
    find.preview.restore(&mut nav);
    assert_eq!(nav.app.buffer.path(), files.a);

    let mut buffers =
        FilePicker::marked_buffers(&files.a, std::slice::from_ref(&files.b), nav.key());
    buffers.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    buffers.preview.settle(&mut nav);
    assert_eq!(nav.app.buffer.path(), files.b);
    assert!(selected_line(&mut nav), "x b previews a location");
    buffers.preview.restore(&mut nav);
    assert!(!selected_line(&mut nav), "the origin draws as it did");
}

#[test]
fn a_query_with_no_match_shows_the_windows_own_buffer() {
    let files = Files::new("preview-no-match");
    let mut nav = navigation_at(&files.a);
    let messages = MessageLog::default();
    let mut find = FilePicker::new(&files.a, std::slice::from_ref(&files.b), nav.key());
    find.query = "b.org".to_owned();
    find.refresh();
    find.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    find.preview.settle(&mut nav);
    assert_eq!(nav.app.buffer.path(), files.b);
    find.query = "no-such-candidate".to_owned();
    find.refresh();
    find.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    assert_eq!(
        nav.app.buffer.path(),
        files.a,
        "the stale preview is dropped"
    );
    assert!(!find.preview.waiting());
    let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
    find.draw(
        &mut frame,
        crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        },
        test_panel_layout(crate::tui::ScreenSize {
            width: WIDTH,
            height: HEIGHT,
        }),
    )
    .unwrap();
    assert!(pere_text::strip_ansi(&frame.ansi()).contains("No match"));
    find.preview.restore(&mut nav);
    assert_eq!(nav.app.buffer.path(), files.a);

    let mut buffers =
        FilePicker::marked_buffers(&files.a, std::slice::from_ref(&files.b), nav.key());
    buffers.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    buffers.preview.settle(&mut nav);
    assert_eq!(nav.app.buffer.path(), files.b);
    buffers.query = "no-such-candidate".to_owned();
    buffers.refresh();
    buffers.show_selection(&mut nav, &SessionData::with_log(&messages), HEIGHT);
    assert_eq!(nav.app.buffer.path(), files.a);
    buffers.preview.restore(&mut nav);
    assert_eq!(nav.app.buffer.path(), files.a);
}

#[test]
fn a_source_file_without_a_buried_view_opens_off_the_ui_thread() {
    let files = Files::new("source-open");
    let mut nav = navigation_at(&files.a);
    let saved = FileMark::source(&files.rust, None, Mark::source(None, 40, 1, 3));
    let Visit::Pending(pending) = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT) else {
        panic!("a source mark must open off the UI thread");
    };
    assert_eq!(nav.current_path, files.a);
    let view = wait_for_source(&pending.job);
    nav.finish_visit(pending.route, view);
    assert_eq!(nav.current_path, files.rust);
    assert_eq!(nav.source_view.as_ref().unwrap().mark().source_line, 40);
    assert!(nav.buffers.contains(&(files.a.clone(), None)));
}

#[test]
fn a_document_of_an_old_revision_is_labelled_with_it() {
    let files = Files::new("revision-label");
    let mut nav = navigation_at(&files.a);
    let key = (files.b.clone(), Some("0123abcd".to_owned()));
    let app = App::from_document(
        &OutlineDocument::from_source(mode_for(&files.b), "* B\n", &files.b),
        &files.b,
        WIDTH,
        HEIGHT,
    );
    nav.show(
        key,
        Buffer::Document(Box::new(DocumentBuffer::new(
            app,
            OutlineDocument::from_source(mode_for(&files.b), "* B\n", &files.b),
        ))),
    );
    assert!(
        super::super::ModelineData::modeline_path(&nav.app).ends_with("@0123abcd"),
        "{}",
        super::super::ModelineData::modeline_path(&nav.app)
    );
    let rebuilt = super::super::spawn_view_update(&nav.app).recv().unwrap();
    assert!(
        super::super::ModelineData::modeline_path(&rebuilt).ends_with("@0123abcd"),
        "a re-render keeps the revision label"
    );
    let plain = super::super::buffer_label(mode_for(&files.b), &files.b, None);
    assert!(!plain.contains('@'));
}

#[test]
fn returns_keep_the_revision_of_a_historical_file() {
    let files = Files::new("revision");
    let resource = crate::resource::ResourceData::from_file(
        fs::read(&files.a).unwrap(),
        Some("0123abcd".to_owned()),
        &files.a,
    );
    let prepared = OutlineDocument::prepare_resource(
        &crate::document::mode::ORG_MODE,
        resource,
        &files.a,
        crate::document::Escapes::Dropped,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    let document = DocumentBuffer::new(
        App::from_prepared(&prepared, &files.a, WIDTH, HEIGHT),
        prepared.document,
    );
    // A file-rev view of a file that also exists in the working tree.
    let mut nav = Navigation::new_resource(
        std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
        document.app,
        None,
        false,
        (files.a.clone(), Some("0123abcd".to_owned())),
        false,
    );
    nav.switched_source = document.source;
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert!(
        nav.buffers
            .contains(&(files.a.clone(), Some("0123abcd".to_owned())))
    );
    let saved = nav.global_marks.take().unwrap();
    assert_eq!(saved.revision.as_deref(), Some("0123abcd"));
    let visit = nav.visit(saved, Return::MarkRing, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.key(), (files.a.clone(), Some("0123abcd".to_owned())));
    assert_eq!(nav.location().revision.as_deref(), Some("0123abcd"));
}

#[test]
fn cancelling_the_mark_picker_restores_the_origin_window() {
    let files = Files::new("picker-cancel");
    let mut nav = navigation_at(&files.a);
    nav.global_marks.push(FileMark::source(
        &files.rust,
        None,
        Mark::source(None, 40, 1, 4),
    ));
    let startup = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", &files.a);
    let mut picker = open_mark_picker(
        &mut nav,
        &startup,
        HEIGHT,
        crate::tui::mark_picker::Ring::Global,
    )
    .unwrap();
    picker.wait_for_labels();
    picker.show_selection(&mut nav, HEIGHT);
    // The document stays on screen while the source preview loads.
    assert!(picker.preview.waiting());
    assert!(!nav.app.source.is_empty());
    let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let screen = crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    };
    assert!(matches!(
        Box::new(picker).handle(esc, &mut nav, screen, test_panel_layout(screen),),
        MarkPickerAction::Closed
    ));
    assert_eq!(nav.app.buffer.path(), files.a);
    assert!(!nav.app.source.is_empty());
    assert_eq!(nav.app.picker_rows, None);
}

fn mark_screen() -> crate::tui::ScreenSize {
    crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    }
}

/// The mark on the heading `title` of the document on screen.
fn heading_mark(nav: &mut Navigation, title: &str) -> Mark {
    nav.app.set_point_row(heading_row(&nav.app, title));
    nav.app.current_mark().unwrap()
}

/// The rows of the picker's list, as drawn.
fn picker_rows(picker: &mut crate::tui::mark_picker::MarkPicker) -> Vec<String> {
    let mut frame = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
    let layout = test_panel_layout(mark_screen());
    picker.draw(&mut frame, mark_screen(), layout).unwrap();
    let panel = layout.frame_panel();
    (panel.prompt.y..HEIGHT)
        .map(|row| frame.row_text(row).trim_end().to_owned())
        .collect()
}

#[test]
fn g_m_lists_the_marks_of_the_buffer_on_screen_from_every_visit() {
    use crate::tui::mark_picker::Ring;
    let files = Files::new("buffer-ring");
    let mut nav = navigation_at(&files.a);
    // A mark this buffer left in the global ring on an earlier visit,
    // then one in another file, then one set on this visit.
    let gamma = heading_mark(&mut nav, "Gamma");
    nav.app.push_mark(gamma.clone());
    nav.global_marks.push(FileMark {
        target: crate::tui::mark_ring::ReturnTarget::Resource,
        path: files.a.clone(),
        revision: None,
        mark: gamma.clone(),
    });
    nav.global_marks.push(FileMark::source(
        &files.rust,
        None,
        Mark::source(None, 40, 1, 4),
    ));
    let beta = heading_mark(&mut nav, "Beta");
    nav.app.buffer.marks().push(beta.clone());
    nav.app.set_point_row(0);
    let startup = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", &files.a);

    // `r` lists every mark; `g m` only this buffer's, newest first.
    let mut global = crate::tui::mark_picker::MarkPicker::new(
        &nav,
        &crate::document::OutlineDocument::org(""),
        Ring::Global,
    );
    global.wait_for_labels();
    assert_eq!(global.matches.len(), 3);
    let mut picker = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
    picker.wait_for_labels();
    picker.show_selection(&mut nav, HEIGHT);
    assert_eq!(picker.preview.options(), PreviewOptions::FILE_MARKS);
    assert!(picker.label_job.is_none(), "retained Org labels are ready");
    let rows = picker_rows(&mut picker);
    assert!(
        rows[0].contains("1/2") && rows[0].contains("Marks:"),
        "{rows:?}"
    );
    assert!(rows[1].contains("Beta"), "{rows:?}");
    assert!(rows[2].contains("Gamma"), "{rows:?}");
    assert!(!rows.iter().any(|row| row.contains("item_")), "{rows:?}");

    // The line is the text; the location and context are annotations,
    // matched only by `&`.
    let matched = |picker: &mut crate::tui::mark_picker::MarkPicker, query: &str| {
        picker.query = query.to_owned();
        picker.refresh();
        picker.matches.len()
    };
    assert_eq!(matched(&mut picker, "gamma"), 1);
    assert_eq!(matched(&mut picker, "a.org"), 0);
    assert_eq!(matched(&mut picker, "&a.org"), 2);
    assert_eq!(matched(&mut picker, "gamma &a.org"), 1);
    assert_eq!(matched(&mut picker, "!gamma"), 1);
    assert_eq!(matched(&mut picker, "&zzz"), 0);
    picker.query.clear();
    picker.refresh();

    // Enter moves point to the mark in place; the rest stay listed.
    picker.preview.settle(&mut nav);
    let MarkPickerAction::Accepted(visit) = Box::new(picker).handle(
        press(KeyCode::Enter, KeyModifiers::NONE),
        &mut nav,
        mark_screen(),
        test_panel_layout(mark_screen()),
    ) else {
        panic!("Enter on a previewed mark accepts it");
    };
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert_eq!(nav.app.cursor, heading_row(&nav.app, "Beta"));
    assert_eq!(
        nav.window().own_marks(),
        vec![gamma.clone(), beta.clone()],
        "counsel-style acceptance does not consume local history"
    );
    let mut again = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
    again.wait_for_labels();
    let lines: Vec<_> = again
        .matches
        .iter()
        .map(|index| again.candidates[*index].mark.source_line)
        .collect();
    assert_eq!(lines, vec![beta.source_line, gamma.source_line]);
}

#[test]
fn g_m_without_marks_in_the_buffer_says_so() {
    use crate::tui::mark_picker::Ring;
    let files = Files::new("buffer-ring-empty");
    let mut nav = navigation_at(&files.a);
    nav.global_marks.push(FileMark::source(
        &files.rust,
        None,
        Mark::source(None, 40, 1, 4),
    ));
    let startup = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", &files.a);
    let Err(message) = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer) else {
        panic!("no marks in this buffer");
    };
    assert_eq!(message, "No marks in this buffer");
    assert_eq!(nav.app.picker_rows, None);
    // `r` still lists the other file's mark.
    assert!(open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Global).is_ok());
}

#[test]
fn same_buffer_mark_preview_retains_companion_and_cancel_restores_position() {
    use crate::tui::{
        preview::{Landing, Preview, Target},
        window,
    };
    let files = Files::new("local-companion-preview");
    for source in [false, true] {
        for width in [100, 54] {
            let mut nav = navigation_at(&files.a);
            if source {
                files.show_rust(&mut nav);
            }
            nav.window_mut().fit(width, 30);
            window::focus_companion(nav.selected_view_mut(), true, false);
            window::focus_companion(nav.selected_view_mut(), false, false);
            let origin = nav.location();
            let identity = nav.selected_view_mut().companion().unwrap() as *const _ as usize;
            let mut selected = origin.clone();
            selected.mark.source_line = if source { 40 } else { 3 };
            selected.mark.heading_offset = None;
            let mut preview = Preview::new(PreviewOptions::FILE_MARKS, nav.key());
            preview.set_picker_rows(&mut nav, 8);
            let target = Target {
                key: nav.key(),
                landing: Landing::Mark(selected),
                text: None,
                preparation: None,
                search: None,
            };
            preview.select(target.clone(), &mut nav);
            assert!(preview.shows(&target));
            assert!(
                !preview.waiting(),
                "same-buffer marks do not load a replacement"
            );
            let companion = nav.selected_view_mut().companion().unwrap();
            assert!(companion.shown);
            assert_eq!(companion as *const _ as usize, identity);
            let layout = nav
                .source_view
                .as_ref()
                .map_or_else(|| nav.app.frame_layout(), |view| view.frame_layout());
            assert_eq!(layout.companion.is_some(), width == 100);
            preview.restore(&mut nav);
            assert_eq!(nav.location(), origin);
            assert_eq!(
                nav.selected_view_mut().companion().unwrap() as *const _ as usize,
                identity
            );
        }
    }
}

#[test]
fn xref_previews_highlight_the_listed_locations_with_the_isearch_faces() {
    use crate::faces;
    use crate::tui::{
        FileMark, Mark,
        canvas::Canvas,
        preview::{Landing, Preview, PreviewLocations, PreviewSearch, Target},
    };
    let files = Files::new("xref-preview-highlights");
    let other = files.root.join("other.rs");
    fs::write(&other, "fn other() {\n    let a = 1;\n    let b = 2;\n}\n").unwrap();
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    nav.window_mut().fit(100, 30);
    let origin = nav.key();
    let target = |key: &BufferKey, line, at: Vec<(usize, usize)>| Target {
        key: key.clone(),
        landing: Landing::Mark(FileMark::source(
            &key.0,
            None,
            Mark::source(None, line, 5, 0),
        )),
        text: None,
        preparation: None,
        search: Some(PreviewSearch::Locations(Arc::new(PreviewLocations {
            name: "let".to_owned(),
            at,
        }))),
    };
    // Spans in (line, current) form, from the displayed text.
    let spans = |preview: &Preview, nav: &Navigation| {
        let highlights = preview.window_highlights().expect("preview highlights");
        let resource = crate::tui::preview::displayed_resource_for_test(nav).unwrap();
        assert!(Arc::ptr_eq(&highlights.resource, &resource));
        highlights
            .spans
            .iter()
            .map(|&(start, end, current)| {
                assert_eq!(&resource.text().unwrap()[start..end], "let");
                (resource.line_column(start).unwrap().0, current)
            })
            .collect::<Vec<_>>()
    };
    let mut preview = Preview::new(PreviewOptions::XREF, origin.clone());
    preview.set_picker_rows(&mut nav, 8);

    // A result in the window's own buffer moves its view in place.
    let listed = vec![(2, 5), (3, 5), (4, 5)];
    preview.select(target(&origin, 3, listed.clone()), &mut nav);
    preview.settle(&mut nav);
    assert_eq!(spans(&preview, &nav), [(2, false), (3, true), (4, false)]);
    let mut canvas = Canvas::new(100, 30);
    canvas.source_search = preview.window_highlights();
    nav.source_view.as_mut().unwrap().draw(&mut canvas).unwrap();
    let face_of_let = |canvas: &Canvas, text: &str| {
        let row = (0..30)
            .find(|row| canvas.row_text(*row).contains(text))
            .unwrap_or_else(|| panic!("{text} is not drawn"));
        let column = canvas.row_text(row).find(text).unwrap();
        canvas.palette.rgb_of(canvas.row(row)[column].bg)
    };
    assert_eq!(
        face_of_let(&canvas, "let item_1 "),
        faces::SEARCH_CURRENT_MATCH.bg
    );
    assert_eq!(face_of_let(&canvas, "let item_0 "), faces::SEARCH_MATCH.bg);
    assert_eq!(face_of_let(&canvas, "let item_5 "), None);

    // Moving within the file moves the current highlight.
    preview.select(target(&origin, 4, listed), &mut nav);
    preview.settle(&mut nav);
    assert_eq!(spans(&preview, &nav), [(2, false), (3, false), (4, true)]);

    // A result in another file loads it, with that file's results.
    let other_key = (other.clone(), None);
    preview.select(target(&other_key, 2, vec![(2, 5), (3, 5)]), &mut nav);
    preview.settle(&mut nav);
    let shown = crate::tui::preview::displayed_resource_for_test(&nav).unwrap();
    assert!(shown.text().unwrap().starts_with("fn other()"));
    assert_eq!(spans(&preview, &nav), [(2, true), (3, false)]);

    // Closing the picker puts the buffer back with nothing highlighted.
    preview.restore(&mut nav);
    assert_eq!(nav.key(), origin);
    assert!(preview.window_highlights().is_none());
}

#[test]
fn g_m_in_a_source_view_previews_restores_and_accepts_its_marks() {
    use crate::tui::{buffer::BufferMarks, mark_picker::Ring};
    let files = Files::new("buffer-ring-source");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    // `G` leaves a mark at line 1, `g` one at the last line.
    let view = nav.source_view.as_mut().unwrap();
    view.handle(press(KeyCode::Char('G'), KeyModifiers::NONE));
    let last = view.mark().source_line;
    view.handle(press(KeyCode::Char('g'), KeyModifiers::NONE));
    assert_eq!(view.own_marks().len(), 2);
    let startup = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", &files.a);
    for cancel in [
        press(KeyCode::Esc, KeyModifiers::NONE),
        press(KeyCode::Char('g'), KeyModifiers::CONTROL),
    ] {
        let mut picker = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
        picker.wait_for_labels();
        let rows = picker_rows(&mut picker);
        assert!(rows[1].contains("fn second"), "newest first: {rows:?}");
        assert!(rows[2].contains("fn first"), "{rows:?}");
        picker.preview.settle(&mut nav);
        assert_eq!(nav.source_view.as_ref().unwrap().mark().source_line, last);
        // Esc and C-g put the view back as it was, marks and all.
        assert!(matches!(
            Box::new(picker).handle(
                cancel,
                &mut nav,
                mark_screen(),
                test_panel_layout(mark_screen()),
            ),
            MarkPickerAction::Closed
        ));
        let view = nav.source_view.as_ref().unwrap();
        assert_eq!(view.mark().source_line, 1);
        assert_eq!(view.own_marks().len(), 2);
        assert!(!view.previewing());
    }
    let mut picker = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
    picker.preview.settle(&mut nav);
    let MarkPickerAction::Accepted(visit) = Box::new(picker).handle(
        press(KeyCode::Enter, KeyModifiers::NONE),
        &mut nav,
        mark_screen(),
        test_panel_layout(mark_screen()),
    ) else {
        panic!("Enter on a previewed mark accepts it");
    };
    finish_pending_visit(&mut nav, visit);
    let view = nav.source_view.as_ref().unwrap();
    assert_eq!(view.mark().source_line, last);
    assert_eq!(
        view.own_marks().len(),
        2,
        "acceptance keeps both local marks"
    );
    let again = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
    assert_eq!(again.matches.len(), 2);
}

#[test]
fn g_m_previews_the_marks_of_a_generated_buffer_from_its_text() {
    use crate::tui::mark_picker::Ring;
    let files = Files::new("buffer-ring-log");
    let mut nav = navigation_at(&files.a);
    let mut log = crate::tui::message_log::MessageLog::default();
    for _ in 0..40 {
        log.push_opened(&files.b);
    }
    let log_path = PathBuf::from(message_log::LOG_PATH);
    let document =
        OutlineDocument::from_source(&crate::mode::LOG_MODE, &log.org_source(), &log_path);
    let mut app = App::from_document(&document, &log_path, WIDTH, HEIGHT);
    app.set_point_row(app.content_range().1 - 1);
    let mark = app.current_mark().unwrap();
    app.buffer.marks().push(mark.clone());
    app.set_point_row(0);
    nav.switch_buffer(
        (log_path.clone(), None),
        Buffer::Document(Box::new(DocumentBuffer::bare(app, Some(document)))),
        Leave::FORWARD,
    );
    let startup = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", &files.a);
    let mut picker = open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap();
    picker.wait_for_labels();
    picker.show_selection(&mut nav, HEIGHT);
    assert!(
        picker.label_job.is_none(),
        "retained *log* labels are ready"
    );
    picker.preview.settle(&mut nav);
    assert_eq!(picker.preview.error, None);
    assert_eq!(nav.app.buffer.path(), log_path);
    assert_eq!(
        nav.app.current_mark().map(|shown| shown.source_line),
        Some(mark.source_line)
    );
    picker.preview.restore(&mut nav);
    assert_eq!(nav.app.cursor, 0);
}

#[test]
fn g_m_typing_and_moving_keep_selection_on_a_bounded_local_ring() {
    use crate::tui::mark_picker::Ring;
    let root = std::env::temp_dir().join(format!("pere-nav-many-marks-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("many.org");
    let title = |index: usize| {
        let word = if index.is_multiple_of(7) {
            "alpha"
        } else {
            "beta"
        };
        format!("Heading {index} {word}")
    };
    let text: String = (0..400)
        .map(|index| format!("* {}\nbody {index}\n", title(index)))
        .collect();
    fs::write(&path, text).unwrap();
    let mut nav = navigation_at(&path);
    // Local history stays bounded and independent of global history.
    for index in 0..64 {
        let mark = heading_mark(&mut nav, &title(index));
        nav.global_marks.push(FileMark {
            target: crate::tui::mark_ring::ReturnTarget::Resource,
            path: path.clone(),
            revision: None,
            mark,
        });
    }
    for index in 200..264 {
        let mark = heading_mark(&mut nav, &title(index));
        nav.app.push_mark(mark);
    }
    nav.app.set_point_row(0);
    let startup = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", &path);
    let mut picker = Box::new(open_mark_picker(&mut nav, &startup, HEIGHT, Ring::Buffer).unwrap());
    picker.wait_for_labels();
    picker.show_selection(&mut nav, HEIGHT);
    assert_eq!(picker.matches.len(), 17);
    let selected_label = |picker: &crate::tui::mark_picker::MarkPicker| {
        picker.labels[picker.matches[picker.selected]].line.clone()
    };
    assert_eq!(selected_label(&picker), "* Heading 263 beta");
    for _ in 0..5 {
        picker = match picker.handle(
            press(KeyCode::Down, KeyModifiers::NONE),
            &mut nav,
            mark_screen(),
            test_panel_layout(mark_screen()),
        ) {
            MarkPickerAction::Keep(picker) => picker,
            _ => panic!("Down keeps the picker open"),
        };
    }
    assert_eq!(selected_label(&picker), "* Heading 258 beta");
    // Typing narrows the list from its newest match; nothing blanks.
    for ch in "alpha".chars() {
        picker = match picker.handle(
            press(KeyCode::Char(ch), KeyModifiers::NONE),
            &mut nav,
            mark_screen(),
            test_panel_layout(mark_screen()),
        ) {
            MarkPickerAction::Keep(picker) => picker,
            _ => panic!("typing keeps the picker open"),
        };
        assert!(!picker.matches.is_empty(), "after {ch:?}");
        assert_eq!(picker.selected, 0);
    }
    let listed: Vec<_> = picker
        .matches
        .iter()
        .map(|index| picker.labels[*index].line.clone())
        .collect();
    assert!(
        listed.iter().all(|line| line.contains("alpha")),
        "{listed:?}"
    );
    assert_eq!(listed.len(), 2, "every seventh heading: {listed:?}");
    assert_eq!(listed[0], "* Heading 259 alpha");
    let rows = picker_rows(&mut picker);
    assert!(rows[0].contains("1/2"), "{rows:?}");
    // Backspace brings the whole list back, and the list stays drawn.
    for _ in 0.."alpha".len() {
        picker = match picker.handle(
            press(KeyCode::Backspace, KeyModifiers::NONE),
            &mut nav,
            mark_screen(),
            test_panel_layout(mark_screen()),
        ) {
            MarkPickerAction::Keep(picker) => picker,
            _ => panic!("Backspace keeps the picker open"),
        };
    }
    assert_eq!(picker.matches.len(), 17);
    assert_eq!(selected_label(&picker), "* Heading 263 beta");
    picker.preview.settle(&mut nav);
    let rows = picker_rows(&mut picker);
    assert!(
        rows[1..=picker.rows(HEIGHT)]
            .iter()
            .all(|row| row.contains("Heading")),
        "{rows:?}"
    );
    assert!(matches!(
        picker.handle(
            press(KeyCode::Esc, KeyModifiers::NONE),
            &mut nav,
            mark_screen(),
            test_panel_layout(mark_screen())
        ),
        MarkPickerAction::Closed
    ));
    assert_eq!(nav.app.cursor, 0);
    assert_eq!(nav.app.picker_rows, None);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_source_mark_in_the_document_mark_picker_previews_and_opens_as_source() {
    let files = Files::new("picker-source");
    let mut nav = navigation_at(&files.a);
    nav.global_marks.push(FileMark::source(
        &files.rust,
        None,
        Mark::source(None, 40, 1, 4),
    ));
    let startup = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, "", &files.a);
    let mut picker = open_mark_picker(
        &mut nav,
        &startup,
        HEIGHT,
        crate::tui::mark_picker::Ring::Global,
    )
    .unwrap();
    picker.wait_for_labels();
    picker.show_selection(&mut nav, HEIGHT);
    // The Org renderer never sees the Rust file: the document stays on
    // screen while the source preview is prepared.
    assert!(picker.preview.waiting());
    assert!(nav.source_view.is_none());
    assert_eq!(nav.app.buffer.path(), files.a);
    picker.preview.settle(&mut nav);
    let view = nav
        .source_view
        .as_ref()
        .expect("a source mark previews as source");
    assert_eq!(view.mark().source_line, 40);
    assert!(view.first_viewport_ready());

    let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let screen = crate::tui::ScreenSize {
        width: WIDTH,
        height: HEIGHT,
    };
    let MarkPickerAction::Accepted(visit) =
        Box::new(picker).handle(enter, &mut nav, screen, test_panel_layout(screen))
    else {
        panic!("Enter on a previewed mark accepts it");
    };
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.rust);
    assert_eq!(nav.source_view.as_ref().unwrap().mark().source_line, 40);
    assert!(nav.app.source.is_empty());
    assert!(nav.buffers.contains(&(files.a.clone(), None)));
}

#[test]
fn an_edit_saved_while_the_file_is_on_screen_is_read_again() {
    let files = Files::new("edited-on-screen");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    let original = nav.resource_snapshot().unwrap().0;
    // M-RET, edit and save in the editor while the files are on screen.
    for path in [&files.rust, &files.b] {
        let file = fs::File::options().append(true).open(path).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(60))
            .unwrap();
    }
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert!(!Arc::ptr_eq(&original, &nav.resource_snapshot().unwrap().0));
    // A document read after the save comes back as buried.
    nav.follow_now(&link_to(&files.a, None)).unwrap();
    assert!(nav.reuse(&(files.b.clone(), None)).is_some());
}

#[test]
fn buried_source_views_park_workers_and_eviction_releases_them() {
    let files = Files::new("threads");
    let count = MAX_BURIED + 14;
    let mut buffers = BufferList::default();
    let mut tokens = Vec::new();
    for index in 0..count {
        let path = files.root.join(format!("f{index}.rs"));
        fs::write(&path, "fn a() {}\nfn b() {}\n".repeat(200)).unwrap();
        let view = open_source(&path);
        tokens.push(view.highlight_worker_token());
        buffers.bury((path, None), Buffer::Source(Box::new(view)));
    }
    // Each retained buffer owns one parked worker; evicted buffers release both.
    let workers = |tokens: &[std::sync::Weak<()>]| {
        tokens
            .iter()
            .map(|token| token.strong_count())
            .collect::<Vec<_>>()
    };
    let settled = |holders: &[usize]| {
        holders[..count - MAX_BURIED]
            .iter()
            .all(|holders| *holders == 0)
            && holders[count - MAX_BURIED..]
                .iter()
                .all(|holders| *holders == 2)
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !settled(&workers(&tokens)) {
        assert!(
            Instant::now() < deadline,
            "workers still running: {:?}",
            workers(&tokens)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let holders = workers(&tokens);
    // The oldest buffers were dropped; the most recent retain idle workers.
    assert_eq!(
        holders.iter().filter(|holders| **holders == 2).count(),
        MAX_BURIED
    );
    assert!(
        holders[..count - MAX_BURIED]
            .iter()
            .all(|holders| *holders == 0)
    );
    assert_eq!(buffers.buried.len(), MAX_BURIED);

    // Showing a buried view wakes the same worker and colors its rows.
    let key = (files.root.join(format!("f{}.rs", count - 1)), None);
    let Some(Buffer::Source(view)) = buffers.take(&key).map(|p| p.split().1) else {
        panic!("the newest buffer stays buried");
    };
    let mut nav = navigation_at(&files.a);
    nav.switch_buffer(key, Buffer::Source(view), Leave::FORWARD);
    assert_eq!(tokens[count - 1].strong_count(), 2);
    let view = nav.source_view.as_mut().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while view.waiting() {
        assert!(Instant::now() < deadline, "rows did not come back");
        view.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut frame = crate::tui::canvas::Canvas::new(200, 60);
    view.draw(&mut frame).unwrap();
    assert!((0..frame.height()).any(|row| appearance::row_has_rgb_foreground(&frame, row)));
}

#[test]
fn a_file_changed_on_disk_is_read_again() {
    let files = Files::new("changed");
    let mut nav = navigation_at(&files.a);
    arrange_a(&mut nav.app);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let file = fs::File::options().append(true).open(&files.a).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    let original = nav
        .buffers
        .buried
        .iter()
        .find(|entry| entry.key.0 == files.a)
        .unwrap()
        .buffer
        .payload()
        .resource_data();
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert!(!Arc::ptr_eq(&original, &nav.resource_snapshot().unwrap().0));
}

/// Session data with an empty log, for tests that reach no generated
/// buffer.
fn no_session() -> SessionData<'static> {
    SessionData::with_log(Box::leak(Box::default()))
}

fn window_order(nav: &Navigation) -> Vec<PathBuf> {
    nav.window_buffers
        .iter()
        .map(|entry| entry.path.clone())
        .collect()
}

fn step(nav: &mut Navigation, back: bool) {
    let visit = nav
        .step_buffer(back, None, &no_session(), WIDTH, HEIGHT)
        .expect("another buffer");
    finish_pending_visit(nav, visit);
}

#[test]
fn brackets_walk_the_window_buffers_without_reordering_them() {
    let files = Files::new("step");
    let mut nav = navigation_at(&files.a);
    arrange_a(&mut nav.app);
    let left_a = document_state(&nav.app);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    nav.app.set_fold(Some(true));
    let left_b = document_state(&nav.app);
    files.show_rust(&mut nav);
    let view = nav.source_view.as_mut().unwrap();
    view.set_fold_for_test(0, true);
    view.go_to(40);
    let left_rust = view.view_state();
    let order = vec![files.rust.clone(), files.b.clone(), files.a.clone()];
    assert_eq!(window_order(&nav), order);
    let history = nav.file_history.len();

    // `[` `[` walks back two, `]` `]` forward again, each as left.
    step(&mut nav, true);
    assert_eq!(nav.current_path, files.b);
    assert_eq!(document_state(&nav.app), left_b);
    step(&mut nav, true);
    assert_eq!(nav.current_path, files.a);
    assert_eq!(document_state(&nav.app), left_a);
    step(&mut nav, false);
    assert_eq!(nav.current_path, files.b);
    assert_eq!(document_state(&nav.app), left_b);
    step(&mut nav, false);
    assert_eq!(nav.current_path, files.rust);
    assert_eq!(nav.source_view.as_ref().unwrap().view_state(), left_rust);
    assert_eq!(window_order(&nav), order);
    // Stepping records no `q` history.
    assert_eq!(nav.file_history.len(), history);

    // Both ends wrap.
    step(&mut nav, false);
    assert_eq!(nav.current_path, files.a);
    step(&mut nav, true);
    assert_eq!(nav.current_path, files.rust);
    assert_eq!(window_order(&nav), order);
}

#[test]
fn another_switch_after_stepping_puts_its_buffer_first() {
    let files = Files::new("step-switch");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    files.show_rust(&mut nav);
    step(&mut nav, true);
    step(&mut nav, true);
    assert_eq!(nav.current_path, files.a);
    // A link from the stepped-to buffer: the link's buffer first, then
    // the one it left, then the rest in their old order.
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert_eq!(
        window_order(&nav),
        vec![files.b.clone(), files.a.clone(), files.rust.clone()]
    );
    step(&mut nav, true);
    assert_eq!(nav.current_path, files.a);
    // `q` still walks the link history, which the steps left alone:
    // b.org was left by a link last, from a.org.
    step(&mut nav, false);
    assert_eq!(nav.current_path, files.b);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert_eq!(
        window_order(&nav),
        vec![files.a.clone(), files.b.clone(), files.rust.clone()]
    );
}

#[test]
fn generated_open_and_refresh_keep_complete_view_until_worker_publication() {
    let files = Files::new("generated-worker-publication");
    let mut log = MessageLog::default();
    log.push("initial log entry".to_owned());
    let statistics = crate::document::prepared_text::Projection::plain(
        "* Interaction statistics\nA complete statistics snapshot\n".into(),
    );
    let statistics = std::sync::Arc::new(statistics);
    for path in [
        crate::mode::LOG_PATH,
        crate::mode::HELP_PATH,
        crate::mode::INTERACTION_STATS_PATH,
    ] {
        let mut nav = navigation_at(&files.a);
        let before = nav.app.source.to_string();
        let mut session = SessionData::with_log(&log);
        session.interaction_statistics = Some((1, &statistics));
        let release = hold_next_worker(HeldWorker::Generated);
        nav.open_generated(Path::new(path), &session, WIDTH, HEIGHT);
        assert_eq!(nav.current_path, files.a);
        assert_eq!(&*nav.app.source, before);
        let mut canvas = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
        nav.app.draw(&mut canvas).unwrap();
        assert!(pere_text::strip_ansi(&canvas.ansi()).contains("Alpha"));
        assert!(nav.pending_source_open.is_some());
        release.send(()).unwrap();
        nav.finish_generated_for_test(WIDTH, HEIGHT);
        assert_eq!(nav.current_path, Path::new(path));
        assert!(!nav.app.source.is_empty());

        // Force a new revision for fixed generators too; the existing view
        // must remain authoritative while its replacement is being prepared.
        nav.generated_at.remove(Path::new(path));
        let before = nav.app.source.to_string();
        let cursor = nav.app.cursor;
        let top = nav.app.top;
        let release = hold_next_worker(HeldWorker::Generated);
        assert!(nav.refresh_generated(&session));
        assert_eq!(&*nav.app.source, before);
        let mut canvas = crate::tui::canvas::Canvas::new(WIDTH, HEIGHT);
        nav.app.draw(&mut canvas).unwrap();
        assert!(!pere_text::strip_ansi(&canvas.ansi()).trim().is_empty());
        assert_eq!((nav.app.cursor, nav.app.top), (cursor, top));
        release.send(()).unwrap();
        nav.finish_generated_for_test(WIDTH, HEIGHT);
        assert!(!nav.app.source.is_empty());
        assert_eq!((nav.app.cursor, nav.app.top), (cursor, top));
    }
}

#[test]
fn newer_generated_refresh_cancels_the_previous_request() {
    let files = Files::new("generated-worker-supersede");
    let mut nav = navigation_at(&files.a);
    let mut log = MessageLog::default();
    log.push("initial".to_owned());
    nav.open_generated(
        Path::new(crate::mode::LOG_PATH),
        &SessionData::with_log(&log),
        WIDTH,
        HEIGHT,
    );
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    let before = nav.app.source.to_string();
    log.push("old pending entry".to_owned());
    let release = hold_next_worker(HeldWorker::Generated);
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    let first = nav.pending_source_open.as_ref().unwrap().request();
    log.push("newest entry".to_owned());
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    assert_ne!(nav.pending_source_open.as_ref().unwrap().request(), first);
    assert_eq!(&*nav.app.source, before);
    drop(release);
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    assert!(nav.app.source.contains("newest entry"));
    assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
}

#[test]
fn generated_refresh_rejects_a_changed_point_and_retries() {
    let files = Files::new("generated-refresh-stale-point");
    let mut nav = navigation_at(&files.a);
    let mut log = MessageLog::default();
    for n in 0..20 {
        log.push(format!("entry {n}"));
    }
    nav.open_generated(
        Path::new(crate::mode::LOG_PATH),
        &SessionData::with_log(&log),
        WIDTH,
        HEIGHT,
    );
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    nav.app.set_point_row(2);
    let old = nav.app.buffer.prepared_document().revision();
    log.push("new entry".to_owned());
    let release = hold_next_worker(HeldWorker::Generated);
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.app.set_point_row(4);
    release.send(()).unwrap();
    let ready = poll_until(|| nav.poll_open_job(), "stale generated refresh");
    assert!(matches!(
        nav.finish_open(ready.result.unwrap(), WIDTH, HEIGHT),
        Ok(Finished::Done(_))
    ));
    assert_eq!(nav.app.buffer.prepared_document().revision(), old);
    assert_eq!(nav.app.cursor, 4);
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    assert_ne!(nav.app.buffer.prepared_document().revision(), old);
    assert_eq!(nav.app.cursor, 4);
}

#[test]
fn generated_refresh_prepares_attached_peers_on_the_worker() {
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    let files = Files::new("generated-refresh-peer");
    let mut nav = navigation_at(&files.a);
    let mut log = MessageLog::default();
    for n in 0..20 {
        log.push(format!("entry {n}"));
    }
    nav.open_generated(
        Path::new(crate::mode::LOG_PATH),
        &SessionData::with_log(&log),
        WIDTH,
        HEIGHT,
    );
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    let peer = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.attach_window(peer, 54, 12).unwrap();
    let Buffer::Document(document) = &mut nav.attached_window_mut(peer).unwrap().view else {
        panic!("document peer");
    };
    document.app.set_point_row(3);
    let previous = document.app.buffer.prepared_document().revision();
    log.push("new peer entry".to_owned());
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    let Buffer::Document(document) = &nav.attached_window_mut(peer).unwrap().view else {
        panic!("document peer");
    };
    assert_ne!(document.app.buffer.prepared_document().revision(), previous);
    assert!(document.app.source.contains("new peer entry"));
    assert_eq!(document.app.cursor, 3);
    assert_eq!((document.app.width, document.app.height), (54, 12));
}

#[test]
fn generated_refresh_does_not_replace_an_unrelated_open() {
    let files = Files::new("generated-refresh-unrelated-open");
    let mut nav = navigation_at(&files.a);
    let mut log = MessageLog::default();
    log.push("initial".to_owned());
    nav.open_generated(
        Path::new(crate::mode::LOG_PATH),
        &SessionData::with_log(&log),
        WIDTH,
        HEIGHT,
    );
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    log.push("changed".to_owned());
    let release_generated = hold_next_worker(HeldWorker::Generated);
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    let (release, wait) = mpsc::channel::<()>();
    nav.pending_source_open = Some(OpenJob::spawn("other".into(), "test open", move |_| {
        let _ = wait.recv();
        Err("test complete".to_owned())
    }));
    assert!(!nav.generated_refresh_pending());
    log.push("newer input cannot cancel the ordinary slot".to_owned());
    assert!(!nav.recapture_generated(&SessionData::with_log(&log)));
    assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
    assert_eq!(
        nav.pending_source_open.as_ref().unwrap().request(),
        super::super::async_open::OpenRequest::Ordinary
    );
    drop(release_generated);
    drop(release);
    nav.pending_source_open = None;
}

#[test]
fn the_log_takes_part_and_is_rebuilt_only_when_it_changed() {
    let files = Files::new("step-log");
    let mut nav = navigation_at(&files.a);
    let log_path = PathBuf::from(message_log::LOG_PATH);
    let mut log = message_log::MessageLog::default();
    log.push("first".to_owned());
    let contents = OutlineDocument::from_source(mode_for(&log_path), &log.org_source(), &log_path);
    let app = App::from_document(&contents, &log_path, WIDTH, HEIGHT);
    nav.switch_buffer(
        (log_path.clone(), None),
        Buffer::Document(Box::new(DocumentBuffer::new(app, contents))),
        Leave::FORWARD,
    );
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert_eq!(
        window_order(&nav),
        vec![files.b.clone(), log_path.clone(), files.a.clone()]
    );
    // Unchanged, the buried log comes back as it was left.
    let visit = nav
        .step_buffer(true, None, &SessionData::with_log(&log), WIDTH, HEIGHT)
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, log_path);
    assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
    // A new entry rebuilds it once.
    log.push("second".to_owned());
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    assert!(nav.app.source.contains("second"));
    assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
    step(&mut nav, true);
    assert_eq!(nav.current_path, files.a);
}

#[test]
fn refreshing_a_generated_buffer_closes_its_explicit_inspection_with_its_space() {
    use crate::document::actions::{ActionDocument, ActionId, ActionProvider};
    struct Detail;
    impl ActionProvider for Detail {
        fn prepare(
            &self,
            _: ActionId,
            _: &crate::worker::WorkerPermit,
        ) -> Result<ActionDocument, String> {
            Ok(ActionDocument {
                label: "*detail*".into(),
                projection: crate::document::prepared_text::Projection::plain("Details".into()),
            })
        }
    }
    let files = Files::new("generated-refresh-inspection");
    let mut nav = navigation_at(&files.a);
    let path = Path::new(crate::mode::LOG_PATH);
    let mut log = MessageLog::default();
    log.push("first".to_owned());
    nav.open_generated(path, &SessionData::with_log(&log), WIDTH, HEIGHT);
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    nav.app
        .show_prepared_action(crate::tui::prepared_action::Action {
            provider: std::sync::Arc::new(Detail),
            id: ActionId(0),
        });
    assert!(nav.app.explicit_preview());
    assert!(nav.app.frame_layout().link_preview.is_some());
    log.push("second".to_owned());
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    // The pane's content and its reserved space leave together.
    assert!(!nav.app.explicit_preview());
    assert!(nav.app.link_preview.is_none());
    assert_eq!(
        nav.app.link_preview_space,
        crate::tui::window::LinkPreviewSpace::Disabled
    );
    assert!(nav.app.frame_layout().link_preview.is_none());
}

#[test]
fn refreshed_generated_snapshot_returns_without_reopening_a_file() {
    let files = Files::new("generated-refresh-return");
    let mut nav = navigation_at(&files.a);
    let path = Path::new(crate::mode::LOG_PATH);
    let mut log = MessageLog::default();
    log.push("first".to_owned());
    nav.open_generated(path, &SessionData::with_log(&log), WIDTH, HEIGHT);
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    let original = nav.app.buffer.prepared_document().revision();
    log.push("a second entry changes the generated snapshot length".to_owned());
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    let refreshed = nav.app.buffer.prepared_document().clone();
    assert_ne!(original, refreshed.revision());
    assert_eq!(
        nav.switched_source.as_ref().unwrap().revision(),
        refreshed.revision()
    );
    assert!(Arc::ptr_eq(
        &nav.resource_snapshot().unwrap().0,
        refreshed.resource()
    ));
    let state = document_state(&nav.app);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, path);
    assert_eq!(
        nav.app.buffer.prepared_document().revision(),
        refreshed.revision()
    );
    assert_eq!(document_state(&nav.app), state);
    assert!(Arc::ptr_eq(
        &nav.resource_snapshot().unwrap().0,
        refreshed.resource()
    ));
}

#[test]
fn generated_refresh_retains_launch_directory_and_ordinary_buffer_defaults() {
    let files = Files::new("generated-directory");
    let mut nav = navigation_at(&files.a);
    let defaults = Arc::new(crate::resource::NavigationContext {
        directory: files.root.join("launch"),
        project_root: None,
    });
    let path = Path::new(crate::mode::LOG_PATH);
    let mut log = message_log::MessageLog::default();
    log.push("before".to_owned());
    let mut session = SessionData::with_log(&log);
    session.navigation = Some(&defaults);
    nav.open_generated(path, &session, WIDTH, HEIGHT);
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    let id = nav.selected_id;
    let old = nav.app.buffer.prepared_document().revision();
    assert!(Arc::ptr_eq(
        &nav.filesystem_navigation_context().unwrap(),
        &defaults
    ));
    log.push("after".to_owned());
    let mut session = SessionData::with_log(&log);
    session.navigation = Some(&defaults);
    assert!(nav.refresh_generated(&session));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    assert_ne!(nav.app.buffer.prepared_document().revision(), old);
    assert_eq!(nav.selected_id, id);
    assert!(Arc::ptr_eq(
        nav.app
            .buffer
            .prepared_document()
            .resource()
            .navigation
            .as_ref()
            .unwrap(),
        &defaults
    ));
    let picker = super::super::file_picker::FilePicker::with_navigation(
        path,
        &[],
        nav.known_absent(),
        nav.key(),
        nav.filesystem_navigation_context().as_deref(),
        crate::test_fixtures::catalog(),
    );
    assert_eq!(picker.root(), defaults.directory);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
    assert!(nav.filesystem_navigation_context().is_none());
}

/// A second generated buffer takes the same generic paths as `*log*`:
/// `refresh_generated` follows the data its mode's generator reads, and
/// `[` `]` generate it again once it is no longer buried.
#[test]
fn a_second_generated_buffer_is_refreshed_and_stepped_to_through_its_mode() {
    let files = Files::new("step-tally");
    let mut nav = navigation_at(&files.a);
    let tally = PathBuf::from(crate::mode::TALLY_PATH);
    let mut log = MessageLog::default();
    log.push("first".to_owned());
    let app = App::new("", &tally, WIDTH, HEIGHT);
    nav.switch_buffer(
        (tally.clone(), None),
        Buffer::Document(Box::new(DocumentBuffer::bare(app, None))),
        Leave::FORWARD,
    );
    assert!(nav.shows_generated());
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    assert!(nav.app.source.contains("1 messages"), "{}", nav.app.source);
    assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert_eq!(
        window_order(&nav),
        vec![files.b.clone(), tally.clone(), files.a.clone()]
    );
    // No longer buried, it is generated again from the current data.
    assert!(nav.buffers.take(&(tally.clone(), None)).is_some());
    log.push("second".to_owned());
    let visit = nav
        .step_buffer(true, None, &SessionData::with_log(&log), WIDTH, HEIGHT)
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, tally);
    assert!(nav.app.source.contains("2 messages"), "{}", nav.app.source);
    // Generated at the data's version, it waits for the next change.
    assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
    log.push("third".to_owned());
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    assert!(nav.app.source.contains("3 messages"), "{}", nav.app.source);
}

/// A message raised in a shown `*log*` (a click on a link there) adds an
/// entry; the refresh that shows the entry keeps the message on screen.
#[test]
fn a_generated_buffer_refresh_keeps_its_echo_message() {
    let files = Files::new("refresh-echo");
    let mut nav = navigation_at(&files.a);
    let log_path = PathBuf::from(message_log::LOG_PATH);
    let mut log = MessageLog::default();
    log.push("first".to_owned());
    let app = App::new("", &log_path, WIDTH, HEIGHT);
    nav.switch_buffer(
        (log_path, None),
        Buffer::Document(Box::new(DocumentBuffer::bare(app, None))),
        Leave::FORWARD,
    );
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    nav.app.echo_message = Some("Open link in browser? y/N".to_owned().into());
    log.note_echo("Open link in browser? y/N", EchoKind::Logged);
    assert!(nav.refresh_generated(&SessionData::with_log(&log)));
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    assert!(nav.app.source.contains("Open link"), "{}", nav.app.source);
    assert_eq!(
        nav.app.echo_message.as_deref(),
        Some("Open link in browser? y/N")
    );
}

/// A picker previews a generated buffer in the window while the window
/// still holds another buffer: the refresh leaves the preview's text,
/// made for the buffer the picker opened from, as it is.
#[test]
fn a_previewed_generated_buffer_is_not_regenerated() {
    let files = Files::new("preview-generated");
    let mut nav = navigation_at(&files.a);
    let tally = PathBuf::from(crate::mode::TALLY_PATH);
    let mut log = MessageLog::default();
    log.push("first".to_owned());
    let preview = App::new("* Preview\n", &tally, WIDTH, HEIGHT);
    let (origin, _, _) = nav.replace_window(preview, None, None);
    assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
    assert!(nav.app.source.contains("Preview"), "{}", nav.app.source);
    nav.replace_window(origin, None, None);
    assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
}

#[test]
fn a_step_continues_from_a_cancelled_one_and_one_buffer_has_no_other() {
    let files = Files::new("step-cancel");
    let mut nav = navigation_at(&files.a);
    assert!(
        nav.step_buffer(true, None, &no_session(), WIDTH, HEIGHT)
            .is_none()
    );
    assert_eq!(nav.app.echo_message.as_deref(), Some("No other buffer"));
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    files.show_rust(&mut nav);
    // A `[` whose target (b.org) never showed: the next `[` goes on.
    let visit = nav
        .step_buffer(
            true,
            Some(&(files.b.clone(), None)),
            &no_session(),
            WIDTH,
            HEIGHT,
        )
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
}

#[test]
fn a_deleted_buffer_can_be_stepped_to_from_its_retained_copy() {
    let files = Files::new("step-gone");
    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    step(&mut nav, true);
    fs::remove_file(&files.b).unwrap();
    let visit = nav
        .step_buffer(false, None, &no_session(), WIDTH, HEIGHT)
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.b);
    assert_eq!(window_order(&nav), vec![files.b.clone(), files.a.clone()]);
    let visit = nav
        .step_buffer(true, None, &no_session(), WIDTH, HEIGHT)
        .unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, files.a);
}
fn shown_runtime(nav: &Navigation) -> super::super::buffer_store::RuntimeId {
    nav.displayed_identity.as_ref().unwrap().runtime().unwrap()
}

#[test]
fn checked_out_source_resize_publishes_fold_edits_only_after_ui_return() {
    use super::super::buffer_store::Availability;
    use super::super::window::{FrameId, WindowId, WindowRef};
    for install in [false, true] {
        let files = Files::new(if install {
            "resize-fold-return"
        } else {
            "resize-fold-cancel"
        });
        let mut nav = navigation_at(&files.a);
        files.show_rust(&mut nav);
        let runtime = shown_runtime(&nav);
        let source = nav.source_view.as_mut().unwrap();
        source.handle(press(KeyCode::Left, KeyModifiers::NONE));
        assert!(source.view_state().2.contains(&0));
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, 12).unwrap();
        let (key, provider) = nav.take_shown().unwrap();
        let provider = provider
            .map(|buffer| match buffer {
                Buffer::Source(view) => view,
                _ => panic!("source"),
            })
            .begin_work()
            .unwrap_or_else(|_| panic!("UI provider"));
        let job = super::super::async_open::prepare_resized_visit(
            provider,
            Mark::source(None, 40, 1, 2),
            54,
            12,
            true,
        );
        let result = poll_until(|| job.poll(), "resize worker").unwrap();
        assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
        let Buffer::Source(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
            panic!("source peer")
        };
        peer.refresh_buffer_state();
        assert!(
            peer.view_state().2.contains(&0),
            "prepared reveal is not buffer authority"
        );
        if install {
            let Opened::Source(provider, _) = result else {
                panic!("source result")
            };
            assert!(
                !provider.view_state().2.contains(&0),
                "local mark preparation revealed its target"
            );
            nav.show(key, provider.map(Buffer::Source));
            assert_eq!(nav.store.validate(runtime), Ok(Availability::Ui));
        } else {
            drop(result);
        }
        drop(job);
        let Buffer::Source(peer) = &mut nav.attached_window_mut(reference).unwrap().view else {
            panic!("source peer")
        };
        peer.refresh_buffer_state();
        assert_eq!(peer.view_state().2.contains(&0), !install);
    }
}

#[test]
fn identity_borrowed_source_open_returns_same_runtime_only_after_install() {
    use super::super::buffer_store::Availability;
    let files = Files::new("identity-source-return");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    let runtime = shown_runtime(&nav);
    nav.switch_buffer(
        (files.b.clone(), None),
        Buffer::Document(Box::new(open_document(&files.b))),
        Leave::FORWARD,
    );
    let Follow::Open(job) = nav
        .follow_source_link(link_to(&files.rust, None), WIDTH, HEIGHT)
        .unwrap()
    else {
        panic!("buried source must prepare on worker")
    };
    assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
    let result = wait_for_opened(&job);
    assert_eq!(
        nav.store.validate(runtime),
        Ok(Availability::CheckedOut),
        "polling is not installation"
    );
    nav.finish_open(result, WIDTH, HEIGHT).unwrap();
    assert_eq!(shown_runtime(&nav), runtime);
    assert_eq!(nav.selected_id, Some(runtime.buffer));
    assert_eq!(nav.store.validate(runtime), Ok(Availability::Ui));
    assert!(nav.source_view.is_some());
}

#[test]
fn pending_source_return_keeps_owner_until_ready_geometry_is_adopted() {
    use super::super::buffer_store::Availability;
    use super::readiness::VisitUpdate;
    let files = Files::new("pending-source-return-geometry");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    let runtime = shown_runtime(&nav);
    let saved = nav.location();
    nav.switch_buffer(
        (files.b.clone(), None),
        Buffer::Document(Box::new(open_document(&files.b))),
        Leave::FORWARD,
    );
    let Visit::Pending(pending) = nav.visit(saved, Return::Step, WIDTH, HEIGHT) else {
        panic!("buried source must return through its UI-owned pending visit")
    };
    let mut slot = Some(pending);
    slot.as_mut().unwrap().job.wait_ready();
    assert_eq!(nav.current_path, files.b);
    assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
    let size = super::super::ScreenSize {
        width: 54,
        height: 20,
    };
    assert!(matches!(
        nav.poll_visit(&mut slot, size),
        Some(VisitUpdate::Retrying { redraw: true })
    ));
    assert_eq!(
        nav.current_path, files.b,
        "completion cannot bypass resize readiness"
    );
    assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
    slot.as_mut().unwrap().job.wait_ready();
    assert!(matches!(
        nav.poll_visit(&mut slot, size),
        Some(VisitUpdate::Returned { document: false })
    ));
    assert!(slot.is_none());
    assert_eq!(nav.current_path, files.rust);
    assert_eq!(shown_runtime(&nav), runtime);
    assert_eq!(nav.store.validate(runtime), Ok(Availability::Ui));
    let view = nav.source_view.as_ref().unwrap();
    let (width, height, _, _) = view.panel_geometry();
    assert_eq!((width, height), (54, 20));
    assert!(view.first_viewport_ready());
}

#[test]
fn identity_revoked_source_return_preserves_current_owner_and_launch_slots() {
    let files = Files::new("identity-source-revoked");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    let old = shown_runtime(&nav);
    nav.switch_buffer(
        (files.b.clone(), None),
        Buffer::Document(Box::new(open_document(&files.b))),
        Leave::FORWARD,
    );
    let current = shown_runtime(&nav);
    let Follow::Open(job) = nav
        .follow_source_link(link_to(&files.rust, None), WIDTH, HEIGHT)
        .unwrap()
    else {
        panic!("worker expected")
    };
    let result = wait_for_opened(&job);
    nav.store.kill(old.buffer).unwrap();
    let reopened = nav.admit_provider(
        Buffer::Source(Box::new(open_source(&files.rust))).into_owned(&(files.rust.clone(), None)),
    );
    assert_ne!(reopened.runtime().unwrap().buffer, old.buffer);
    assert!(nav.finish_open(result, WIDTH, HEIGHT).is_err());
    assert_eq!(shown_runtime(&nav), current);
    assert_eq!(nav.current_path, files.b);
    assert!(nav.source_view.is_none());
    assert!(nav.stage_rx.is_none());
    assert!(nav.store.validate(old).is_err());
    drop(reopened);
}

#[test]
fn identity_partial_document_worker_rebuild_retains_nonce() {
    use super::super::buffer_store::Availability;
    let files = Files::new("identity-partial-rebuild");
    let mut nav = navigation_at(&files.a);
    let runtime = shown_runtime(&nav);
    let (key, provider) = nav.take_shown().unwrap();
    let provider = provider.map(|buffer| {
        let Buffer::Document(mut document) = buffer else {
            unreachable!()
        };
        document.app = App::new("* Alpha\nalpha body\n", &files.a, WIDTH, HEIGHT);
        document.partial_zoom = true;
        Buffer::Document(document)
    });
    nav.buffers.bury(key, provider);
    nav.show(
        (files.b.clone(), None),
        Buffer::Document(Box::new(open_document(&files.b))),
    );
    let job = nav.document_job(link_to(&files.a, Some("*Gamma")), None, WIDTH, HEIGHT);
    assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
    let result = wait_for_opened(&job);
    let Opened::RetainedDocumentOpen(retained) = &result else {
        panic!("retained document result expected")
    };
    let doc = &retained.opened;
    assert_eq!(doc.buffer.runtime(), Some(runtime));
    assert!(doc.buffer.app.source.contains("Gamma"));
    assert_eq!(nav.store.validate(runtime), Ok(Availability::CheckedOut));
    nav.finish_open(result, WIDTH, HEIGHT).unwrap();
    assert_eq!(shown_runtime(&nav), runtime);
    assert_eq!(nav.store.validate(runtime), Ok(Availability::Ui));
}

#[test]
fn identity_preview_selection_display_and_canonical_are_distinct() {
    let files = Files::new("identity-preview-origin");
    let mut nav = navigation_at(&files.a);
    let origin = shown_runtime(&nav);
    let mut picker =
        FilePicker::marked_buffers(&files.a, std::slice::from_ref(&files.b), nav.key());
    picker.show_selection(&mut nav, &no_session(), HEIGHT);
    picker.preview.settle(&mut nav);
    let preview = shown_runtime(&nav);
    assert_ne!(preview.buffer, origin.buffer);
    assert_eq!(nav.selected_id, Some(origin.buffer));
    assert_eq!(nav.current_path, files.a);
    assert_eq!(
        nav.store.resource(preview.buffer).unwrap(),
        &ResourceKey(files.b.clone(), None)
    );
    assert_eq!(
        nav.store.canonical(&ResourceKey(files.b.clone(), None)),
        None,
        "first visible preview is an association, not ordinary canonical selection"
    );
    picker.preview.restore(&mut nav);
    assert_eq!(shown_runtime(&nav), origin);
    assert!(
        nav.store.resource(preview.buffer).is_err(),
        "closing the fresh preview disposes its sole runtime"
    );
    picker.show_selection(&mut nav, &no_session(), HEIGHT);
    picker.preview.settle(&mut nav);
    let accepted = shown_runtime(&nav);
    let (key, provider) = picker.preview.accept(&mut nav).unwrap();
    assert_eq!(
        shown_runtime(&nav),
        origin,
        "accept first restores the real origin"
    );
    nav.accept_picked(key, provider);
    assert_eq!(shown_runtime(&nav), accepted);
    assert_eq!(nav.selected_id, Some(accepted.buffer));
    assert_eq!(
        nav.store.canonical(&ResourceKey(files.b.clone(), None)),
        Some(accepted.buffer)
    );
}

#[test]
fn identity_split_join_rejects_distinct_provisional_parts_without_losing_them() {
    let files = Files::new("identity-provisional-join");
    let key = (files.a.clone(), None);
    let (first, first_parts) = PreviewedBuffer::split(
        key.clone(),
        Buffer::Document(Box::new(open_document(&files.a))).into_owned(&key),
    );
    let (second, second_parts) = PreviewedBuffer::split(
        key.clone(),
        Buffer::Document(Box::new(open_document(&files.a))).into_owned(&key),
    );
    let error = match first.join(second_parts) {
        Err(error) => error,
        Ok(_) => panic!("distinct provisional payloads must not join"),
    };
    assert!(error.rest.join(first_parts).is_ok());
    assert!(second.join(error.parts).is_ok());
}

#[test]
fn identity_mode_replacement_keeps_buffer_and_admits_nonce_before_old_disposal() {
    let files = Files::new("identity-mode-membership");
    let mut nav = navigation_at(&files.a);
    let initial = shown_runtime(&nav);
    let raw_resource = nav.app.buffer.resource().clone();
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let alternate = shown_runtime(&nav);
    assert!(std::sync::Arc::ptr_eq(
        nav.source_view.as_ref().unwrap().buffer.resource(),
        &raw_resource
    ));
    assert_eq!(alternate.buffer, initial.buffer);
    assert_ne!(alternate, initial);
    assert!(nav.store.validate(initial).is_ok());
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    assert_eq!(shown_runtime(&nav), initial);
    assert!(std::sync::Arc::ptr_eq(
        nav.app.buffer.resource(),
        &raw_resource
    ));
    let visit = nav.set_major_mode(&pere_syntax::prog::TEXT_MODE, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let replaced = shown_runtime(&nav);
    assert_eq!(replaced.buffer, initial.buffer);
    assert_ne!(replaced, initial);
    assert!(nav.store.validate(initial).is_err());
    assert!(nav.store.validate(alternate).is_err());
    assert!(nav.store.validate(replaced).is_ok());
}

#[test]
fn identity_same_resource_source_mode_change_admits_new_interpretation() {
    let files = Files::new("identity-source-mode-change");
    let mut nav = navigation_at(&files.a);
    let source = SourceView::open_in_mode(
        &link_to(&files.rust, None),
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        WIDTH,
        HEIGHT,
    )
    .unwrap();
    nav.switch_buffer(
        (files.rust.clone(), None),
        Buffer::Source(Box::new(source)),
        Leave::FORWARD,
    );
    let previous = shown_runtime(&nav);
    nav.finish_source_open(open_source(&files.rust));
    let next = shown_runtime(&nav);
    assert_eq!(previous.buffer, next.buffer);
    assert_ne!(previous, next);
    assert!(nav.store.validate(previous).is_err());
    assert_eq!(nav.store.interpretation(next), Ok(nav.major_mode()));
}
#[test]
fn identity_retention_eviction_releases_runtime_not_surviving_alternate_buffer() {
    let files = Files::new("identity-retention");
    let mut nav = navigation_at(&files.a);
    let original = shown_runtime(&nav);
    let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    let ordinary = shown_runtime(&nav);
    for index in 0..=MAX_BURIED {
        let key = (files.root.join(format!("retained-{index}.org")), None);
        let app = App::new("* Retained\n", &key.0, WIDTH, HEIGHT);
        nav.switch_buffer(
            key,
            Buffer::Document(Box::new(DocumentBuffer::bare(app, None))),
            Leave::FORWARD,
        );
    }
    assert_eq!(nav.buffers.buried.len(), MAX_BURIED);
    assert!(nav.store.validate(ordinary).is_err());
    assert!(nav.store.validate(original).is_ok());
    assert_eq!(
        nav.store.canonical(&ResourceKey(files.a.clone(), None)),
        Some(original.buffer)
    );
    nav.forget_killed_buffer(&(files.a.clone(), None));
    assert!(nav.store.validate(original).is_err());
    let provider = nav.admit_provider(
        Buffer::Document(Box::new(open_document(&files.a))).into_owned(&(files.a.clone(), None)),
    );
    assert_ne!(provider.runtime().unwrap().buffer, original.buffer);
}

#[test]
fn killing_a_buffer_drops_its_buffer_local_mode_toggles() {
    let files = Files::new("survey-toggle-kill");
    let mut nav = navigation_at(&files.a);
    let id = nav.selected_id.unwrap();
    let survey = crate::tui::survey::tests::survey_mode();
    assert!(nav.toggle_buffer_mode(survey).is_some());
    assert_eq!(nav.buffer_modes.buffers_for_test(), [id]);
    nav.forget_killed_buffer(&(files.a.clone(), None));
    assert!(nav.buffer_modes.buffers_for_test().is_empty());
}

#[test]
fn identity_initial_source_placeholder_is_not_a_registered_buffer() {
    let files = Files::new("identity-source-placeholder");
    let mut nav = Navigation::new_initial(
        std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
        App::new("", &files.rust, WIDTH, HEIGHT),
        None,
        false,
        files.rust.clone(),
        true,
    );
    assert_eq!(nav.selected_id, None);
    assert_eq!(nav.displayed_identity.as_ref().unwrap().runtime(), None);
    assert_eq!(
        nav.store.canonical(&ResourceKey(files.rust.clone(), None)),
        None
    );
    nav.install_initial_source(open_source(&files.rust));
    let runtime = shown_runtime(&nav);
    assert_eq!(nav.selected_id, Some(runtime.buffer));
    assert_eq!(nav.store.interpretation(runtime), Ok(nav.major_mode()));
    assert_eq!(
        nav.store.canonical(&ResourceKey(files.rust.clone(), None)),
        Some(runtime.buffer)
    );
}
#[test]
fn identity_actual_borrowed_open_cancel_without_poll_retains_association() {
    let files = Files::new("identity-open-disposal");
    let mut nav = navigation_at(&files.a);
    files.show_rust(&mut nav);
    let borrowed = shown_runtime(&nav);
    nav.switch_buffer(
        (files.b.clone(), None),
        Buffer::Document(Box::new(open_document(&files.b))),
        Leave::FORWARD,
    );
    let origin = shown_runtime(&nav);
    let Follow::Open(job) = nav
        .follow_source_link(link_to(&files.rust, None), WIDTH, HEIGHT)
        .unwrap()
    else {
        panic!("actual borrowed OpenJob expected")
    };
    assert_eq!(
        nav.store.validate(borrowed),
        Ok(super::super::buffer_store::Availability::CheckedOut)
    );
    drop(job);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !nav.buffers.contains(&(files.rust.clone(), None)) {
        nav.poll_source_returns();
        assert!(
            Instant::now() < deadline,
            "cancelled OpenJob returns its provider"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        nav.store.validate(borrowed),
        Ok(super::super::buffer_store::Availability::Ui)
    );
    assert_eq!(
        nav.store.canonical(&ResourceKey(files.rust.clone(), None)),
        Some(borrowed.buffer)
    );
    assert_eq!(shown_runtime(&nav), origin);
    assert_eq!(nav.current_path, files.b);
    assert!(nav.source_view.is_none());
}
#[test]
fn identity_shown_link_derivative_rejects_same_resource_changed_runtime() {
    let files = Files::new("identity-shown-derivative");
    let mut nav = navigation_at(&files.a);
    let original = shown_runtime(&nav);
    let job = nav.document_job(link_to(&files.a, Some("*Gamma")), None, WIDTH, HEIGHT);
    let result = wait_for_opened(&job);
    assert!(matches!(result, Opened::Text(_)));
    let visit = nav.set_major_mode(&crate::document::mode::MARKDOWN_MODE, WIDTH, HEIGHT);
    assert!(matches!(visit, Visit::Pending(_)));
    finish_pending_visit(&mut nav, visit);
    let current = shown_runtime(&nav);
    assert_eq!(current.buffer, original.buffer);
    assert_ne!(current, original);
    let before = nav.location();
    let text = nav.app.source.to_string();
    assert!(nav.finish_open(result, WIDTH, HEIGHT).is_err());
    assert_eq!(shown_runtime(&nav), current);
    assert_eq!(nav.location(), before);
    assert_eq!(nav.app.source.as_ref(), text);
    assert!(nav.stage_rx.is_none());
}
#[test]
fn provider_history_returns_to_resource_authority_instead_of_physical_origin() {
    use crate::resource::{OriginDescriptor, ResourceData, SnapshotAuthority};
    struct Authority(PathBuf);
    impl SnapshotAuthority for Authority {
        fn path(&self) -> &Path {
            &self.0
        }
        fn matches(&self, path: &Path, pin: Option<&str>) -> bool {
            path == self.0 && pin.is_none()
        }
        fn current(&self) -> Option<bool> {
            Some(true)
        }
        fn read(&self, _: &WorkerPermit, _: bool) -> io::Result<Arc<ResourceData>> {
            Err(io::Error::other("retained history must not reread"))
        }
    }
    let files = Files::new("provider-origin-history");
    let address = crate::frontend::virtual_path("cards:C1/index.org").unwrap();
    let mut resource = ResourceData::from_backend(
        b"* Provider card\nBody\n".to_vec(),
        None,
        "version-one".into(),
    );
    let data = Arc::get_mut(&mut resource).unwrap();
    data.authority = Some(Arc::new(Authority(address.clone())));
    data.navigation = Some(Arc::new(crate::resource::NavigationContext {
        directory: files.root.clone(),
        project_root: Some(files.root.clone()),
    }));
    data.origin = Some(Arc::new(OriginDescriptor {
        path: files.a.clone(),
        cwd: files.root.clone(),
        repository: None,
        link_repository: Some(files.root.clone()),
    }));
    let prepared = OutlineDocument::prepare_resource(
        &crate::document::mode::ORG_MODE,
        resource.clone(),
        &address,
        crate::document::Escapes::Dropped,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    let app = App::from_prepared(&prepared, &address, WIDTH, HEIGHT);
    let mut nav = Navigation::new(app, None, false, address.clone());
    let id = nav.selected_id;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            let context = nav.filesystem_navigation_context().unwrap();
            assert_eq!(context.search_root(), files.root);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(nav.location().path, address);
    assert_eq!(
        nav.app.source_origin(nav.app.cursor).unwrap().source.path,
        files.a
    );
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert!(nav.filesystem_navigation_context().is_none());
    assert_eq!(nav.file_history.last().unwrap().path, address);
    let visit = nav.bury_buffer(WIDTH, HEIGHT).unwrap();
    finish_pending_visit(&mut nav, visit);
    assert_eq!(nav.current_path, address);
    assert_eq!(nav.selected_id, id);
    assert_eq!(
        nav.filesystem_navigation_context().unwrap().search_root(),
        files.root
    );
    assert!(Arc::ptr_eq(
        nav.app.buffer.prepared_document().resource(),
        &resource
    ));
    assert_eq!(
        nav.app.source_origin(nav.app.cursor).unwrap().source.path,
        files.a
    );
}

#[test]
fn selected_provider_access_tracks_the_live_view_without_refresh_or_allocation() {
    let files = Files::new("selected-provider");
    let mut nav = navigation_at(&files.a);
    assert_eq!(nav.selected_view().selected_input_mode(), None);
    assert!(
        nav.selected_view_mut()
            .selected_named_command(super::super::keymap::Command::IsearchForward)
    );
    assert!(nav.selected_view().selected_input_mode().is_some());

    let link = file_link(files.rust.clone());
    nav.source_view = Some(SourceView::open(&link, WIDTH, HEIGHT).unwrap());
    assert_eq!(nav.selected_view().selected_input_mode(), None);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert_eq!(nav.selected_view().selected_input_mode(), None);
            assert_eq!(nav.selected_view_mut().selected_input_mode(), None);
        }
    });
    assert_eq!(allocations, 0);
    assert!(
        nav.selected_view_mut()
            .selected_named_command(super::super::keymap::Command::IsearchForward)
    );
    assert!(nav.selected_view().selected_input_mode().is_some());
}

mod aliases;

#[test]
fn generated_first_open_rejects_changed_input_and_collection_retries() {
    let files = Files::new("generated-input-freshness");
    for (mode, present) in [
        (&crate::mode::LOG_MODE, false),
        (&crate::mode::HELP_MODE, false),
        (&crate::mode::INTERACTION_STATS_MODE, false),
        (&crate::mode::INTERACTION_STATS_MODE, true),
    ] {
        for retry in [false, true] {
            let mut fixture = crate::tui::preview::GeneratedFixture::new(mode, present);
            let path = if std::ptr::eq(mode, &crate::mode::LOG_MODE) {
                crate::mode::LOG_PATH
            } else if std::ptr::eq(mode, &crate::mode::HELP_MODE) {
                crate::mode::HELP_PATH
            } else {
                crate::mode::INTERACTION_STATS_PATH
            };
            let mut nav = navigation_at(&files.a);
            let before = nav.app.source.to_string();
            let release = hold_next_worker(HeldWorker::Generated);
            assert!(!nav.generated_recapture_needed());
            nav.open_generated(Path::new(path), &fixture.session(), WIDTH, HEIGHT);
            assert!(!nav.generated_recapture_needed());
            fixture.mutate();
            assert!(nav.generated_recapture_needed());
            release.send(()).unwrap();
            if retry {
                assert!(nav.recapture_generated(&fixture.session()));
                assert_eq!(&*nav.app.source, before);
                nav.finish_generated_for_test(WIDTH, HEIGHT);
                assert_eq!(
                    nav.generated_at
                        .get(Path::new(path))
                        .map(|state| state.version),
                    Some(mode.generator().unwrap().version(&fixture.session()))
                );
                assert_eq!(nav.current_path, Path::new(path));
            } else {
                let ready = poll_until(|| nav.poll_open_job(), "obsolete generated open");
                nav.finish_open(ready.result.unwrap(), WIDTH, HEIGHT)
                    .unwrap();
                assert_eq!(&*nav.app.source, before);
                assert_eq!(nav.current_path, files.a);
                assert!(!nav.generated_at.contains_key(Path::new(path)));
            }
        }
    }
}

#[test]
fn generated_open_revision_retries_are_bounded() {
    let files = Files::new("generated-bounded-retry");
    let mut nav = navigation_at(&files.a);
    let mut log = MessageLog::default();
    nav.open_generated(
        Path::new(crate::mode::LOG_PATH),
        &SessionData::with_log(&log),
        WIDTH,
        HEIGHT,
    );
    for revision in 0..9 {
        log.push(format!("revision {revision}"));
        assert!(nav.recapture_generated(&SessionData::with_log(&log)));
        assert_eq!(nav.current_path, files.a);
        assert_eq!(nav.pending_source_open.is_some(), revision < 8);
    }
    assert!(!nav.recapture_generated(&SessionData::with_log(&log)));
}

#[test]
#[ignore = "quiet-host, pinned generated-help submission comparison"]
fn generated_help_submission_profile() {
    let files = Files::new("generated-help-submit-profile");
    let mut nav = navigation_at(&files.a);
    let log = MessageLog::default();
    let keymap = crate::tui::keymap::Keymap::document_defaults(crate::test_fixtures::catalog());
    let session = SessionData {
        keymap: &keymap,
        mode: &crate::document::mode::ORG_MODE,
        ..SessionData::with_log(&log)
    };
    for sample in 0..70 {
        let release = hold_next_worker(HeldWorker::Generated);
        let (_, cost) = crate::directory::profile_harness::sample(|| {
            nav.open_generated(Path::new(crate::mode::HELP_PATH), &session, WIDTH, HEIGHT);
        });
        // Cancel before releasing the gate: rendering is outside the sample.
        nav.pending_source_open = None;
        nav.pending_generated = None;
        let _ = release.send(());
        if sample >= 10 {
            println!(
                "generated_help_submit sample={} instructions={} cycles={} cpu_us={} wall_us={} allocations={}",
                sample - 10,
                cost.instructions.unwrap(),
                cost.cycles.unwrap(),
                cost.cpu_us,
                cost.wall_us,
                cost.allocations
            );
        }
    }
}

#[test]
fn generated_refresh_and_collection_share_a_terminal_retry_budget() {
    let files = Files::new("generated-refresh-budget");
    let mut nav = navigation_at(&files.a);
    let mut log = MessageLog::default();
    nav.open_generated(
        Path::new(crate::mode::LOG_PATH),
        &SessionData::with_log(&log),
        WIDTH,
        HEIGHT,
    );
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    let complete = nav.app.source.to_string();
    for revision in 0..24 {
        log.push(format!("revision {revision}"));
        nav.refresh_generated(&SessionData::with_log(&log));
        nav.recapture_generated(&SessionData::with_log(&log));
        assert_eq!(&*nav.app.source, complete);
        assert_eq!(nav.pending_source_open.is_some(), revision < 8);
    }
    assert!(!nav.refresh_generated(&SessionData::with_log(&log)));
    nav.open_generated(
        Path::new(crate::mode::LOG_PATH),
        &SessionData::with_log(&log),
        WIDTH,
        HEIGHT,
    );
    nav.finish_generated_for_test(WIDTH, HEIGHT);
    assert!(nav.app.source.contains("revision 23"));
}

#[test]
fn generated_settled_log_and_statistics_refreshes_start_fresh_budgets() {
    let files = Files::new("generated-settled-budgets");
    for (mode, path) in [
        (&crate::mode::LOG_MODE, crate::mode::LOG_PATH),
        (
            &crate::mode::INTERACTION_STATS_MODE,
            crate::mode::INTERACTION_STATS_PATH,
        ),
    ] {
        let mut fixture = crate::tui::preview::GeneratedFixture::new(mode, true);
        let mut nav = navigation_at(&files.a);
        nav.open_generated(Path::new(path), &fixture.session(), WIDTH, HEIGHT);
        nav.finish_generated_for_test(WIDTH, HEIGHT);
        for revision in 0..12 {
            fixture.mutate();
            assert!(
                nav.refresh_generated(&fixture.session()),
                "settled revision {revision}"
            );
            nav.finish_generated_for_test(WIDTH, HEIGHT);
            assert!(nav.app.source.contains("Latest immutable input"));
            let expected = mode
                .generator()
                .unwrap()
                .request(&fixture.session())
                .prepare_for_test();
            assert_eq!(&*nav.app.source, expected.projection.text.as_ref());
            assert_eq!(
                nav.generated_at.get(Path::new(path)).unwrap().version,
                mode.generator().unwrap().version(&fixture.session())
            );
        }
    }
}

#[test]
fn untargeted_open_does_not_pulse_but_link_landing_does() {
    let files = Files::new("untargeted-pulse");
    let mut plain = open_document(&files.a).app;
    assert!(land_on_link(&mut plain, None, None).unwrap());
    assert!(plain.link_flash.is_none(), "plain open must not pulse");

    let target = InitialTarget::Jump(JumpTarget::Line(2));
    let mut linked = open_document(&files.a).app;
    assert!(land_on_link(&mut linked, Some((&target, true)), Some("")).unwrap());
    assert!(linked.link_flash.is_some(), "link landing must pulse");

    let mut nav = navigation_at(&files.a);
    let link = link_to(&files.b, None);
    let envelope = nav
        .registry
        .load_resource_envelope(&link, None, WIDTH)
        .unwrap();
    let job = nav.document_job_loaded(link, None, WIDTH, HEIGHT, Some((envelope, false)));
    let opened = wait_for_opened(&job);
    nav.finish_open(opened, WIDTH, HEIGHT).unwrap();
    assert_eq!(nav.current_path, files.b);
    assert!(
        nav.app.link_flash.is_none(),
        "a plain resolved open must not pulse"
    );

    let mut nav = navigation_at(&files.a);
    nav.follow_now(&link_to(&files.b, None)).unwrap();
    assert!(nav.app.link_flash.is_some(), "a link to a file also pulses");
}

#[test]
fn resolved_document_open_lands_and_pulses_on_provider_line() {
    let files = Files::new("document-resource-line");
    fs::write(
        &files.b,
        "* B1\nFirst body\n* Target heading\nTarget body\n* B2\nmore\n",
    )
    .unwrap();
    for (line, search, expected, pulse) in [
        (Some(3), None, "Target heading", true),
        (None, Some("*B2"), "B2", true),
        (None, None, "B1", false),
    ] {
        let mut nav = navigation_at(&files.a);
        for _ in 0..2 {
            let mut link = link_to(&files.b, search);
            link.line = line;
            let envelope = nav
                .registry
                .load_resource_envelope(&link, None, WIDTH)
                .unwrap();
            let opened = Opened::Resolved(Box::new(ResolvedResource {
                link,
                envelope,
                pulse,
            }));
            let Finished::Next(job) = nav.finish_open(opened, WIDTH, HEIGHT).unwrap() else {
                panic!("document resource should prepare on a worker");
            };
            nav.finish_open(wait_for_opened(&job), WIDTH, HEIGHT)
                .unwrap();
            assert_eq!(nav.app.cursor, heading_row(&nav.app, expected));
            assert_eq!(nav.app.link_flash.is_some(), pulse);
            if let Some(flash) = &nav.app.link_flash {
                assert_eq!(Some(flash.line), nav.app.view.source_lines[nav.app.cursor]);
            }
            nav.follow_now(&link_to(&files.a, None)).unwrap();
        }
    }
}

#[test]
fn resolved_source_open_keeps_landing_mark_and_only_pulses_for_a_landing() {
    let files = Files::new("source-resource-pulse");
    for pulse in [false, true] {
        let mut nav = navigation_at(&files.a);
        let link = link_to(&files.rust, pulse.then_some("fn second"));
        let envelope = nav
            .registry
            .load_resource_envelope(&link, None, WIDTH)
            .unwrap();
        let opened = Opened::Resolved(Box::new(ResolvedResource {
            link,
            envelope,
            pulse,
        }));
        let Finished::Next(job) = nav.finish_open(opened, WIDTH, HEIGHT).unwrap() else {
            panic!("source resource should prepare on a worker");
        };
        let opened = wait_for_opened(&job);
        nav.finish_open(opened, WIDTH, HEIGHT).unwrap();
        let view = nav.source_view.as_ref().unwrap();
        assert!(view.own_marks().is_empty(), "a destination creates no mark");
        assert_eq!(view.link_flash_deadline().is_some(), pulse);
        if pulse {
            assert_eq!(view.mark().source_line, 83);
        }
    }
}

impl Navigation {
    pub(in crate::tui) fn assert_live_mark_writers_bound(&self) {
        let assert_view = |view: &dyn CommandEffects| {
            if let Some(marks) = view.region_marks() {
                assert!(
                    marks.publication_bound(),
                    "live window lost its mark writer"
                );
            }
        };
        assert_view(self.selected_view());
        for window in self.attached_windows.values() {
            if self.store.window_applicable(&window.attachment) {
                assert_view(window.view.view());
            }
        }
    }
}

#[test]
fn mode_switch_in_a_split_keeps_the_peer_global_mark_writer() {
    for switch_mode in [false, true] {
        let files = Files::new("peer-mark-mode-switch");
        let mut nav = navigation_at(&files.a);
        let reference = WindowRef {
            frame: FrameId(0),
            window: WindowId::at(2),
        };
        nav.attach_window(reference, 54, HEIGHT).unwrap();
        nav.assert_live_mark_writers_bound();
        nav.global_marks.push(FileMark::source(
            &files.b,
            None,
            nav.app.current_mark().unwrap(),
        ));
        if switch_mode {
            let visit = nav.set_major_mode(&TEXT_MODE, WIDTH, HEIGHT);
            finish_pending_visit(&mut nav, visit);
        }
        assert!(nav.select_parked(reference));
        assert_eq!(nav.global_marks.snapshot().len(), 1);
        let origin = nav.selected_view().command_mark().unwrap();
        nav.selected_view_mut().push_mark(origin);
        assert_eq!(
            nav.global_marks.snapshot().len(),
            2,
            "peer push after mode switch={switch_mode}"
        );
        assert_eq!(nav.global_marks.snapshot().last().unwrap().path, files.a);
        nav.assert_live_mark_writers_bound();
    }
}

#[test]
fn live_mark_writers_survive_window_installation_operations() {
    let files = Files::new("live-mark-writer-windows");
    let mut nav = navigation_at(&files.a);
    let left = nav.selected_window_ref();
    let right = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    nav.assert_live_mark_writers_bound();
    nav.attach_window(right, 54, HEIGHT).unwrap();
    nav.assert_live_mark_writers_bound();
    let visit = nav.set_major_mode(&TEXT_MODE, WIDTH, HEIGHT);
    finish_pending_visit(&mut nav, visit);
    nav.assert_live_mark_writers_bound();
    assert!(nav.select_parked(right));
    nav.assert_live_mark_writers_bound();
    for _ in 0..2 {
        let visit = nav.toggle_fundamental_mode(WIDTH, HEIGHT);
        finish_pending_visit(&mut nav, visit);
        nav.assert_live_mark_writers_bound();
    }
    let visit = nav.reload(WIDTH, HEIGHT).unwrap();
    nav.finish_visit_for_test(visit, WIDTH, HEIGHT);
    nav.assert_live_mark_writers_bound();
    assert!(nav.select_parked(left));
    nav.assert_live_mark_writers_bound();
    nav.follow_now(&file_link(files.b.clone())).unwrap();
    nav.assert_live_mark_writers_bound();
    assert!(nav.select_parked(right));
    nav.assert_live_mark_writers_bound();
}

#[test]
fn c1438_whole_card_completion_retains_rows_and_counts_partial_body_bytes() {
    let path = Path::new("notes/C9001/index.org");
    let source = OutlineDocument::from_source(&ORG_MODE, REGION_CARD, path);
    assert!(source.body_range().start > 0);
    let app = App::from_document(&source, path, WIDTH, HEIGHT);
    let rows = app.view.clone();
    let buffer = Buffer::Document(Box::new(DocumentBuffer::bare(app, Some(source.clone()))))
        .completed(path, WIDTH, HEIGHT);
    let Buffer::Document(buffer) = buffer else {
        panic!("card document")
    };
    assert!(
        buffer.stage_rx.is_none(),
        "a whole card needs no completion stage"
    );
    assert!(buffer.app.loading.is_none());
    assert!(Arc::ptr_eq(&buffer.app.view, &rows));

    let end = REGION_CARD.find("* Scope").unwrap();
    let mut partial = App::from_document(&source.section(0..end), path, WIDTH, HEIGHT);
    let stage = complete_partial(&mut partial, &source, path, WIDTH, HEIGHT);
    assert!(stage.is_some());
    assert_eq!(partial.loading, Some((end, REGION_CARD.len())));
}
