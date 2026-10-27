//! One staged projection slot, with cancellable window preparation before admission.
use super::*;
use crate::worker::{WorkerJob, WorkerPermit};

pub(in crate::tui) struct StageSlot {
    receiver: crate::worker::UiReceiver<App>,
    preparing: Option<WorkerJob<PreparedStage>>,
    disconnected: bool,
    invalidated: bool,
}
pub(in crate::tui) enum StagePoll {
    Pending,
    Ready(Box<PreparedStage>),
    Failed,
    Superseded,
}
impl From<crate::worker::UiReceiver<App>> for StageSlot {
    fn from(receiver: crate::worker::UiReceiver<App>) -> Self {
        Self {
            receiver,
            preparing: None,
            disconnected: false,
            invalidated: false,
        }
    }
}

struct Capture {
    state: document_view::reload::State,
    resource: Arc<crate::resource::ResourceData>,
    runtime: crate::mode::runtime::Runtime,
    size: ScreenSize,
    section: (usize, usize, usize),
    headings: crate::render::HeadingDisplay,
    theme: u64,
    picker_rows: Option<usize>,
    picker_contents_only: bool,
    companion_preview: bool,
    tree_share: Option<window::TreeShare>,
    landing: Option<Option<usize>>,
}
impl Capture {
    fn new(app: &mut App) -> Self {
        Self {
            state: document_view::reload::State::capture_geometry(app),
            resource: app.buffer.resource().clone(),
            runtime: app.buffer.runtime().clone(),
            size: ScreenSize {
                width: app.width,
                height: app.height,
            },
            section: (app.source_byte_base, app.source_line_base, app.source.len()),
            headings: app.paragraph_layout.with_session_headings().headings(),
            theme: faces::generation(),
            picker_rows: app.picker_rows,
            picker_contents_only: app.picker_contents_only,
            companion_preview: app.companion_preview,
            tree_share: app.tree_share,
            landing: app
                .search_stage
                .map(|stage| stage.landing.map(|line| line + app.source_line_base))
                .or_else(|| {
                    app.stage_landing
                        .map(|line| Some(line + app.source_line_base))
                }),
        }
    }
    fn same_owner(&self, app: &App) -> bool {
        Arc::ptr_eq(&self.resource, app.buffer.resource())
            && self.runtime.same(app.buffer.runtime())
            && self.state.same_preparation(app)
    }
    fn still_current(&self, app: &mut App) -> bool {
        self.same_owner(app)
            && self.section == (app.source_byte_base, app.source_line_base, app.source.len())
            && self.theme == faces::generation()
            && self.headings == app.paragraph_layout.with_session_headings().headings()
            && self.picker_rows == app.picker_rows
            && self.picker_contents_only == app.picker_contents_only
            && self.companion_preview == app.companion_preview
            && self.tree_share == app.tree_share
            && self.landing
                == app
                    .search_stage
                    .map(|stage| stage.landing.map(|line| line + app.source_line_base))
                    .or_else(|| {
                        app.stage_landing
                            .map(|line| Some(line + app.source_line_base))
                    })
            && self.state.still_current(app, false, true)
    }
    fn prepare(self, mut next: App, permit: &WorkerPermit) -> Result<PreparedStage, String> {
        permit.check()?;
        let target_start = next.source_byte_base;
        let target_end = target_start + next.source.len();
        let current_end = self.section.0 + self.section.2;
        if target_start > self.section.0 || target_end < current_end {
            // A retained section cannot serve a disjoint current window.
            // Rebuild from the same canonical preparation, never raw input.
            next = App::from_document_with_runtime(
                &next.buffer.prepared_document().whole(),
                next.buffer.path(),
                self.size.width,
                self.size.height,
                self.runtime.clone(),
            );
            permit.check()?;
        }
        next.width = self.size.width;
        next.height = self.size.height;
        next.picker_rows = self.picker_rows;
        next.picker_contents_only = self.picker_contents_only;
        next.tree_share = self.tree_share;
        let baseline = self
            .state
            .prepare_geometry(&mut next, self.landing.flatten(), permit)?;
        next.companion_preview = self.companion_preview;
        permit.check()?;
        Ok(PreparedStage {
            next,
            capture: self,
            baseline,
        })
    }
}

pub(in crate::tui) struct PreparedStage {
    next: App,
    capture: Capture,
    baseline: Folds,
}
impl PreparedStage {
    /// A caller may hold readiness across input; installation checks again.
    pub(in crate::tui) fn install(self: Box<Self>, app: &mut App) -> Result<bool, Box<Self>> {
        if !self.capture.still_current(app) {
            return Err(self);
        }
        let done = self.next.loading.is_none();
        let Self { next, baseline, .. } = *self;
        next.install_prepared_stage(app, baseline);
        Ok(done)
    }
}
impl StageSlot {
    /// Keep queued Apps owned until the detached slot is dropped on a worker.
    pub(in crate::tui) fn cancel(&self) {
        if let Some(job) = &self.preparing {
            job.cancel();
        }
    }

    fn start(&mut self, next: App, app: &mut App) {
        if !Arc::ptr_eq(next.buffer.resource(), app.buffer.resource())
            || !next.buffer.runtime().same(app.buffer.runtime())
            || !next
                .buffer
                .prepared_document()
                .shares_prepared(app.buffer.prepared_document())
        {
            self.preparing = None;
            self.invalidated = true;
            return;
        }
        let capture = Capture::new(app);
        self.preparing = Some(WorkerJob::spawn_waking(
            "Window search preparation",
            move |permit| capture.prepare(next, permit),
        ));
    }
    pub(in crate::tui) fn retry(&mut self, prepared: Box<PreparedStage>, app: &mut App) {
        if prepared.capture.same_owner(app) {
            self.start(prepared.next, app);
        } else {
            self.preparing = None;
            self.invalidated = true;
        }
    }
    pub(in crate::tui) fn poll(&mut self, app: &mut App) -> StagePoll {
        if self.invalidated {
            return StagePoll::Superseded;
        }
        // A newer loading projection supersedes pending window preparation.
        match self.receiver.try_recv() {
            Ok(next) => {
                self.start(next, app);
                return if self.invalidated {
                    StagePoll::Superseded
                } else {
                    StagePoll::Pending
                };
            }
            Err(mpsc::TryRecvError::Disconnected) => self.disconnected = true,
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let Some(job) = &self.preparing else {
            return if self.disconnected {
                StagePoll::Failed
            } else {
                StagePoll::Pending
            };
        };
        match job.poll() {
            Some(Ok(prepared)) => {
                self.preparing = None;
                if !prepared.capture.same_owner(app) {
                    self.invalidated = true;
                    return StagePoll::Superseded;
                }
                if prepared.capture.still_current(app) {
                    StagePoll::Ready(Box::new(prepared))
                } else {
                    self.retry(Box::new(prepared), app);
                    StagePoll::Pending
                }
            }
            Some(Err(_)) => {
                self.preparing = None;
                StagePoll::Failed
            }
            None => StagePoll::Pending,
        }
    }
    /// Wait for a resize producer or its current preparation to publish,
    /// leaving admission and installation to the ordinary geometry poll.
    #[cfg(test)]
    pub(in crate::tui) fn wait_ready(&mut self) {
        if self.invalidated {
            return;
        }
        if let Some(job) = self.preparing.as_mut() {
            job.wait_ready();
        } else if let Ok(next) = self.receiver.recv() {
            // Resize producers publish one App and disconnect. Preserve that
            // result for poll, just as WorkerJob::wait_ready does for its owner.
            let (send, receive) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
            send.send(next).unwrap();
            self.receiver = receive;
        }
    }

    #[cfg(test)]
    pub(in crate::tui) fn adopt_for_test(next: App, app: &mut App) {
        // Legacy projection fixtures supply independently prepared Apps.
        // Test the same restoration/checked installation kernel directly;
        // StageSlot tests separately exercise real producer admission.
        Box::new(
            Capture::new(app)
                .prepare(next, &WorkerPermit::for_test())
                .unwrap(),
        )
        .install(app)
        .unwrap_or_else(|_| panic!("unchanged test stage was rejected"));
    }
    #[cfg(test)]
    pub(in crate::tui) fn recv(self) -> Result<App, mpsc::RecvError> {
        self.receiver.recv()
    }
    #[cfg(test)]
    pub(in crate::tui) fn recv_timeout(
        self,
        duration: Duration,
    ) -> Result<App, mpsc::RecvTimeoutError> {
        self.receiver.recv_timeout(duration)
    }
    #[cfg(test)]
    pub(in crate::tui) fn try_recv(&self) -> Result<App, mpsc::TryRecvError> {
        self.receiver.try_recv()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Literals;
    use std::{borrow::Cow, path::Path};

    fn projection(app: &App, document: &OutlineDocument, width: usize) -> App {
        App::from_document_with_runtime(
            document,
            app.buffer.path(),
            width,
            app.height,
            app.buffer.runtime().clone(),
        )
    }
    fn wait_worker(slot: &StageSlot) {
        while !slot.preparing.as_ref().unwrap().finished() {
            std::thread::yield_now();
        }
    }
    fn install(slot: &mut StageSlot, app: &mut App) -> bool {
        loop {
            match slot.poll(app) {
                StagePoll::Ready(prepared) => {
                    return prepared
                        .install(app)
                        .unwrap_or_else(|_| panic!("ready stage changed"))
                }
                StagePoll::Failed | StagePoll::Superseded => panic!("current stage was rejected"),
                StagePoll::Pending => {}
            }
            std::thread::yield_now();
        }
    }
    fn queue(next: App) -> (crate::worker::UiSender<App>, StageSlot) {
        let (send, receive) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
        send.send(next).unwrap();
        (send, StageSlot::from(receive))
    }

    #[test]
    fn c307_actual_resize_producer_retains_accepted_member_byte_and_fresh_hits() {
        use crate::document::{
            origins::{Mapping, Origins, Run, Snapshot},
            Projection,
        };
        let member_text = "first physical line\nrepeat λ界 selected text\nlast physical line\n";
        let member = Arc::new(Snapshot {
            path: Path::new("members/member.org").to_path_buf(),
            resource: crate::resource::ResourceData::new(member_text.as_bytes().to_vec(), None),
        });
        let prefix = "* Host\n";
        let text = format!("{prefix}{member_text}");
        let document = OutlineDocument::from_projection(
            &crate::mode::ORG_MODE,
            Projection {
                appearance: Vec::new(),
                actions: Default::default(),
                text: Cow::Borrowed(&text),
                literals: Literals::default(),
                origins: Some(
                    Origins::new(
                        &text,
                        vec![Run {
                            prepared: prefix.len()..text.len(),
                            source: member.clone(),
                            mapping: Mapping::Copied { start: 0 },
                        }],
                    )
                    .unwrap(),
                ),
            },
        )
        .unwrap();
        let mut app = App::from_document(&document, Path::new("host.org"), 100, 30);
        app.start_search(1);
        app.search_mut().unwrap().query = "selected".into();
        app.select_search_match(false);
        app.wait_for_search_work();
        assert_eq!(app.editor_origin().unwrap().line_column(), (2, 19));
        app.take_search();
        app.record_resize(54, 30);
        // Use the production producer, including its canonical document handoff.
        let mut slot = super::spawn_view_update(&app);
        assert!(install(&mut slot, &mut app));
        let origin = app.editor_origin().unwrap();
        assert!(Arc::ptr_eq(&origin.source.resource, &member.resource));
        assert_eq!(origin.line_column(), (2, 19));
        let row = app.cursor;
        let byte = app.view.plain_row(row).find("selected").unwrap();
        let column = visible_width(&app.view.plain_row(row)[..byte]);
        app.set_editor_column_from_click(row, column);
        assert_eq!(app.editor_origin().unwrap().line_column(), (2, 11));
        app.start_search(1);
        app.search_mut().unwrap().query = "selected".into();
        app.select_search_match(false);
        app.wait_for_search_work();
        assert_eq!(app.editor_origin().unwrap().line_column(), (2, 19));
    }

    #[test]
    fn geometry_slot_retries_query_fold_and_resize_without_another_projection() {
        let path = Path::new("geometry-search.org");
        let mut app = App::new("* Start\nreturn here\n* Target\nneedle target one\nneedle target two\n* Peer\npeer body\n", path, 100, 30);
        app.set_point_row(app.view.first_row_at_or_after(2).unwrap());
        let returning = app.current_mark().unwrap();
        app.start_search(1);
        app.search_mut().unwrap().query = "needle".into();
        app.search_mut().unwrap().input_cursor = 6;
        app.refresh_search();
        let mut peer = app.attached_view(100, 30, None);
        let next = projection(&app, app.buffer.prepared_document(), 54);
        let (send, mut slot) = queue(next);
        drop(send);
        app.record_resize(54, 30);
        assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
        wait_worker(&slot);
        app.search_mut().unwrap().query = "target".into();
        app.search_mut().unwrap().direction = -1;
        app.search_mut().unwrap().input_cursor = 6;
        app.refresh_search();
        app.record_resize(80, 25);
        let peer_key = peer.source.find("* Peer").unwrap();
        peer.folded.insert(peer_key);
        peer.reflow(100, 30);
        assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
        assert!(install(&mut slot, &mut app));
        assert_eq!((app.width, app.height), (80, 25));
        assert_eq!(app.search().unwrap().query, "target");
        assert_eq!(app.search().unwrap().direction, -1);
        assert!(app.folded.contains(&peer_key));
        assert!(app.buffer.shares_state_with(&peer.buffer));
        app.cancel_search();
        assert_eq!(
            app.current_mark().unwrap().source_line,
            returning.source_line
        );
        assert!(app.folded.contains(&peer_key));
    }

    fn replacement(app: &App) -> App {
        let content = crate::mode::runtime::Content {
            resource: app.buffer.resource().clone(),
            projection: crate::document::Projection {
                appearance: Vec::new(),
                actions: Default::default(),
                text: Cow::Owned("* New derived result\nnew value\n".into()),
                literals: Literals::default(),
                origins: Some(crate::document::origins::Origins::default()),
            },
            diagnostics: Default::default(),
        };
        let document = OutlineDocument::from_content(
            &crate::mode::ORG_MODE,
            &content,
            app.buffer.path(),
            app.buffer.runtime(),
        )
        .unwrap();
        projection(app, &document, 100)
    }
    #[test]
    fn geometry_slot_rejects_old_derived_provenance_at_dequeue_and_in_flight() {
        for in_flight in [false, true] {
            let mut app = App::new(
                "* Old derived result\nold value\n",
                Path::new("derived.org"),
                100,
                30,
            );
            let old = projection(&app, app.buffer.prepared_document(), 54);
            let (send, mut slot) = queue(old);
            drop(send);
            if in_flight {
                assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
                wait_worker(&slot);
            }
            let new = replacement(&app);
            assert!(Arc::ptr_eq(new.buffer.resource(), app.buffer.resource()));
            assert!(new.buffer.runtime().same(app.buffer.runtime()));
            assert!(!new
                .buffer
                .prepared_document()
                .shares_prepared(app.buffer.prepared_document()));
            app = new;
            assert!(matches!(slot.poll(&mut app), StagePoll::Superseded));
            assert!(app.source.contains("New derived result"));
        }
    }

    #[test]
    fn geometry_slot_rebuilds_disjoint_sections_from_canonical_facts() {
        let document = OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            "* Alpha\nalpha body\n* Beta\nbeta body\n",
            Path::new("sections.org"),
        );
        let beta = document.find("* Beta").unwrap();
        let whole = App::from_document(&document, Path::new("sections.org"), 100, 30);
        let mut app = whole.attached_view(100, 30, Some(0..beta));
        let old = whole.attached_view(54, 30, Some(0..beta));
        let (send, mut slot) = queue(old);
        drop(send);
        assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
        wait_worker(&slot);
        app = whole.attached_view(54, 30, Some(beta..document.len()));
        app.narrowed_to = Some(0);
        assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
        assert!(install(&mut slot, &mut app));
        assert!(app.buffer.prepared_document().shares_prepared(&document));
        assert_eq!(app.source_byte_base, 0);
        assert_eq!(app.narrowed_to, Some(beta));
        let (start, end) = app.content_range();
        assert!((start..end).all(|row| !app.view.plain_row(row).contains("alpha body")));
    }

    #[test]
    fn geometry_slot_prefers_newer_loading_projection_and_preserves_startup_folds() {
        let document = OutlineDocument::from_source(
            &crate::mode::ORG_MODE,
            "#+STARTUP: overview\n* Alpha\nalpha body\n* Beta\nbeta body\n",
            Path::new("loading.org"),
        );
        let beta = document.find("* Beta").unwrap();
        let mut app = App::from_document(
            &document.section(0..beta),
            Path::new("loading.org"),
            100,
            30,
        );
        let alpha = document.find("* Alpha").unwrap();
        app.folded.insert(alpha);
        app.reflow(100, 30);
        let mut partial = projection(&app, &document.section(0..beta), 54);
        partial.loading = Some((beta, document.len()));
        let (send, mut slot) = queue(partial);
        assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
        wait_worker(&slot);
        let mut whole = projection(&app, &document, 54);
        whole.folded.insert(beta);
        whole.reflow(54, 30);
        send.send(whole).unwrap();
        drop(send);
        assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
        assert_eq!(
            app.source.len(),
            beta,
            "old ready projection did not install"
        );
        assert!(install(&mut slot, &mut app));
        assert_eq!(app.source.len(), document.len());
        assert!(app.folded.contains(&alpha));
        assert!(app.folded.contains(&beta));
    }

    #[test]
    fn geometry_cancellation_retains_queued_app_until_worker_disposal() {
        let next = App::new("* Queued stage\nbody\n", Path::new("queued.org"), 80, 24);
        let resource = Arc::downgrade(next.buffer.resource());
        let (_send, mut slot) = queue(next);
        let (entered, ready) = mpsc::channel();
        let (cancelled, stopped) = mpsc::channel();
        slot.preparing = Some(WorkerJob::spawn("cancel retained stage", move |permit| {
            entered.send(()).unwrap();
            while !permit.cancelled() {
                std::thread::yield_now();
            }
            cancelled.send(()).unwrap();
            Err("cancelled".into())
        }));
        ready
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        slot.cancel();
        stopped
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(
            resource.upgrade().is_some(),
            "cancellation keeps the queued App alive"
        );
        let (disposed, receipt) = mpsc::channel();
        let job = WorkerJob::spawn("dispose retained stage", move |_| {
            drop(slot);
            disposed.send(std::thread::current().id()).unwrap();
            Ok(())
        });
        assert_ne!(
            receipt
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            std::thread::current().id()
        );
        assert!(
            resource.upgrade().is_none(),
            "worker releases the actual queued App"
        );
        drop(job);
    }

    #[test]
    fn geometry_slot_disposal_cancels_its_only_transfer_job() {
        let (_send, receive) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
        let mut slot = StageSlot::from(receive);
        let (entered, ready) = mpsc::channel();
        let (cancelled, stopped) = mpsc::channel();
        slot.preparing = Some(WorkerJob::spawn(
            "geometry cancellation fixture",
            move |permit| {
                entered.send(()).unwrap();
                while !permit.cancelled() {
                    std::thread::yield_now();
                }
                cancelled.send(()).unwrap();
                Err("cancelled".into())
            },
        ));
        ready.recv().unwrap();
        drop(slot);
        stopped.recv().unwrap();
    }

    #[test]
    fn geometry_slot_finishes_pending_companion_acceptance_after_worker_retry() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        for width in [100, 54] {
            let path = Path::new("companion-geometry.org");
            let mut app = App::new(
                "* Root\nbody\n** Child\nchild body\n* Last\nlast body\n",
                path,
                width,
                30,
            );
            let held_tree = app.build_tree();
            app.folded.insert(0);
            app.reflow(width, 30);
            app.tree_cache = Some(held_tree);
            let mut nav = Navigation::new(app, None, false, path.to_owned());
            nav.app.enter_tree();
            nav.app.tree_cache.as_mut().unwrap().cursor = 1;
            window::synchronize_companion(&mut nav.app);
            let plan = nav.app.stage_start.take().unwrap();
            super::super::stage_planned_view_change(&mut nav, plan);
            let mut slot = nav.stage_rx.take().unwrap();
            while slot.preparing.is_none() {
                assert!(matches!(slot.poll(&mut nav.app), StagePoll::Pending));
                std::thread::yield_now();
            }
            wait_worker(&slot);
            nav.app
                .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert!(install(&mut slot, &mut nav.app));
            window::synchronize_companion(&mut nav.app);
            assert!(!nav.app.tree_only(), "width {width}: accepting {}, previewed {:?}, cursor {}, root folded {}, child rendered {}",
                nav.app.tree_cache.as_ref().unwrap().state.accepting,
                nav.app.tree_cache.as_ref().unwrap().state.previewed,
                nav.app.tree_cache.as_ref().unwrap().cursor,
                nav.app.folded.contains(&0), nav.app.view.plain_rows().any(|row| row.contains("Child")));
            assert!(nav.app.tree_cache.as_ref().unwrap().state.shown);
            assert!(!nav.app.tree_cache.as_ref().unwrap().state.accepting);
        }
    }

    #[test]
    fn geometry_slot_keeps_live_picker_highlight_policy_at_equal_height() {
        use crate::tui::buffer::{PickerPanel, PickerRows};
        use crate::tui::current_line::CurrentLine;
        let mut app = App::new(
            "* Heading\nbody\n",
            Path::new("picker-geometry.org"),
            100,
            30,
        );
        app.cursor += 1;
        app.set_picker(Some(PickerRows {
            rows: 4,
            contents_only: true,
            current_line: true,
        }));
        let next = projection(&app, app.buffer.prepared_document(), 54);
        let (send, mut slot) = queue(next);
        drop(send);
        assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
        wait_worker(&slot);
        app.set_picker(Some(PickerRows {
            rows: 4,
            contents_only: true,
            current_line: false,
        }));
        assert!(install(&mut slot, &mut app));
        assert!(app.current_line_frame().background().is_none());
    }

    #[test]
    fn geometry_slot_worker_never_publishes_an_attached_candidate_fold_snapshot() {
        let mut app = App::new(
            "* Alpha\nalpha body\n* Beta\nbeta body\n",
            Path::new("isolated-geometry.org"),
            100,
            30,
        );
        let candidate = app.attached_view(54, 30, None);
        let mut peer = app.attached_view(100, 30, None);
        peer.folded.insert(0);
        peer.reflow(100, 30);
        app.synchronize_buffer_state();
        let before = document_view::reload::State::capture_geometry(&mut app);
        let (send, mut slot) = queue(candidate);
        drop(send);
        assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
        wait_worker(&slot);
        assert!(
            before.still_current(&mut app, false, true),
            "worker changed live canonical revision or folds"
        );
        assert!(app.folded.contains(&0));
        drop(slot);
        assert!(before.still_current(&mut app, false, true));
    }

    #[test]
    fn geometry_slot_retries_drawer_policy_with_fresh_outline_and_reveal_cache() {
        let source = "* Visible\nvisible body\n* COMMENT meta\nsecret needle\n* Last\nlast body\n";
        for shown in [true, false] {
            let mut app = App::new(source, Path::new("drawer-geometry.org"), 100, 30);
            app.set_show_drawers(!shown);
            app.start_outline_search();
            app.search_mut().unwrap().query = "meta".into();
            app.search_mut().unwrap().input_cursor = 4;
            app.refresh_search();
            let mut candidate = projection(&app, app.buffer.prepared_document(), 100);
            candidate.set_show_drawers(!shown);
            candidate.full_plain_lines = vec!["obsolete reveal cache".into()];
            let (send, mut slot) = queue(candidate);
            drop(send);
            assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
            wait_worker(&slot);
            app.set_show_drawers(shown);
            app.record_resize(54, 30);
            assert!(install(&mut slot, &mut app));
            assert_eq!(
                app.outline
                    .iter()
                    .any(|item| item.offset == source.find("* COMMENT").unwrap()),
                shown
            );
            assert_eq!(!app.search().unwrap().matches.is_empty(), shown);
            assert_eq!(
                app.build_tree()
                    .offsets
                    .contains(&source.find("* COMMENT").unwrap()),
                shown
            );
            assert_eq!(
                app.view
                    .plain_rows()
                    .any(|row| row.contains("secret needle")),
                shown
            );
            assert!(app.full_plain_lines.is_empty());
            app.cancel_search();
            app.folded.insert(0);
            app.reflow(54, 30);
            app.reveal_line_matches("secret needle", &crate::worker::WorkerPermit::for_test());
            assert_eq!(
                app.full_plain_lines
                    .iter()
                    .any(|row| row.contains("secret needle")),
                shown
            );
            assert!(!app
                .full_plain_lines
                .iter()
                .any(|row| row.contains("obsolete")));
        }
    }

    #[test]
    fn warm_geometry_idle_poll_and_applicability_allocate_nothing() {
        let (_send, receive) = crate::worker::ui_channel(crate::wake::WORKER_RESULTS);
        let mut slot = StageSlot::from(receive);
        let mut app = App::new(
            "* Heading\nbody\n",
            Path::new("geometry-alloc.org"),
            100,
            30,
        );
        app.start_search(1);
        let capture = Capture::new(&mut app);
        assert!(capture.still_current(&mut app));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert!(matches!(slot.poll(&mut app), StagePoll::Pending));
                assert!(capture.still_current(&mut app));
            }
        });
        assert_eq!(allocations, 0);
    }
}
