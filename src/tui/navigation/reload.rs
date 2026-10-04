//! Explicit disk refresh through the existing pending-visit transaction.
use super::super::buffer_store::RuntimeId;
use super::*;
use std::sync::Arc;

pub(in crate::tui) struct ReloadGuard {
    runtime: RuntimeId,
    resource: Arc<crate::resource::ResourceData>,
    mode: &'static MajorMode,
    state: WindowReloadState,
    peers: Vec<CapturedWindow>,
}

pub(in crate::tui) struct Reloaded {
    pub(in crate::tui) primary: Opened,
    pub(super) peers: Vec<PreparedWindow>,
}
pub(super) struct PreparedWindow {
    pub(super) reference: super::super::window::WindowRef,
    pub(super) runtime: RuntimeId,
    pub(super) incarnation: u64,
    pub(super) view: Buffer,
}
#[derive(Clone)]
enum WindowReloadState {
    Document(super::super::document_view::reload::State),
    Source(super::super::source_view::reload::State),
}
#[derive(Clone)]
struct CapturedWindow {
    reference: super::super::window::WindowRef,
    runtime: RuntimeId,
    incarnation: u64,
    width: usize,
    height: usize,
    state: WindowReloadState,
}
impl WindowReloadState {
    fn still_current(&self, view: &mut Buffer) -> bool {
        match (self, view) {
            (Self::Document(state), Buffer::Document(doc)) => {
                state.still_current(&mut doc.app, doc.partial_zoom, true)
            }
            (Self::Source(state), Buffer::Source(source)) => state.still_current(source, true),
            _ => false,
        }
    }
}
impl CapturedWindow {
    fn prepare(self, primary: &Opened, permit: &WorkerPermit) -> Result<PreparedWindow, String> {
        let mut view = match (primary, self.state) {
            (Opened::Document(primary), WindowReloadState::Document(state)) => {
                let primary = primary.buffer.payload();
                let mut app = primary.app.attached_view(self.width, self.height, None);
                state.restore_window(&mut app, permit)?;
                Buffer::Document(Box::new(DocumentBuffer::new(
                    app,
                    primary.app.buffer.document.clone(),
                )))
            }
            (Opened::Source(primary), WindowReloadState::Source(state)) => {
                let mut view = primary.payload().attached_view(self.width, self.height);
                view.prepare_worker_view();
                state.restore_window(&mut view, permit)?;
                view.wait_for_first_viewport(permit)?;
                Buffer::Source(Box::new(view))
            }
            _ => return Err("Reload peer has a different interpretation".to_owned()),
        };
        match &mut view {
            Buffer::Document(document) => {
                document.app.frame_id = self.reference.frame;
                document.app.window_id = self.reference.window;
            }
            Buffer::Source(source) => {
                source.frame_id = self.reference.frame;
                source.window_id = self.reference.window;
            }
        }
        permit.check()?;
        Ok(PreparedWindow {
            reference: self.reference,
            runtime: self.runtime,
            incarnation: self.incarnation,
            view,
        })
    }
}

/// Unique source-line anchors, built only by the reload worker. Ambiguous or
/// removed lines have no mapping; callers clamp point and discard stale folds.
pub(in crate::tui) struct LineMap<'a> {
    old: Vec<&'a str>,
    new: Vec<&'a str>,
    offsets: Vec<usize>,
    old_offsets: Vec<usize>,
    old_counts: HashMap<&'a str, usize>,
    unique: HashMap<&'a str, Option<usize>>,
    unchanged: bool,
}
impl<'a> LineMap<'a> {
    pub(in crate::tui) fn new(
        old: &'a str,
        new: &'a str,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let old_lines: Vec<_> = old.lines().collect();
        let new_lines: Vec<_> = new.lines().collect();
        let mut old_counts = HashMap::new();
        let mut old_offsets = Vec::with_capacity(old_lines.len());
        let mut old_offset = 0;
        for line in old.split_inclusive('\n') {
            permit.check()?;
            old_offsets.push(old_offset);
            old_offset += line.len();
            *old_counts
                .entry(line.trim_end_matches(['\r', '\n']))
                .or_insert(0) += 1;
        }
        let mut unique = HashMap::new();
        let mut offsets = Vec::with_capacity(new_lines.len());
        let mut offset = 0;
        for (index, line) in new.split_inclusive('\n').enumerate() {
            permit.check()?;
            offsets.push(offset);
            offset += line.len();
            let text = line.trim_end_matches(['\r', '\n']);
            unique
                .entry(text)
                .and_modify(|value| *value = None)
                .or_insert(Some(index + 1));
        }
        Ok(Self {
            old: old_lines,
            new: new_lines,
            offsets,
            old_offsets,
            old_counts,
            unique,
            unchanged: old == new,
        })
    }
    pub(in crate::tui) fn mapped_line(&self, line: usize) -> Option<usize> {
        if self.unchanged {
            return (line <= self.new.len()).then_some(line);
        }
        self.old
            .get(line.checked_sub(1)?)
            .filter(|text| self.old_counts.get(**text) == Some(&1))
            .and_then(|text| self.unique.get(text).copied().flatten())
    }
    pub(in crate::tui) fn old_line(&self, offset: usize) -> usize {
        self.old_offsets
            .partition_point(|start| *start <= offset)
            .max(1)
    }
    pub(in crate::tui) fn new_line(&self, offset: usize) -> usize {
        self.offsets
            .partition_point(|start| *start <= offset)
            .max(1)
    }
    pub(in crate::tui) fn point(&self, line: usize) -> usize {
        self.mapped_line(line)
            .unwrap_or_else(|| line.clamp(1, self.new.len().max(1)))
    }
    pub(in crate::tui) fn offset(&self, line: usize) -> Option<usize> {
        self.offsets.get(line.checked_sub(1)?).copied()
    }
    pub(in crate::tui) fn column(&self, line: usize, column: usize) -> usize {
        column.clamp(
            1,
            self.new
                .get(line.saturating_sub(1))
                .map_or(1, |text| text.chars().count() + 1),
        )
    }
}

/// Only unique anchors on both snapshots may retain state across an edit.
pub(in crate::tui) fn unique_matches<K: std::hash::Hash + Eq>(
    old: &[K],
    new: &[K],
    permit: &WorkerPermit,
) -> Result<Vec<Option<usize>>, String> {
    let mut old_counts = HashMap::new();
    let mut targets = HashMap::new();
    for key in old {
        permit.check()?;
        *old_counts.entry(key).or_insert(0) += 1;
    }
    for (index, key) in new.iter().enumerate() {
        permit.check()?;
        targets
            .entry(key)
            .and_modify(|value| *value = None)
            .or_insert(Some(index));
    }
    old.iter()
        .map(|key| {
            permit.check()?;
            Ok((old_counts[key] == 1)
                .then(|| targets.get(key).copied().flatten())
                .flatten())
        })
        .collect()
}

/// A read is accepted only while its opened file and path retain one stamp.
/// This also rejects atomic replacement during the read instead of attaching
/// the replacement's timestamp to bytes from the old file.
fn read_resource(
    path: &Path,
    permit: &WorkerPermit,
) -> Result<Arc<crate::resource::ResourceData>, String> {
    use std::io::Read;
    fn same(left: &fs::Metadata, right: &fs::Metadata) -> bool {
        crate::resource::FileStamp::from_metadata(left)
            == crate::resource::FileStamp::from_metadata(right)
    }
    permit.check()?;
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    let before = file.metadata().map_err(|error| error.to_string())?;
    if !before.is_file() {
        return Err("not a regular file".to_owned());
    }
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        permit.check()?;
        let count = file.read(&mut chunk).map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let after = file.metadata().map_err(|error| error.to_string())?;
    let current = fs::metadata(path).map_err(|error| error.to_string())?;
    permit.check()?;
    if !same(&before, &after) || !same(&after, &current) {
        return Err("File changed while reloading; try C-l again".to_owned());
    }
    Ok(crate::resource::ResourceData::from_file_snapshot(
        bytes,
        path,
        crate::resource::FileStamp::from_metadata(&after),
    ))
}

impl Navigation {
    pub(in crate::tui) fn reload(&mut self, width: usize, height: usize) -> Option<Visit> {
        let runtime = self.displayed_identity.as_ref()?.runtime()?;
        let resource = self.resource_snapshot()?.0;
        let path = resource.backing_path.clone()?;
        if resource.revision.is_some() || self.major_mode().is_special() {
            return None;
        }
        let mode = self.major_mode();
        let saved = self.location();
        let document_state = self.source_view.is_none().then(|| {
            super::super::document_view::reload::State::capture(&mut self.app, self.partial_zoom)
        });
        let source_state = self
            .source_view
            .as_mut()
            .map(super::super::source_view::reload::State::capture);
        let peers: Vec<_> = self
            .attached_windows
            .iter_mut()
            .filter_map(|(reference, window)| {
                if window.state.selected_id != Some(runtime.buffer) {
                    return None;
                }
                let (width, height) = window.fitted();
                let state = match &mut window.view {
                    Buffer::Document(document) => WindowReloadState::Document(
                        super::super::document_view::reload::State::capture(
                            &mut document.app,
                            document.partial_zoom,
                        ),
                    ),
                    Buffer::Source(view) => WindowReloadState::Source(
                        super::super::source_view::reload::State::capture(view),
                    ),
                };
                Some(CapturedWindow {
                    reference: *reference,
                    runtime: window.attachment.runtime(),
                    incarnation: window.attachment.incarnation(),
                    width,
                    height,
                    state,
                })
            })
            .collect();
        let guard = ReloadGuard {
            runtime,
            resource,
            mode,
            state: document_state.as_ref().map_or_else(
                || {
                    WindowReloadState::Source(
                        source_state.as_ref().expect("source reload state").clone(),
                    )
                },
                |state| WindowReloadState::Document(state.clone()),
            ),
            peers: peers.clone(),
        };
        let key = self.key();
        let job = WorkerJob::spawn("Reload file", move |permit| {
            permit.check()?;
            let link = FileLink {
                path,
                revision: None,
                line: None,
                search: None,
            };
            let resource = read_resource(&link.path, permit)?;
            let primary = if mode.document().is_some() {
                let contents = OutlineDocument::from_resource(mode, resource, &link.path)
                    .map_err(|error| error.to_string())?;
                permit.check()?;
                let mut app = App::from_document(&contents, &link.path, width, height);
                document_state
                    .expect("document state")
                    .restore(&mut app, permit)?;
                permit.check()?;
                Opened::Document(Box::new(OpenedDocument {
                    key: key.clone(),
                    buffer: Provider::provisional(key.into(), DocumentBuffer::new(app, contents)),
                    duplicate: None,
                }))
            } else {
                let mut view =
                    SourceView::from_resource(&link, mode, width, height, None, resource)
                        .map_err(|error| error.to_string())?;
                source_state
                    .expect("source state")
                    .restore(&mut view, permit)?;
                view.wait_for_first_viewport(permit)?;
                Opened::source(view)
            };
            let peers = peers
                .into_iter()
                .map(|peer| peer.prepare(&primary, permit))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Opened::Reload(Box::new(Reloaded { primary, peers })))
        });
        Some(Visit::Pending(PendingVisit {
            saved,
            route: Return::Reload,
            job,
            reload: Some(Box::new(guard)),
        }))
    }

    pub(in crate::tui) fn finish_reload(
        &mut self,
        guard: Box<ReloadGuard>,
        opened: Opened,
    ) -> bool {
        let matches = self
            .displayed_identity
            .as_ref()
            .and_then(ProviderIdentity::runtime)
            == Some(guard.runtime)
            && self.selected_id == Some(guard.runtime.buffer)
            && self.major_mode() == guard.mode
            && self.store.is_active(guard.runtime)
            && self
                .store
                .resource_data(guard.runtime.buffer)
                .is_some_and(|resource| Arc::ptr_eq(&resource, &guard.resource));
        if !matches {
            return false;
        }
        let primary_current = match (&guard.state, self.source_view.as_mut()) {
            (WindowReloadState::Source(state), Some(view)) => state.still_current(view, false),
            (WindowReloadState::Document(state), None) => {
                state.still_current(&mut self.app, self.partial_zoom, false)
            }
            _ => false,
        };
        let peers_current = self
            .attached_windows
            .values()
            .filter(|window| window.state.selected_id == Some(guard.runtime.buffer))
            .count()
            == guard.peers.len()
            && guard.peers.iter().all(|capture| {
                self.attached_windows
                    .get_mut(&capture.reference)
                    .is_some_and(|window| {
                        window.attachment.runtime() == capture.runtime
                            && window.attachment.incarnation() == capture.incarnation
                            && capture.state.still_current(&mut window.view)
                    })
            });
        if !primary_current || !peers_current {
            self.echo("Buffer or window state changed; press C-l again to reload".to_owned());
            return false;
        }
        let (opened, peers) = match opened {
            Opened::Reload(reloaded) => (reloaded.primary, reloaded.peers),
            other => (other, Vec::new()),
        };
        let next = match opened {
            Opened::Document(document) => document
                .buffer
                .map(|document| Buffer::Document(Box::new(document))),
            Opened::Source(view) => view.map(Buffer::Source),
            _ => return false,
        };
        // Attach before dropping the final old lease. This is a refresh, so
        // unlike replace_shown it does not export marks or change history.
        let next = self.mode_provider(next);
        let key = self.key();
        let old = self.take_reload_windows(&peers);
        drop(self.take_shown());
        self.show(key, next);
        self.install_reload_windows(old, peers);
        self.echo("File reloaded".to_owned());
        true
    }

    pub(in crate::tui) fn recenter_current(&mut self) {
        if let Some(view) = self.source_view.as_mut() {
            view.recenter_focused_window();
        } else if self.app.tree_visible {
            if let Some(mut tree) = self.app.tree_window() {
                tree.recenter();
            }
        } else {
            self.app.recenter();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::outline_tree::TreeEntries;
    struct File {
        root: PathBuf,
        path: PathBuf,
    }
    impl File {
        fn new(name: &str, text: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("ov-reload-{name}-{}", std::process::id()));
            fs::create_dir_all(&root).unwrap();
            let path = root.join(name);
            fs::write(&path, text).unwrap();
            Self { root, path }
        }
        fn nav(&self) -> Navigation {
            let link = FileLink {
                path: self.path.clone(),
                revision: None,
                line: None,
                search: None,
            };
            let (document, _) = load_document_goal(&link, None).unwrap();
            Navigation::new(
                App::from_document(&document, &self.path, 100, 30),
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
        nav.finish_reload(pending.reload.unwrap(), opened)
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
            window: WindowId(2),
        };
        let late = WindowRef {
            frame: FrameId(0),
            window: WindowId(3),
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
        assert!(!nav.finish_reload(reload.reload.unwrap(), prepared));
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
            window: WindowId(2),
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
        let shared = nav.app.buffer.shared.clone();
        let primary_marks = nav.app.buffer.marks.clone();
        let peer = nav.attached_window_mut(reference).unwrap();
        let Buffer::Document(doc) = &mut peer.view else {
            panic!("reloaded document peer");
        };
        assert!(Arc::ptr_eq(&shared, &doc.app.buffer.shared));
        assert_eq!(
            doc.app.current_mark().unwrap().source_line,
            point.source_line + 1
        );
        assert!(doc.app.narrowed_to.is_some());
        doc.app.buffer.marks.push(point);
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
                window: WindowId(2),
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
                    doc.app.buffer.marks.push(doc.app.current_mark().unwrap());
                }
                _ => unreachable!(),
            }
            let after = doc.app.current_mark();
            assert!(!nav.finish_reload(reload.reload.unwrap(), prepared));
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
        let link = FileLink {
            path: file.path.clone(),
            revision: None,
            line: None,
            search: None,
        };
        let view =
            SourceView::open_in_mode(&link, &crate::mode::FUNDAMENTAL_MODE, 100, 30).unwrap();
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
            window: WindowId(2),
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
        assert!(nav.finish_reload(reload.reload.unwrap(), resized));
        assert_eq!(nav.source_view.as_ref().unwrap().panel_geometry().0, 54);
        assert!(nav
            .source_view
            .as_ref()
            .unwrap()
            .resource
            .text()
            .unwrap()
            .contains("inserted"));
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
            window: WindowId(2),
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
        assert!(nav
            .app
            .view
            .plain_rows()
            .any(|row| row.contains("beta body")));
        let reload = pending(&mut nav);
        assert!(!nav
            .app
            .view
            .plain_rows()
            .any(|row| row.contains("beta body")));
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
        assert!(Arc::ptr_eq(&old, &nav.store.resource_data(id).unwrap()));
        assert!(nav.app.source.contains("old body"));
        let first = pending(&mut nav);
        let first_result = result(&first).unwrap();
        fs::write(&file.path, "* Second\nsecond body\n").unwrap();
        let second = pending(&mut nav);
        assert!(finish(&mut nav, second));
        assert!(!nav.finish_reload(first.reload.unwrap(), first_result));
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
            })),
            Leave::STEP,
        );
        assert!(!nav.finish_reload(reload.reload.unwrap(), opened));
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
        assert_eq!(nav.location(), before);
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
    fn reload_keeps_the_selected_wrapped_row() {
        let text = format!(
            "* Parent\n{}\n",
            "a long paragraph with distinct words ".repeat(12)
        );
        let file = File::new("wrapped.org", &text);
        let mut nav = file.nav();
        nav.app.reflow(54, 30);
        let first = nav.app.view.row_for_line(2).unwrap();
        nav.app.cursor = first + 1;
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
        let link = FileLink {
            path: file.path.clone(),
            revision: None,
            line: None,
            search: None,
        };
        let view =
            SourceView::open_in_mode(&link, &crate::mode::FUNDAMENTAL_MODE, 100, 30).unwrap();
        let next = nav.mode_provider(Buffer::Source(Box::new(view)).into_owned(&nav.key()));
        nav.show(nav.key(), next);
        let id = nav.selected_id;
        fs::write(&file.path, "new source\n").unwrap();
        let reload = pending(&mut nav);
        assert!(finish(&mut nav, reload));
        assert_eq!(nav.major_mode(), &crate::mode::FUNDAMENTAL_MODE);
        assert_eq!(nav.selected_id, id);
        assert_eq!(
            nav.source_view.as_ref().unwrap().resource.text().unwrap(),
            "new source\n"
        );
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
        let link = FileLink {
            path: file.path.clone(),
            revision: None,
            line: None,
            search: None,
        };
        let view = SourceView::from_resource(
            &link,
            &crate::mode::FUNDAMENTAL_MODE,
            100,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        let next = nav.mode_provider(Buffer::Source(Box::new(view)).into_owned(&nav.key()));
        drop(nav.take_shown());
        nav.show(nav.key(), next);
        assert!(!nav.finish_reload(reload.reload.unwrap(), opened));
        assert_eq!(nav.major_mode(), &crate::mode::FUNDAMENTAL_MODE);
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
            OutlineDocument::from_resource(&crate::mode::ORG_MODE, resource, &file.path).unwrap();
        let app = App::from_document(&document, &file.path, 100, 30);
        let mut nav = Navigation::new(app, None, false, file.path.clone());
        assert!(nav.reload(100, 30).is_none());
        assert!(nav.app.source.contains("Generated text"));
    }
}
