//! Demand and publication gates for worker-owned embedded syntax preparation.

use super::*;
use crate::faces::SyntaxTheme;
use std::sync::{Condvar, Mutex, Weak};

#[derive(Default)]
struct Control {
    calls: usize,
    cancelled: usize,
    allowed: usize,
}

struct ControlledHighlight {
    control: Mutex<Control>,
    changed: Condvar,
}

// Only the coherent lifecycle test below uses this capability. Its workers
// finish before the control is reset, so there is no leaked static test state
// or concurrent test sharing a detector.
static DETECTOR: ControlledHighlight = ControlledHighlight {
    control: Mutex::new(Control {
        calls: 0,
        cancelled: 0,
        allowed: 0,
    }),
    changed: Condvar::new(),
};

impl pere_syntax::highlight::Highlight for ControlledHighlight {
    fn syntax(&self) -> Option<&'static str> {
        Some("Plain Text")
    }

    fn embedded_regions(
        &self,
        _source: &[u8],
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Option<Vec<pere_syntax::highlight::EmbeddedRegion>> {
        let mut control = self.control.lock().unwrap();
        control.calls += 1;
        let call = control.calls;
        self.changed.notify_all();
        let deadline = Instant::now() + Duration::from_secs(10);
        while control.allowed < call {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "test did not release detector call {call}"
            );
            control = self.changed.wait_timeout(control, remaining).unwrap().0;
        }
        drop(control);

        if cancelled() {
            let mut control = self.control.lock().unwrap();
            control.cancelled += 1;
            self.changed.notify_all();
            None
        } else {
            Some(vec![pere_syntax::highlight::EmbeddedRegion {
                lines: 0..1,
                indent: 0,
                syntax: Some("Python"),
            }])
        }
    }
}

impl ControlledHighlight {
    fn wait_for(&self, condition: impl Fn(&Control) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut control = self.control.lock().unwrap();
        while !condition(&control) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "worker did not reach the detector gate"
            );
            control = self.changed.wait_timeout(control, remaining).unwrap().0;
        }
    }

    fn allow(&self, calls: usize) {
        self.control.lock().unwrap().allowed = calls;
        self.changed.notify_all();
    }
}

struct Worker {
    requests: Option<mpsc::Sender<WorkerInput>>,
    results: crate::worker::UiReceiver<HighlightResult>,
    token: Weak<()>,
    _actor: WorkerJob<()>,
}

impl Worker {
    fn new() -> Self {
        *DETECTOR.control.lock().unwrap() = Control::default();
        let setup = WorkerSetup {
            parsed_lines: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            source: Arc::new(crate::resource::ResourceBytes::new(b"print(1)\n".to_vec())),
            line_starts: None,
            path: PathBuf::from("embedded.txt"),
            total: 1,
            delta_rows: None,
            full_eligible: false,
            demand: HighlightDemand::Visible,
            typed_eligible: true,
            highlight: &DETECTOR,
            syntax: SyntaxColours::default(),
        };
        let (requests, input) = mpsc::channel();
        let (output, results) = crate::worker::ui_channel(crate::wake::SOURCE_RESULTS);
        let token = Arc::new(());
        let weak = Arc::downgrade(&token);
        let actor = spawn_highlight_worker(setup, input, output, token);
        Self {
            requests: Some(requests),
            results,
            token: weak,
            _actor: actor,
        }
    }

    fn send(&self, epoch: usize, active: bool, theme: Option<SyntaxTheme>) {
        self.requests
            .as_ref()
            .unwrap()
            .send(WorkerInput::Demand(Request {
                epoch,
                chunks: if active { vec![0] } else { Vec::new() },
                visible: Some(if active { vec![vec![0]] } else { Vec::new() }),
                full_pass: false,
                syntax: SyntaxColours {
                    theme,
                    ..SyntaxColours::default()
                },
                context: None,
                notification: crate::wake::NotificationContext::capture()
                    .for_worker(crate::wake::SOURCE_RESULTS),
            }))
            .unwrap();
    }

    fn expect_chunk(&self, wanted_epoch: usize, wanted_theme: Option<SyntaxTheme>) {
        match self.results.recv_timeout(Duration::from_secs(10)).unwrap() {
            HighlightResult::Chunk {
                epoch,
                chunk,
                visible,
                rows,
                typed,
                syntax,
                approximate: false,
            } => {
                assert_eq!(epoch, wanted_epoch, "superseded demand published a chunk");
                assert_eq!(syntax.theme, wanted_theme);
                assert_eq!(chunk, 0);
                assert_eq!(visible, Some(vec![0]));
                assert_eq!(pere_text::strip_ansi(&rows.unwrap()[0]), "print(1)");
                assert!(typed.is_some());
            }
            HighlightResult::Chunk { .. } => panic!("the first chunk had approximate rows"),
            HighlightResult::FullComplete(..) => panic!("viewport demand started a full pass"),
        }
    }

    fn close(&mut self) {
        self.requests.take();
        DETECTOR.allow(usize::MAX);
        assert!(matches!(
            self.results.recv_timeout(Duration::from_secs(10)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.token.upgrade().is_some() {
            assert!(
                Instant::now() < deadline,
                "closed worker retained its token"
            );
            thread::yield_now();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Also release a blocked detector on assertion failure; never strand a
        // syntax thread waiting on test-only control after this fixture exits.
        self.requests.take();
        DETECTOR.allow(usize::MAX);
    }
}

#[test]
fn embedded_detection_obeys_demand_cancellation_and_publication() {
    // Closing a worker that never received a demand proves lazy preparation
    // after the thread has actually exited, without a timed absence assertion.
    let mut idle = Worker::new();
    idle.close();
    assert_eq!(DETECTOR.control.lock().unwrap().calls, 0);

    let mut worker = Worker::new();
    worker.send(1, true, None);
    DETECTOR.wait_for(|control| control.calls == 1);
    worker.send(2, false, None);
    DETECTOR.allow(1);
    DETECTOR.wait_for(|control| control.cancelled == 1);
    assert!(matches!(
        worker.results.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));

    worker.send(3, true, None);
    DETECTOR.wait_for(|control| control.calls == 2);
    let (themes, errors) =
        crate::tui::theme::parse_faces_file("[themes.embedded]\nsyntax-theme = \"Nord\"\n");
    assert!(errors.is_empty(), "{errors:?}");
    let newest_theme = themes.themes["embedded"].settings.syntax_theme;
    assert!(newest_theme.is_some());
    worker.send(4, true, newest_theme);
    DETECTOR.allow(2);
    worker.expect_chunk(4, newest_theme);
    assert_eq!(DETECTOR.control.lock().unwrap().calls, 2);

    // A completed immutable plan survives later demands and theme changes.
    worker.send(5, true, None);
    worker.expect_chunk(5, None);
    assert_eq!(DETECTOR.control.lock().unwrap().calls, 2);
    worker.close();

    let mut closing = Worker::new();
    closing.send(1, true, None);
    DETECTOR.wait_for(|control| control.calls == 1);
    closing.close();
    let control = DETECTOR.control.lock().unwrap();
    assert_eq!(control.calls, 1);
    assert_eq!(control.cancelled, 1);
}
