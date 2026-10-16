//! Keep fallible source loading and external preview tools off the UI thread.

use super::{display_home_path, navigation::Opened, FileLink, SourceMark, SourceView};
use crate::mode::MajorMode;
pub(crate) use crate::worker::{
    kill_child_groups, spawn_named, Ended, Latest, LatestWorker, WorkerJob, WorkerPermit,
};
use std::sync::Arc;

/// Whether a captured resource still represents this path. A missing file can
/// use the exact loaded bytes; other metadata failures must take the normal
/// fallible disk path so they are reported to the caller.
pub(super) fn captured_resource_is_usable(
    link: &FileLink,
    resource: &crate::resource::ResourceData,
    modified: Option<std::time::SystemTime>,
) -> bool {
    if let Some(authority) = &resource.authority {
        return authority.matches(&link.path, link.revision.as_deref())
            && authority.current() != Some(false);
    }
    if resource.revision != link.revision
        || resource.backing_path.as_deref() != Some(link.path.as_path())
    {
        return false;
    }
    if link.revision.is_some() {
        return true;
    }
    let key = (link.path.clone(), link.revision.clone());
    match super::navigation::modified_now(&key) {
        Ok(current) => modified.is_some() && current == modified,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// A file opening off the UI thread for a followed link: a source view, a
/// document buffer or a link's resolved target, as [`Opened`] says.
pub(super) struct OpenJob {
    inner: WorkerJob<Opened>,
    target: String,
    /// What the echo area says once the open lands, such as why `M-.`
    /// went there.
    note: Option<String>,
}

/// A consumed open completion. Chained opens keep its optional landing note.
pub(super) struct OpenReady {
    pub result: Result<Opened, String>,
    pub note: Option<String>,
}

impl OpenJob {
    /// Run `work` on a worker named `label`, for the file or link shown as
    /// `target` in the statuses.
    pub(super) fn spawn(
        target: String,
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<Opened, String> + Send + 'static,
    ) -> Self {
        Self {
            inner: WorkerJob::spawn_waking(label, work),
            target,
            note: None,
        }
    }

    pub(super) fn start(link: FileLink, width: usize, height: usize) -> Self {
        Self::spawn(
            display_home_path(&link.path),
            "Source preview",
            move |permit| {
                let envelope = super::load_resource_envelope(&link, None, width)
                    .map_err(|error| error.to_string())?;
                if envelope.mode.document().is_some() {
                    return Ok(Opened::resolved(link, envelope));
                }
                let mut view = SourceView::from_envelope(&link, envelope, width, height)
                    .map_err(|error| error.to_string())?;
                view.wait_for_first_viewport(permit)?;
                Ok(Opened::source(view))
            },
        )
    }

    /// Show a buried source view again, already moved to the link's target,
    /// once [`resume_buried_source`] has highlighted the rows on screen.
    pub(super) fn resume(view: super::buffer_store::Provider<Box<SourceView>>) -> Self {
        Self {
            target: display_home_path(&view.mark_key().0),
            inner: resume_buried_source(view),
            note: None,
        }
    }

    /// This open, saying `note` in the echo area once it lands.
    pub(super) fn with_note(self, note: Option<String>) -> Self {
        Self { note, ..self }
    }

    /// The note to show once the open lands.
    pub(super) fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    pub(super) fn opening_status(&self) -> String {
        format!("Opening {}…", self.target)
    }

    pub(super) fn cancelled_status(&self) -> String {
        format!("Cancelled opening {}", self.target)
    }

    pub(super) fn poll(&self) -> Option<Result<Opened, String>> {
        self.inner.poll().map(|result| {
            result.map_err(|error| format!("Could not open {}: {error}", self.target))
        })
    }
}

/// Prepare a source view at its final viewport before the UI may display it.
/// History and mark previews use the same boundary as file opens.
pub(super) fn prepared_source(
    link: FileLink,
    mode: &'static MajorMode,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
    resource: Option<(
        Arc<crate::resource::ResourceData>,
        Option<std::time::SystemTime>,
    )>,
) -> WorkerJob<Opened> {
    WorkerJob::spawn_waking("Source preview", move |permit| {
        permit.check()?;
        let resource =
            resource.filter(|(data, modified)| captured_resource_is_usable(&link, data, *modified));
        let mut view = match resource {
            Some((resource, _)) => {
                SourceView::from_resource(&link, mode, width, height, None, resource)
            }
            None => SourceView::open_in_mode(&link, mode, width, height),
        }
        .map_err(|error| error.to_string())?;
        view.set_external_picker_rows(picker_rows);
        view.restore_external_mark(mark);
        view.wait_for_first_viewport(permit)?;
        Ok(Opened::source(view))
    })
}

/// Restart a buried source view's highlight worker and wait, off the UI
/// thread, until the rows it will show are highlighted, so its first frame
/// is never plain text: the previous screen stays until then. A worker that
/// could not start or misses the deadline still hands the view back, to show
/// as plain text rather than lose its state; only cancelling drops it.
pub(super) fn resume_buried_source(
    view: super::buffer_store::Provider<Box<SourceView>>,
) -> WorkerJob<Opened> {
    let mut view = view
        .begin_work()
        .unwrap_or_else(|_| panic!("buried runtime is UI-owned"));
    view.prepare_worker_view();
    WorkerJob::spawn_waking("Source preview", move |permit| {
        if view.resume_highlighting() {
            if let Err(error) = view.wait_for_first_viewport(permit) {
                if permit.cancelled() {
                    return Err(error);
                }
            }
        }
        Ok(Opened::Source(view))
    })
}

/// Open the startup source view, narrowed to the `zoom` target if given.
#[cfg(test)]
pub(super) fn prepare_initial_source(
    link: FileLink,
    zoom: Option<crate::navigation_target::JumpTarget>,
    source_location: Option<(usize, usize)>,
    width: usize,
    height: usize,
) -> WorkerJob<SourceView> {
    prepare_initial_source_with_input(link, None, zoom, source_location, width, height)
}

pub(super) fn prepare_initial_source_from_envelope(
    link: FileLink,
    envelope: crate::loading::Envelope,
    zoom: Option<crate::navigation_target::JumpTarget>,
    source_location: Option<(usize, usize)>,
    width: usize,
    height: usize,
) -> WorkerJob<SourceView> {
    prepare_initial_source_with_input(link, Some(envelope), zoom, source_location, width, height)
}

fn prepare_initial_source_with_input(
    link: FileLink,
    envelope: Option<crate::loading::Envelope>,
    zoom: Option<crate::navigation_target::JumpTarget>,
    source_location: Option<(usize, usize)>,
    width: usize,
    height: usize,
) -> WorkerJob<SourceView> {
    WorkerJob::spawn_waking("Source open", move |permit| {
        let mut view = match envelope {
            Some(envelope) => SourceView::from_envelope(&link, envelope, width, height),
            None => SourceView::open(&link, width, height),
        }
        .map_err(|error| error.to_string())?;
        if let Some(target) = &zoom {
            view.zoom_to_target(target, permit)?;
        }
        if let Some((line, column)) = source_location {
            let source = crate::navigation_target::ResolvedSource::at(
                &view.buffer.resource,
                line,
                column,
                permit,
            )?
            .ok_or_else(|| "source position is outside the loaded text".to_owned())?;
            let mark = super::initial_source_mark(&link.path, source);
            if !super::buffer::LandOnMark::land_on_mark(&mut view, &mark) {
                return Err("source position has no display row".to_owned());
            }
        }
        view.wait_for_first_viewport(permit)?;
        Ok(view)
    })
}

pub(super) fn prepare_existing_source(
    view: SourceView,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
) -> WorkerJob<SourceView> {
    WorkerJob::spawn("Source preview", move |permit| {
        resized_source(view, mark, width, height, picker_rows, permit)
    })
}

/// [`prepare_existing_source`] for a pending visit, which hands back an
/// [`Opened`] like every other job of the navigation.
pub(super) fn prepare_resized_visit(
    mut view: super::buffer_store::Provider<Box<SourceView>>,
    mark: SourceMark,
    width: usize,
    height: usize,
) -> WorkerJob<Opened> {
    view.prepare_worker_view();
    WorkerJob::spawn_waking("Source preview", move |permit| {
        let (identity, payload) = view.split();
        resized_source(*payload, mark, width, height, None, permit).map(|view| {
            Opened::Source(super::buffer_store::Provider::join(
                identity,
                Box::new(view),
            ))
        })
    })
}

/// Keep all prepared reload windows in the same resize/readiness result.
pub(super) fn prepare_resized_reload(
    mut reload: super::navigation::reload::Reloaded,
    width: usize,
    height: usize,
) -> WorkerJob<Opened> {
    WorkerJob::spawn_waking("Reload source resize", move |permit| {
        let Opened::Source(view) = reload.primary else {
            return Err("Reload resize requires a source view".to_owned());
        };
        let mark = view.mark();
        let (identity, payload) = view.split();
        let view = resized_source(*payload, mark, width, height, None, permit)?;
        reload.primary = Opened::Source(super::buffer_store::Provider::join(
            identity,
            Box::new(view),
        ));
        Ok(Opened::Reload(Box::new(reload)))
    })
}

fn resized_source(
    mut view: SourceView,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
    permit: &WorkerPermit,
) -> Result<SourceView, String> {
    view.resize(width, height);
    view.set_external_picker_rows(picker_rows);
    view.restore_external_mark(mark);
    view.wait_for_first_viewport(permit)?;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn failed_open_returns_an_error_without_blocking_the_caller() {
        let link = FileLink {
            path: PathBuf::from("/nonexistent/ov-async-open-test.rs"),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let job = OpenJob::start(link, 80, 24);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(result) = job.poll() {
                assert!(matches!(result, Err(error) if error.contains("ov-async-open-test.rs")));
                break;
            }
            assert!(Instant::now() < deadline, "open worker stopped responding");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn automatic_source_open_detects_shebang_and_routes_document_cookie() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[
            ("script", b"#!/usr/bin/env python3\nprint(42)\n"),
            ("notes", b"# -*- org -*-\n* Heading\n"),
        ]);
        let link = |name: &str| FileLink {
            path: fixture.path().join(name),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let source = OpenJob::start(link("script"), 80, 24)
            .inner
            .wait_result()
            .unwrap()
            .into_source();
        assert!(source.first_viewport_has_syntax_color());
        assert!(matches!(
            OpenJob::start(link("notes"), 80, 24)
                .inner
                .wait_result()
                .unwrap(),
            Opened::Resolved(_)
        ));
    }

    #[test]
    fn opened_source_has_its_first_syntax_viewport_ready() {
        let path = std::env::temp_dir().join(format!("ov-syntax-open-{}.rs", std::process::id()));
        std::fs::write(&path, "fn highlighted() { let value = 1; }\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
            column: None,
        };
        let job = OpenJob::start(link, 80, 24);
        let deadline = Instant::now() + Duration::from_secs(5);
        let view = loop {
            if let Some(result) = job.poll() {
                break result.unwrap().into_source();
            }
            assert!(
                Instant::now() < deadline,
                "initial syntax viewport was not ready"
            );
            thread::sleep(Duration::from_millis(1));
        };
        assert!(view.first_viewport_ready());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn prepared_mjs_mark_is_styled_at_its_restored_viewport() {
        let path = std::env::temp_dir().join(format!("ov-mark-preview-{}.mjs", std::process::id()));
        let mut content = String::new();
        for index in 0..300 {
            content.push_str(&format!(
                "export const item{index} = /sample/.test('sample');\n"
            ));
        }
        std::fs::write(&path, content).unwrap();
        let job = prepared_source(
            FileLink {
                path: path.clone(),
                revision: None,
                line: None,
                search: None,
                column: None,
            },
            crate::mode::mode_for(&path),
            SourceMark {
                exact: None,
                line: 250,
                column: 1,
                screen_offset: 4,
            },
            80,
            24,
            Some(6),
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let view = loop {
            if let Some(result) = job.poll() {
                break result.unwrap().into_source();
            }
            assert!(Instant::now() < deadline, "mjs mark preview did not finish");
            thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(view.mark().line, 250);
        assert!(view.first_viewport_ready());
        assert!(view.first_viewport_has_syntax_color());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn prepared_source_uses_exact_captured_bytes_after_deletion() {
        let path =
            std::env::temp_dir().join(format!("ov-deleted-source-{}.rs", std::process::id()));
        let text = "fn retained() {}\n";
        std::fs::write(&path, text).unwrap();
        let resource =
            crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
        let modified = resource.modified;
        std::fs::remove_file(&path).unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        assert!(captured_resource_is_usable(&link, &resource, modified));
        let job = prepared_source(
            link,
            crate::mode::mode_for(&path),
            SourceMark {
                exact: None,
                line: 1,
                column: 1,
                screen_offset: 0,
            },
            80,
            24,
            None,
            Some((resource, modified)),
        );
        let view = job.wait_result().unwrap().into_source();
        assert!(view.buffer.resource.text().unwrap().contains("fn retained"));
    }

    #[test]
    fn captured_source_does_not_hide_other_metadata_errors() {
        let root =
            std::env::temp_dir().join(format!("ov-unreadable-source-{}", std::process::id()));
        let parent = root.join("parent");
        std::fs::create_dir_all(&parent).unwrap();
        let path = parent.join("code.rs");
        std::fs::write(&path, "fn retained() {}\n").unwrap();
        let resource =
            crate::resource::ResourceData::from_file(b"fn retained() {}\n".to_vec(), None, &path);
        let modified = resource.modified;
        std::fs::remove_dir_all(&parent).unwrap();
        std::fs::write(&parent, "not a directory").unwrap();
        let link = FileLink {
            path,
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        assert!(!captured_resource_is_usable(&link, &resource, modified));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn open_deadline_names_the_target() {
        let (inner, _send) = WorkerJob::expired_for_test();
        let job = OpenJob {
            inner,
            target: "src/example.rs".to_owned(),
            note: None,
        };
        assert_eq!(job.opening_status(), "Opening src/example.rs…");
        assert!(
            matches!(job.poll(), Some(Err(error)) if error.contains("src/example.rs") && error.contains("timed out"))
        );
    }

    #[test]
    fn queued_unpolled_borrowed_result_disposes_after_actual_send() {
        use crate::tui::buffer_store::{
            Availability, BufferStore, IdentityError, Provisional, ResourceKey,
        };
        struct DropProbe(mpsc::Sender<()>);
        impl Drop for DropProbe {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (signal, dropped) = mpsc::channel();
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: ResourceKey(PathBuf::from("queued.org"), None),
                    payload: DropProbe(signal),
                },
                &crate::mode::ORG_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        let borrowed = registered.begin_work().ok().unwrap();
        let job = WorkerJob::spawn("Queued lease disposal", move |_| Ok(borrowed));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !job.finished() {
            assert!(
                Instant::now() < deadline,
                "worker must finish its real send"
            );
            std::thread::yield_now();
        }
        assert_eq!(store.validate(runtime), Ok(Availability::CheckedOut));
        drop(job);
        dropped.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(store.validate(runtime), Err(IdentityError::InvalidBuffer));
    }
}
