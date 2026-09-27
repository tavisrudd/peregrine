//! Keep fallible source loading and external preview tools off the UI thread.

use super::{FileLink, SourceView};
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

const OPEN_DEADLINE: Duration = Duration::from_secs(15);

pub(super) struct OpenJob {
    result: Receiver<Result<SourceView, String>>,
    started: Instant,
}

impl OpenJob {
    pub(super) fn start(link: FileLink, width: usize, height: usize) -> Self {
        let (send, result) = mpsc::channel();
        thread::spawn(move || {
            let opened = catch_unwind(AssertUnwindSafe(|| SourceView::open(&link, width, height)))
                .map_err(|_| "Source preview worker panicked".to_owned())
                .and_then(|result| result.map_err(|error| error.to_string()));
            let _ = send.send(opened);
        });
        Self {
            result,
            started: Instant::now(),
        }
    }

    pub(super) fn poll(&self) -> Option<Result<SourceView, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => {
                Some(Err("Source preview worker stopped".to_owned()))
            }
            Err(TryRecvError::Empty) if self.started.elapsed() >= OPEN_DEADLINE => {
                Some(Err("Source preview timed out".to_owned()))
            }
            Err(TryRecvError::Empty) => None,
        }
    }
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
                assert!(result.is_err());
                break;
            }
            assert!(Instant::now() < deadline, "open worker stopped responding");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn stuck_open_has_a_ui_visible_deadline() {
        let (_send, result) = mpsc::channel();
        let job = OpenJob {
            result,
            started: Instant::now() - OPEN_DEADLINE,
        };
        assert!(matches!(job.poll(), Some(Err(error)) if error.contains("timed out")));
    }
}
