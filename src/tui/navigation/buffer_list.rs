//! The session-wide buffer list `x b` (`core/consult-buffers`) switches among.
//!
//! Buffers belong to the session, not to a window: every live window's
//! buffers are listed, whichever window asks. Windows keep only their own
//! recency order and point. The list is a read-only snapshot over the buffer
//! registry's identities; nothing here reconstructs a buffer.
use super::*;
use crate::tui::buffer_store::LiveBuffer;
use crate::tui::window::WindowRef;
use std::collections::HashSet;

#[cfg(test)]
pub(super) use tests::kill_fixture;

/// A borrowed buffer key: the resource's path and revision.
type KeyRef<'a> = (&'a Path, Option<&'a str>);

fn key_ref(mark: &FileMark) -> KeyRef<'_> {
    (&mark.path, mark.revision.as_deref())
}

fn resource_ref(key: &ResourceKey) -> KeyRef<'_> {
    (&key.0, key.1.as_deref())
}

/// The order `x b` lists buffers in: the invoking window's own recency,
/// then each other live window's buffers in frame tree order (its shown
/// buffer, then its recency), then the remaining registry buffers in stable
/// identity order. A buffer appears once, at its first place.
///
/// The coordinator chose this order on the user's go (C387); it is the one
/// place to change it. The alternative on record is Emacs's `buffer-list`
/// and `other-buffer` order: one session-wide most-recently-used list, the
/// current buffer last, and buffers no window shows before ones shown
/// elsewhere.
fn buffer_list_order<'a>(
    invoking: impl IntoIterator<Item = KeyRef<'a>>,
    peers: impl IntoIterator<Item = KeyRef<'a>>,
    registry: impl IntoIterator<Item = KeyRef<'a>>,
    capacity: usize,
) -> Vec<KeyRef<'a>> {
    let mut seen = HashSet::with_capacity(capacity);
    let mut order = Vec::with_capacity(capacity);
    for key in invoking.into_iter().chain(peers).chain(registry) {
        if seen.insert(key) {
            order.push(key);
        }
    }
    order
}

/// Where a listed buffer's text comes from, read from its registered
/// interpretation when it is loaded and from the mode loader otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum BufferOrigin {
    /// A file on disk, or a revision of one.
    File,
    /// The session makes its text, such as `*log*` or `*interaction-stats*`;
    /// showing it again generates the text afresh.
    Generated,
    /// A special buffer that is not generated, such as a frozen inspection;
    /// it is listed only while loaded.
    Special,
    /// A frontend controller resource, such as `cards:C354`.
    Resource,
    /// Standard input.
    Stdin,
}

/// One buffer `x b` can switch to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::tui) struct BufferEntry {
    pub(in crate::tui) key: BufferKey,
    /// The live registry identity; `None` when the buffer was unloaded to
    /// bound memory and switching to it reads its file again.
    pub(in crate::tui) id: Option<BufferId>,
    pub(in crate::tui) origin: BufferOrigin,
    /// The first window in frame tree order that shows it.
    pub(in crate::tui) shown_in: Option<WindowRef>,
}

/// The buffers `x b` lists, in [`buffer_list_order`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::tui) struct SessionBuffers {
    pub(in crate::tui) entries: Vec<BufferEntry>,
}

impl SessionBuffers {
    /// The listed paths, which the buffer picker matches and previews.
    pub(in crate::tui) fn paths(&self) -> Vec<PathBuf> {
        self.entries
            .iter()
            .map(|entry| entry.key.0.clone())
            .collect()
    }
}

fn origin_of(mode: &'static MajorMode, path: &Path) -> BufferOrigin {
    if crate::frontend::is_virtual(path) {
        BufferOrigin::Resource
    } else if crate::paths::is_stdin_buffer(path) {
        BufferOrigin::Stdin
    } else if mode.is_generated() {
        BufferOrigin::Generated
    } else if mode.is_special() {
        BufferOrigin::Special
    } else {
        BufferOrigin::File
    }
}

/// A temporary buffer, such as the directory launcher or a listing that
/// closes when left, is never a switch target.
fn temporary(mode: &'static MajorMode) -> bool {
    mode.is_transient() || mode.closes_on_departure()
}

impl Navigation {
    /// The session's buffer list as the selected window sees it.
    /// `tree_order` is the frame's live windows in frame tree order,
    /// including windows a narrow terminal does not show; the selected
    /// window may be among them.
    pub(in crate::tui) fn buffer_list(
        &self,
        tree_order: impl IntoIterator<Item = WindowRef>,
    ) -> SessionBuffers {
        let live: Vec<LiveBuffer<'_>> = self.store.live_buffers().collect();
        let find = |key: KeyRef<'_>| live.iter().find(|buffer| resource_ref(buffer.key) == key);
        let shown_by = |reference: WindowRef| -> Option<&ResourceKey> {
            if reference == self.selected {
                return self
                    .selected_id
                    .and_then(|id| self.store.resource_snapshot(id));
            }
            let window = self.attached_windows.get(&reference)?;
            if !self.store.window_applicable(&window.attachment) {
                return None;
            }
            self.store.resource_snapshot(window.state.selected_id?)
        };
        let peers: Vec<(WindowRef, &WindowState)> = tree_order
            .into_iter()
            .filter(|reference| *reference != self.selected)
            .filter_map(|reference| {
                let window = self.attached_windows.get(&reference)?;
                Some((reference, &window.state))
            })
            .collect();
        let capacity = self.window_buffers.iter().len()
            + peers
                .iter()
                .map(|(_, state)| state.window_buffers.iter().len() + 1)
                .sum::<usize>()
            + live.len();
        let peer_keys = peers.iter().flat_map(|(reference, state)| {
            shown_by(*reference)
                .map(resource_ref)
                .into_iter()
                .chain(state.window_buffers.iter().map(key_ref))
        });
        let order = buffer_list_order(
            self.window_buffers.iter().map(key_ref),
            peer_keys,
            live.iter().map(|buffer| resource_ref(buffer.key)),
            capacity,
        );
        let entries = order
            .into_iter()
            .filter_map(|key| {
                let loaded = find(key);
                let mode = loaded.map_or_else(|| mode_for(key.0), |buffer| buffer.interpretation);
                if temporary(mode) || key.0 == Path::new("*frontend*") {
                    return None;
                }
                let origin = origin_of(mode, key.0);
                // An unloaded buffer is listed only when switching to it can
                // make it again: its file is still there, or the session
                // generates its text.
                if loaded.is_none()
                    && match origin {
                        BufferOrigin::File => key.1.is_none() && !key.0.is_file(),
                        BufferOrigin::Special => true,
                        _ => false,
                    }
                {
                    return None;
                }
                let shown_in = std::iter::once(self.selected)
                    .chain(peers.iter().map(|(reference, _)| *reference))
                    .find(|reference| {
                        shown_by(*reference).is_some_and(|shown| resource_ref(shown) == key)
                    });
                Some(BufferEntry {
                    key: (key.0.to_owned(), key.1.map(str::to_owned)),
                    id: loaded.map(|buffer| buffer.id),
                    origin,
                    shown_in,
                })
            })
            .collect();
        SessionBuffers { entries }
    }

    /// Forget a killed buffer from every window's buffer order, so no
    /// window lists or steps to it again.
    pub(super) fn forget_in_every_window(&mut self, key: &BufferKey) {
        self.window_buffers.forget(key);
        for window in self.attached_windows.values_mut() {
            window.state.window_buffers.forget(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::buffer::Fit;
    use crate::tui::buffer_store::Provisional;
    use crate::tui::window::{FrameId, WindowId};
    use crate::tui::MessageLog;

    const WIDTH: usize = 80;
    const HEIGHT: usize = 24;
    const LEFT: WindowRef = WindowRef::PRIMARY;
    const RIGHT: WindowRef = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };

    struct Files {
        root: PathBuf,
    }

    impl Files {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("ov-buffer-list-{name}-{}", std::process::id()));
            fs::create_dir_all(&root).unwrap();
            let root = root.canonicalize().unwrap();
            for (file, heading) in [("a.org", "Alpha"), ("b.org", "Beta"), ("c.org", "Gamma")] {
                let mut text = String::new();
                for line in 0..40 {
                    text.push_str(&format!("* {heading} {line}\n{heading} body {line}\n\n"));
                }
                fs::write(root.join(file), text).unwrap();
            }
            Self { root }
        }

        fn path(&self, file: &str) -> PathBuf {
            self.root.join(file)
        }

        fn document(&self, file: &str) -> DocumentBuffer {
            let path = self.path(file);
            let raw = fs::read_to_string(&path).unwrap();
            let document = OutlineDocument::from_source(&crate::mode::ORG_MODE, &raw, &path);
            let app = App::from_document(&document, &path, WIDTH, HEIGHT);
            DocumentBuffer::new(app, document)
        }

        fn navigation(&self, file: &str) -> Navigation {
            let document = self.document(file);
            let mut nav = Navigation::new(document.app, None, false, self.path(file));
            nav.switched_source = document.source;
            nav
        }

        fn show(&self, nav: &mut Navigation, file: &str) {
            let buffer = Buffer::Document(Box::new(self.document(file)));
            assert!(nav.switch_buffer((self.path(file), None), buffer, Leave::BACK));
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn paths(nav: &Navigation) -> Vec<PathBuf> {
        nav.buffer_list([LEFT, RIGHT]).paths()
    }

    fn generated(nav: &mut Navigation, path: &str, messages: &MessageLog) {
        let session = SessionData::with_log(messages);
        nav.open_generated(Path::new(path), &session, WIDTH, HEIGHT);
    }

    fn return_to(nav: &mut Navigation, key: BufferKey) {
        let buffer = nav.reuse(&key).expect("a live buffer");
        assert!(nav.switch_buffer(key, buffer, Leave::BACK));
    }

    /// Left shows a then b, right splits from it and shows c: each window
    /// lists its own recency, then the other window's buffers, so a buffer
    /// opened in one window can be chosen in the other.
    fn two_windows(files: &Files) -> Navigation {
        let mut nav = files.navigation("a.org");
        files.show(&mut nav, "b.org");
        assert!(nav.split_window(RIGHT, WIDTH / 2, HEIGHT));
        assert!(nav.select_parked(RIGHT));
        files.show(&mut nav, "c.org");
        assert!(nav.select_parked(LEFT));
        nav
    }

    fn shared_kill_fixture(files: &Files, same_fallback: bool) -> (Navigation, usize, usize) {
        let mut nav = files.navigation("a.org");
        nav.app.set_point_row(12);
        let left_line = nav.location().mark.source_line;
        files.show(&mut nav, "b.org");
        assert!(nav.split_window(RIGHT, WIDTH, HEIGHT));
        assert!(nav.select_parked(RIGHT));
        if same_fallback {
            return_to(&mut nav, (files.path("a.org"), None));
        } else {
            files.show(&mut nav, "c.org");
        }
        nav.app.set_point_row(20);
        let right_line = nav.location().mark.source_line;
        return_to(&mut nav, (files.path("b.org"), None));
        assert!(nav.select_parked(LEFT));
        (nav, left_line, right_line)
    }

    pub(in crate::tui::navigation) fn kill_fixture(
        name: &str,
    ) -> (impl Drop, Navigation, SourceJob) {
        let files = Files::new(name);
        let (mut nav, _, _) = shared_kill_fixture(&files, false);
        let Visit::Pending(visit) = nav.prepare_window_kill(WIDTH, HEIGHT) else {
            panic!("shared kill must prepare")
        };
        (files, nav, visit.job)
    }

    fn finish_kill(nav: &mut Navigation, visit: Visit) -> Vec<String> {
        let mut pending = match visit {
            Visit::Shown => return Vec::new(),
            Visit::Pending(pending) => Some(pending),
            Visit::Failed(_, error) => panic!("{error}"),
        };
        let due = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while pending.is_some() {
            if let Some(update) = nav.poll_visit(
                &mut pending,
                crate::tui::ScreenSize {
                    width: WIDTH,
                    height: HEIGHT,
                },
            ) {
                match update {
                    super::super::VisitUpdate::Killed {
                        empty: false,
                        notices,
                    } => return notices,
                    super::super::VisitUpdate::Retrying { .. } => {}
                    _ => panic!("unexpected kill outcome"),
                }
            }
            assert!(std::time::Instant::now() < due, "kill did not finish");
            std::thread::yield_now();
        }
        panic!("kill ended without publication")
    }

    #[test]
    fn shared_kill_restores_each_window_history_and_point_atomically() {
        let files = Files::new("window-kill");
        for same in [false, true] {
            let (mut nav, left_line, right_line) = shared_kill_fixture(&files, same);
            let killed = nav.selected_id.unwrap();
            let visit = nav
                .kill_buffer(
                    &SessionData::with_log(&MessageLog::default()),
                    WIDTH,
                    HEIGHT,
                )
                .unwrap();
            assert_eq!(
                nav.key(),
                (files.path("b.org"), None),
                "preparation does not publish"
            );
            assert_eq!(nav.attached_windows[&RIGHT].state.selected_id, Some(killed));
            assert!(finish_kill(&mut nav, visit).is_empty());
            assert_eq!(nav.key(), (files.path("a.org"), None));
            assert_eq!(nav.location().mark.source_line, left_line);
            assert!(nav.store.resource_snapshot(killed).is_none());
            assert!(nav.select_parked(RIGHT));
            assert_eq!(
                nav.key(),
                (files.path(if same { "a.org" } else { "c.org" }), None)
            );
            assert_eq!(nav.location().mark.source_line, right_line);
            assert_eq!(nav.selected_window_ref(), RIGHT);
            assert!(!nav.window_buffers.contains(&(files.path("b.org"), None)));
            if same {
                assert_eq!(
                    nav.attached_windows[&LEFT].state.selected_id,
                    nav.selected_id
                );
            }
        }
    }

    #[test]
    fn shared_kill_skips_dead_history_and_repeats_with_empty_peer_history() {
        let files = Files::new("window-kill-repeat");
        let (mut nav, _, right_line) = shared_kill_fixture(&files, false);
        let killed = nav.selected_id.unwrap();
        let mut dead = nav.location();
        dead.path = files.path("dead-inspection");
        dead.target = crate::tui::mark_ring::ReturnTarget::Retained(killed);
        let dead_key = (dead.path.clone(), None);
        let ring = &mut nav
            .attached_windows
            .get_mut(&RIGHT)
            .unwrap()
            .state
            .window_buffers;
        ring.record(&dead_key, Some(dead), None, false);
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        assert!(finish_kill(&mut nav, visit).is_empty());
        assert!(nav.select_parked(RIGHT));
        assert_eq!(nav.key(), (files.path("c.org"), None));
        assert_eq!(nav.location().mark.source_line, right_line);
        // Reopen the killed file: a fresh identity must not revive the old one.
        files.show(&mut nav, "b.org");
        let reopened = nav.selected_id.unwrap();
        assert_ne!(reopened, killed);
        assert!(nav.select_parked(LEFT));
        return_to(&mut nav, (files.path("b.org"), None));
        nav.attached_windows
            .get_mut(&RIGHT)
            .unwrap()
            .state
            .window_buffers = Default::default();
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        assert!(finish_kill(&mut nav, visit).is_empty());
        assert!(nav.store.resource_snapshot(reopened).is_none());
        assert_eq!(nav.key(), (files.path("a.org"), None));
        assert!(nav.select_parked(RIGHT));
        assert_eq!(nav.key(), (files.path("a.org"), None));
    }

    #[test]
    fn shared_kill_waits_without_warm_allocations_and_failure_uses_emergency() {
        let files = Files::new("window-kill-failure");
        let (mut nav, _, _) = shared_kill_fixture(&files, false);
        let killed = nav.selected_id.unwrap();
        let mut visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        let Visit::Pending(pending) = &mut visit else {
            panic!("shared kill must prepare");
        };
        let SourceJob::Kill(job) = &mut pending.job else {
            panic!("existing visit owns the batch");
        };
        let release = job.hold_for_test(&(files.path("c.org"), None));
        for _ in 0..8 {
            assert!(pending.job.poll().is_none());
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(pending.job.poll().is_none());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(nav.selected_id, Some(killed));
        assert_eq!(nav.attached_windows[&RIGHT].state.selected_id, Some(killed));
        nav.app.reflow(WIDTH, HEIGHT);
        release.send(()).unwrap();
        assert!(finish_kill(&mut nav, visit).is_empty());

        let (mut nav, left_line, _) = shared_kill_fixture(&files, false);
        let killed = nav.selected_id.unwrap();
        let mut visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        let Visit::Pending(pending) = &mut visit else {
            panic!("shared kill must prepare");
        };
        let SourceJob::Kill(job) = &mut pending.job else {
            unreachable!()
        };
        job.fail_for_test(&(files.path("c.org"), None));
        let notices = finish_kill(&mut nav, visit);
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("c.org") && notices[0].contains("Window"));
        assert!(nav.store.resource_snapshot(killed).is_none());
        assert_eq!(nav.key(), (files.path("a.org"), None));
        assert!(nav.select_parked(RIGHT));
        assert_eq!(nav.key(), (files.path("a.org"), None));
        assert_eq!(nav.location().mark.source_line, left_line);
    }

    #[test]
    fn shared_kill_source_history_uses_the_same_visit_publication() {
        let files = Files::new("window-kill-source");
        let path = files.path("previous.rs");
        fs::write(
            &path,
            (0..40)
                .map(|index| format!("fn previous_{index}() {{}}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let mut nav = files.navigation("a.org");
        nav.app.set_point_row(12);
        files.show(&mut nav, "b.org");
        assert!(nav.split_window(RIGHT, WIDTH, HEIGHT));
        assert!(nav.select_parked(RIGHT));
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut source = SourceView::open(&link, WIDTH, HEIGHT).unwrap();
        source.go_to(14);
        let expected = source.mark();
        assert!(nav.switch_buffer(
            (path.clone(), None),
            Buffer::Source(Box::new(source)),
            Leave::BACK
        ));
        return_to(&mut nav, (files.path("b.org"), None));
        assert!(nav.select_parked(LEFT));
        let killed = nav.selected_id.unwrap();
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        assert!(finish_kill(&mut nav, visit).is_empty());
        assert!(nav.store.resource_snapshot(killed).is_none());
        assert!(nav.select_parked(RIGHT));
        assert_eq!(nav.key(), (path, None));
        let shown = nav.source_view.as_ref().unwrap();
        assert_eq!(
            (shown.mark().line, shown.mark().column),
            (expected.line, expected.column)
        );
    }

    #[test]
    fn shared_kill_revalidates_window_owners_and_resizes_before_publication() {
        let files = Files::new("window-kill-owners");
        let (mut nav, _, _) = shared_kill_fixture(&files, false);
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        let third = WindowRef {
            frame: LEFT.frame,
            window: WindowId::at(3),
        };
        assert!(nav.split_window(third, WIDTH, HEIGHT));
        assert!(finish_kill(&mut nav, visit).is_empty());
        assert_eq!(
            nav.attached_windows[&third].state.selected_id,
            nav.selected_id
        );
        assert!(nav.select_parked(RIGHT));
        assert_eq!(nav.key(), (files.path("c.org"), None));

        let (mut nav, _, _) = shared_kill_fixture(&files, false);
        let killed = nav.selected_id.unwrap();
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        files.show(&mut nav, "c.org");
        let Visit::Pending(pending) = visit else {
            unreachable!()
        };
        let mut slot = Some(pending);
        let due = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let Some(super::super::VisitUpdate::ReturnFailed(message)) = nav.poll_visit(
                &mut slot,
                crate::tui::ScreenSize {
                    width: WIDTH,
                    height: HEIGHT,
                },
            ) {
                assert!(message.contains("superseded"));
                break;
            }
            assert!(std::time::Instant::now() < due);
            std::thread::yield_now();
        }
        assert_eq!(nav.key(), (files.path("c.org"), None));
        assert!(nav.store.resource_snapshot(killed).is_some());
        assert_eq!(nav.attached_windows[&RIGHT].state.selected_id, Some(killed));

        let (mut nav, left_line, _) = shared_kill_fixture(&files, false);
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        nav.app.record_resize(54, 20);
        nav.parked_view_mut(RIGHT).unwrap().fit_parked(54, 20);
        let Visit::Pending(pending) = visit else {
            unreachable!()
        };
        let mut slot = Some(pending);
        let due = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let Some(super::super::VisitUpdate::Killed {
                empty: false,
                notices,
            }) = nav.poll_visit(
                &mut slot,
                crate::tui::ScreenSize {
                    width: 54,
                    height: 20,
                },
            ) {
                assert!(notices.is_empty());
                break;
            }
            assert!(std::time::Instant::now() < due);
            std::thread::yield_now();
        }
        assert_eq!(nav.app.fitted(), (54, 20));
        assert_eq!(nav.location().mark.source_line, left_line);
        assert_eq!(nav.attached_windows[&RIGHT].fitted(), (54, 20));
    }

    #[test]
    fn shared_kill_reloads_changed_history_and_cancellation_keeps_the_origins() {
        let files = Files::new("window-kill-disk");
        let (mut nav, _, _) = shared_kill_fixture(&files, false);
        let path = files.path("c.org");
        let changed = "* Changed previous buffer\nNew contents.\n";
        fs::write(&path, changed).unwrap();
        fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(2))
            .unwrap();
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        assert!(finish_kill(&mut nav, visit).is_empty());
        assert!(nav.select_parked(RIGHT));
        assert_eq!(nav.app.buffer.resource().text().unwrap(), changed);

        let (mut nav, _, _) = shared_kill_fixture(&files, false);
        let killed = nav.selected_id;
        let mut visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        let Visit::Pending(pending) = &mut visit else {
            unreachable!()
        };
        let SourceJob::Kill(job) = &mut pending.job else {
            unreachable!()
        };
        let release = job.hold_for_test(&(files.path("c.org"), None));
        drop(visit);
        let _ = release.send(());
        assert_eq!(nav.selected_id, killed);
        assert_eq!(nav.attached_windows[&RIGHT].state.selected_id, killed);
    }

    #[test]
    fn each_window_lists_every_window_buffer_in_the_agreed_order() {
        let files = Files::new("order");
        let (a, b, c) = (
            files.path("a.org"),
            files.path("b.org"),
            files.path("c.org"),
        );
        let mut nav = two_windows(&files);
        assert_eq!(paths(&nav), [b.clone(), a.clone(), c.clone()]);
        let list = nav.buffer_list([LEFT, RIGHT]);
        let entry = |path: &Path| {
            list.entries
                .iter()
                .find(|entry| entry.key.0 == path)
                .unwrap()
                .clone()
        };
        assert_eq!(entry(&b).shown_in, Some(LEFT));
        assert_eq!(entry(&c).shown_in, Some(RIGHT));
        assert_eq!(entry(&a).shown_in, None);
        assert_eq!(entry(&c).origin, BufferOrigin::File);
        for entry in &list.entries {
            let id = entry.id.expect("every listed buffer is loaded");
            let key = nav.store.resource_snapshot(id).unwrap();
            assert_eq!((&key.0, &key.1), (&entry.key.0, &entry.key.1));
        }
        assert!(nav.select_parked(RIGHT));
        assert_eq!(paths(&nav), [c, b.clone(), a]);
        // The order of the frame tree decides between peers, and a window a
        // narrow terminal suspends still counts.
        assert_eq!(nav.buffer_list([RIGHT, LEFT]).paths(), paths(&nav));
        assert!(nav.select_parked(LEFT));
        assert_eq!(nav.buffer_list([LEFT]).paths()[0], b);
    }

    #[test]
    fn generated_buffers_are_listed_and_temporary_identities_are_not() {
        let files = Files::new("generated");
        let messages = MessageLog::default();
        let mut nav = two_windows(&files);
        let (a, b, c) = (
            files.path("a.org"),
            files.path("b.org"),
            files.path("c.org"),
        );
        let (log, stats) = (
            PathBuf::from(crate::mode::LOG_PATH),
            PathBuf::from(crate::mode::INTERACTION_STATS_PATH),
        );
        generated(&mut nav, crate::mode::LOG_PATH, &messages);
        return_to(&mut nav, (b.clone(), None));
        assert!(nav.select_parked(RIGHT));
        generated(&mut nav, crate::mode::INTERACTION_STATS_PATH, &messages);
        assert!(nav.select_parked(LEFT));
        assert_eq!(
            paths(&nav),
            [b.clone(), log.clone(), a.clone(), stats.clone(), c.clone()]
        );
        let list = nav.buffer_list([LEFT, RIGHT]);
        for path in [&log, &stats] {
            let entry = list.entries.iter().find(|entry| &entry.key.0 == path);
            assert_eq!(entry.unwrap().origin, BufferOrigin::Generated);
        }
        // A provisional preview registration is not canonical, and a
        // temporary listing that closes when left is no switch target.
        let preview = nav
            .store
            .register(
                Provisional {
                    key: ResourceKey(files.path("preview.org"), None),
                    payload: (),
                },
                &crate::mode::ORG_MODE,
            )
            .unwrap();
        let listing = nav
            .store
            .register(
                Provisional {
                    key: ResourceKey(files.root.clone(), None),
                    payload: (),
                },
                &crate::mode::DIRECTORY_MODE,
            )
            .unwrap();
        nav.store
            .set_canonical(listing.lease.runtime().buffer)
            .unwrap();
        assert_eq!(paths(&nav), [b, log, a, stats, c]);
        drop((preview, listing));
    }

    #[test]
    fn a_killed_buffer_leaves_every_window_list_and_its_id_is_not_reused() {
        let files = Files::new("kill");
        let mut nav = two_windows(&files);
        let (a, b, c) = (
            files.path("a.org"),
            files.path("b.org"),
            files.path("c.org"),
        );
        // The right window's own order still holds b from before the split.
        assert!(nav.attached_windows[&RIGHT]
            .state
            .window_buffers
            .contains(&(b.clone(), None)));
        let killed = nav.selected_id.unwrap();
        let visit = nav
            .kill_buffer(
                &SessionData::with_log(&MessageLog::default()),
                WIDTH,
                HEIGHT,
            )
            .unwrap();
        nav.finish_visit_for_test(visit, WIDTH, HEIGHT);
        assert_eq!(paths(&nav), [a.clone(), c.clone()]);
        assert!(nav.select_parked(RIGHT));
        assert_eq!(paths(&nav), [c.clone(), a.clone()]);
        assert!(nav.select_parked(LEFT));
        files.show(&mut nav, "b.org");
        let reopened = nav.buffer_list([LEFT, RIGHT]);
        assert_eq!(reopened.paths(), [b, a, c]);
        assert!(nav.store.resource_snapshot(killed).is_none());
        assert!(reopened
            .entries
            .iter()
            .all(|entry| entry.id != Some(killed)));
    }

    #[test]
    fn an_unloaded_buffer_is_listed_while_its_file_exists() {
        let files = Files::new("unloaded");
        let mut nav = files.navigation("a.org");
        let (a, b) = (files.path("a.org"), files.path("b.org"));
        let missing = files.path("missing.org");
        nav.reserve_background(&b);
        nav.reserve_background(&missing);
        let list = nav.buffer_list([LEFT]);
        assert_eq!(list.paths(), [a, b]);
        assert_eq!(list.entries[1].id, None);
        assert_eq!(list.entries[1].origin, BufferOrigin::File);
    }

    #[test]
    fn closing_a_window_keeps_its_buffers_listed_once() {
        let files = Files::new("close");
        let mut nav = two_windows(&files);
        let (a, b, c) = (
            files.path("a.org"),
            files.path("b.org"),
            files.path("c.org"),
        );
        assert!(nav.delete_parked(RIGHT, false));
        // c's provider is buried; the registry keeps it listed after the
        // window and its own order are gone.
        assert_eq!(nav.buffer_list([LEFT]).paths(), [b, a, c]);
    }

    #[test]
    fn building_the_list_allocates_once_per_entry() {
        let files = Files::new("allocations");
        let nav = two_windows(&files);
        let list = nav.buffer_list([LEFT, RIGHT]);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..64 {
                std::hint::black_box(nav.buffer_list([LEFT, RIGHT]));
            }
        });
        // The registry view, the peer list, the dedup set and the order,
        // the entries, then one path per entry.
        let bound = 64 * (6 + list.entries.len() as u64);
        assert!(allocations <= bound, "{allocations} > {bound}");
    }
}
