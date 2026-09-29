//! Keep fallible source loading and external preview tools off the UI thread.

use super::{display_home_path, FileLink, SourceMark, SourceView};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const OPEN_DEADLINE: Duration = Duration::from_secs(15);

pub(super) struct OpenJob {
    inner: WorkerJob<SourceView>,
    target: String,
}

/// Only worker closures receive this capability. Blocking loaders can require
/// it, so the event loop cannot call them by accident.
pub(super) struct WorkerPermit(());

pub(super) struct WorkerJob<T> {
    result: Receiver<Result<T, String>>,
    started: Instant,
    label: &'static str,
}

/// A worker that publishes bounded updates without running its work on the UI thread.
pub(super) struct StreamJob<T> {
    updates: Receiver<T>,
    cancel: Arc<AtomicBool>,
}

impl<T: Send + 'static> StreamJob<T> {
    pub(super) fn spawn(
        work: impl FnOnce(&WorkerPermit, &AtomicBool, SyncSender<T>) + Send + 'static,
    ) -> Self {
        let (send, updates) = mpsc::sync_channel(4);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        thread::spawn(move || {
            let permit = WorkerPermit(());
            let _ = catch_unwind(AssertUnwindSafe(|| work(&permit, &worker_cancel, send)));
        });
        Self { updates, cancel }
    }

    pub(super) fn try_recv(&self) -> Result<T, TryRecvError> {
        self.updates.try_recv()
    }
}

impl<T> Drop for StreamJob<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl<T: Send + 'static> WorkerJob<T> {
    pub(super) fn spawn(
        label: &'static str,
        work: impl FnOnce(&WorkerPermit) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let (send, result) = mpsc::channel();
        thread::spawn(move || {
            let permit = WorkerPermit(());
            let opened = catch_unwind(AssertUnwindSafe(|| work(&permit)))
                .map_err(|_| format!("{label} worker panicked"))
                .and_then(|result| result);
            let _ = send.send(opened);
        });
        Self {
            result,
            started: Instant::now(),
            label,
        }
    }

    pub(super) fn poll(&self) -> Option<Result<T, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err(format!("{} worker stopped", self.label))),
            Err(TryRecvError::Empty) if self.started.elapsed() >= OPEN_DEADLINE => {
                Some(Err(format!("{} timed out", self.label)))
            }
            Err(TryRecvError::Empty) => None,
        }
    }
}

impl OpenJob {
    pub(super) fn start(link: FileLink, width: usize, height: usize) -> Self {
        let target = display_home_path(&link.path);
        Self {
            inner: WorkerJob::spawn("Source preview", move |permit| {
                let mut view =
                    SourceView::open(&link, width, height).map_err(|error| error.to_string())?;
                view.wait_for_first_viewport(permit, Duration::from_secs(14))?;
                Ok(view)
            }),
            target,
        }
    }

    pub(super) fn opening_status(&self) -> String {
        format!("Opening {}…", self.target)
    }

    pub(super) fn opened_status(&self) -> String {
        format!("Opened {}", self.target)
    }

    pub(super) fn cancelled_status(&self) -> String {
        format!("Cancelled opening {}", self.target)
    }

    pub(super) fn poll(&self) -> Option<Result<SourceView, String>> {
        self.inner.poll().map(|result| {
            result.map_err(|error| format!("Could not open {}: {error}", self.target))
        })
    }
}

/// Prepare a source view at its final viewport before the UI may display it.
/// History and mark previews use the same boundary as file opens.
pub(super) fn prepared_source(
    link: FileLink,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
) -> WorkerJob<SourceView> {
    WorkerJob::spawn("Source preview", move |permit| {
        let mut view = SourceView::open(&link, width, height).map_err(|error| error.to_string())?;
        view.set_external_picker_rows(picker_rows);
        view.restore_external_mark(mark);
        view.wait_for_first_viewport(permit, Duration::from_secs(14))?;
        Ok(view)
    })
}

pub(super) fn prepare_initial_source(
    link: FileLink,
    width: usize,
    height: usize,
) -> WorkerJob<SourceView> {
    WorkerJob::spawn("Source open", move |permit| {
        let mut view = SourceView::open(&link, width, height).map_err(|error| error.to_string())?;
        view.wait_for_first_viewport(permit, Duration::from_secs(14))?;
        Ok(view)
    })
}

pub(super) fn prepare_existing_source(
    mut view: SourceView,
    mark: SourceMark,
    width: usize,
    height: usize,
    picker_rows: Option<usize>,
) -> WorkerJob<SourceView> {
    WorkerJob::spawn("Source preview", move |permit| {
        view.resize(width, height);
        view.set_external_picker_rows(picker_rows);
        view.restore_external_mark(mark);
        view.wait_for_first_viewport(permit, Duration::from_secs(14))?;
        Ok(view)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn failed_open_returns_an_error_without_blocking_the_caller() {
        let link = FileLink {
            path: PathBuf::from("/nonexistent/ov-async-open-test.rs"),
            revision: None,
            line: None,
            search: None,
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
    fn opened_source_has_its_first_syntax_viewport_ready() {
        let path = std::env::temp_dir().join(format!("ov-syntax-open-{}.rs", std::process::id()));
        std::fs::write(&path, "fn highlighted() { let value = 1; }\n").unwrap();
        let link = FileLink {
            path: path.clone(),
            revision: None,
            line: Some(1),
            search: None,
        };
        let job = OpenJob::start(link, 80, 24);
        let deadline = Instant::now() + Duration::from_secs(5);
        let view = loop {
            if let Some(result) = job.poll() {
                break result.unwrap();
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
            },
            SourceMark {
                line: 250,
                screen_offset: 4,
            },
            80,
            24,
            Some(6),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let view = loop {
            if let Some(result) = job.poll() {
                break result.unwrap();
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
    fn stuck_open_has_a_ui_visible_deadline() {
        let (_send, result) = mpsc::channel();
        let job: WorkerJob<SourceView> = WorkerJob {
            result,
            started: Instant::now() - OPEN_DEADLINE,
            label: "Source preview",
        };
        assert!(matches!(job.poll(), Some(Err(error)) if error.contains("timed out")));
    }

    #[test]
    fn open_deadline_names_the_target() {
        let (_send, result) = mpsc::channel();
        let job = OpenJob {
            inner: WorkerJob {
                result,
                started: Instant::now() - OPEN_DEADLINE,
                label: "Source preview",
            },
            target: "src/example.rs".to_owned(),
        };
        assert_eq!(job.opening_status(), "Opening src/example.rs…");
        assert!(
            matches!(job.poll(), Some(Err(error)) if error.contains("src/example.rs") && error.contains("timed out"))
        );
    }
}
