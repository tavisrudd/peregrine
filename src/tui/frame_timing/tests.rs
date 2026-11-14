use super::{FRAME_BUDGET, FrameTimer, Trigger};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::{Duration, Instant};

#[test]
fn a_frame_over_budget_reports_its_phases_and_pacing_is_not_counted() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let key = Trigger::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    let mut timer = FrameTimer::default();
    timer.input(start, key);
    timer.input(at(1), Trigger::Wake);
    timer.pass(at(2));
    timer.add_paced(Duration::from_millis(30));
    timer.hold(at(33));
    timer.canvas(at(38));
    let (trigger, budget, total, phases) = timer.presented(at(40), at(41)).unwrap();
    assert_eq!((trigger, budget), (key, FRAME_BUDGET));
    assert_eq!(total, Duration::from_millis(11));
    assert_eq!(phases.input, Duration::from_millis(2));
    assert_eq!(phases.update, Duration::from_millis(1));
    assert_eq!(phases.code_hold, Duration::from_millis(5));
    assert_eq!(phases.canvas, Duration::from_millis(2));
    assert_eq!(phases.present, Duration::from_millis(1));
    // The timer resets: the next frame starts fresh and fits.
    timer.input(at(50), key);
    timer.pass(at(51));
    timer.canvas(at(52));
    assert!(timer.presented(at(53), at(54)).is_none());
    // Paced time alone does not make a frame slow.
    timer.input(at(60), key);
    timer.add_paced(Duration::from_millis(30));
    timer.canvas(at(91));
    assert!(timer.presented(at(92), at(93)).is_none());
}

#[test]
fn a_wake_that_only_refreshed_the_log_is_not_reported() {
    let start = Instant::now();
    let mut timer = FrameTimer::default();
    timer.drawing(start);
    timer.log_refreshed();
    timer.canvas(start + Duration::from_millis(20));
    assert!(
        timer
            .presented(
                start + Duration::from_millis(21),
                start + Duration::from_millis(22)
            )
            .is_none()
    );
    let mut timer = FrameTimer::default();
    timer.drawing(start);
    timer.canvas(start + Duration::from_millis(20));
    assert!(
        timer
            .presented(
                start + Duration::from_millis(21),
                start + Duration::from_millis(22)
            )
            .is_some()
    );
}
