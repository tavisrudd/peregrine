//! The ticker's protocol, driven through its decision points: each test
//! holds the thread at one step, changes the in-flight state meanwhile and
//! checks the decision the thread makes after release. Waits are for
//! events, with a generous bound only so a broken protocol fails instead of
//! hanging; no assertion depends on timing.

use std::sync::{mpsc, Mutex};
use std::time::Instant;

use super::*;

/// Holds the ticker thread at one chosen step until released.
struct Gate {
    hold: Mutex<Option<Step>>,
    reached: Mutex<mpsc::Sender<Step>>,
    release: Mutex<mpsc::Receiver<()>>,
}

struct Harness {
    ticker: Ticker,
    gate: Arc<Gate>,
    reached: mpsc::Receiver<Step>,
    release: mpsc::Sender<()>,
}

impl Harness {
    /// A ticker whose thread stops at `hold` the first time it gets there.
    fn new(hold: Option<Step>) -> Self {
        let (reached_send, reached) = mpsc::channel();
        let (release, release_receive) = mpsc::channel();
        let gate = Arc::new(Gate {
            hold: Mutex::new(hold),
            reached: Mutex::new(reached_send),
            release: Mutex::new(release_receive),
        });
        let hook_gate = Arc::clone(&gate);
        let hook: Hook = Arc::new(move |step| {
            let held = {
                let mut hold = hook_gate.hold.lock().unwrap();
                let held = *hold == Some(step);
                if held {
                    *hold = None;
                }
                held
            };
            if held {
                hook_gate.reached.lock().unwrap().send(step).unwrap();
                hook_gate.release.lock().unwrap().recv().unwrap();
            }
        });
        Self {
            ticker: Ticker::start_with_hook(Engine::default(), hook),
            gate,
            reached,
            release,
        }
    }

    fn hold(&self, step: Step) {
        *self.gate.hold.lock().unwrap() = Some(step);
    }

    fn wait_reached(&self, step: Step) {
        assert_eq!(
            self.reached.recv_timeout(Duration::from_secs(10)).unwrap(),
            step
        );
    }

    fn release(&self) {
        self.release.send(()).unwrap();
    }
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let due = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < due, "never: {what}");
        std::thread::sleep(Duration::from_micros(200));
    }
}

#[test]
fn a_call_armed_between_reading_zero_and_parking_still_gets_ticks() {
    let harness = Harness::new(Some(Step::BeforePark));
    harness.wait_reached(Step::BeforePark);
    let guard = harness.ticker.arm();
    harness.release();
    wait_until("ticks after the late arm", || harness.ticker.ticks() > 0);
    drop(guard);
    wait_until("parked", || harness.ticker.parked());
}

#[test]
fn overlapping_calls_keep_the_ticker_running_until_the_last_ends() {
    let harness = Harness::new(None);
    let first = harness.ticker.arm();
    wait_until("first ticks", || harness.ticker.ticks() > 0);
    let second = harness.ticker.arm();
    drop(first);
    assert_eq!(harness.ticker.in_flight(), 1);
    let ticks = harness.ticker.ticks();
    wait_until("ticks with one call left", || {
        harness.ticker.ticks() > ticks
    });
    drop(second);
    wait_until("parked", || harness.ticker.parked());
    assert_eq!(harness.ticker.in_flight(), 0);
}

#[test]
fn a_new_call_racing_the_last_drop_during_a_wait_still_ticks() {
    let harness = Harness::new(None);
    let first = harness.ticker.arm();
    wait_until("first ticks", || harness.ticker.ticks() > 0);
    harness.hold(Step::AfterWait);
    harness.wait_reached(Step::AfterWait);
    let ticks = harness.ticker.ticks();
    drop(first);
    let second = harness.ticker.arm();
    harness.release();
    wait_until("the held wait's tick", || harness.ticker.ticks() > ticks);
    drop(second);
    wait_until("parked", || harness.ticker.parked());
}

#[test]
fn a_call_ending_during_a_wait_gets_no_further_tick() {
    let harness = Harness::new(None);
    let guard = harness.ticker.arm();
    wait_until("first ticks", || harness.ticker.ticks() > 0);
    harness.hold(Step::AfterWait);
    harness.wait_reached(Step::AfterWait);
    let ticks = harness.ticker.ticks();
    drop(guard);
    harness.release();
    wait_until("parked", || harness.ticker.parked());
    assert_eq!(harness.ticker.ticks(), ticks);
}

#[test]
fn dropping_the_ticker_while_parked_ends_its_thread() {
    let harness = Harness::new(None);
    wait_until("parked", || harness.ticker.parked());
    let shared = Arc::clone(&harness.ticker.shared);
    drop(harness.ticker);
    wait_until("the thread ended", || shared.exited.load(Ordering::SeqCst));
    // The thread let go of its state, engine included.
    wait_until("only this test holds the state", || {
        Arc::strong_count(&shared) == 1
    });
}
