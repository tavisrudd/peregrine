use super::*;

fn at(start: Instant, millis: u64) -> Instant {
    start + Duration::from_millis(millis)
}

#[test]
fn input_starts_a_burst_only_after_a_quiet_interval() {
    let start = Instant::now();
    let quiet = Duration::from_millis(16);
    let mut pace = InputPace::default();
    assert!(pace.input(start, quiet));
    assert!(!pace.input(at(start, 15), quiet));
    assert!(pace.input(at(start, 31), quiet));
}

#[test]
fn resizes_are_fast_only_inside_the_threshold() {
    let start = Instant::now();
    let within = Duration::from_millis(60);
    let mut pace = InputPace::default();
    assert!(!pace.resize(start, within));
    assert!(pace.resize(at(start, 59), within));
    assert!(!pace.resize(at(start, 119), within));
}

#[test]
fn steps_measure_one_run_of_one_kind_and_direction() {
    let start = Instant::now();
    let mut pace = InputPace::default();
    assert_eq!(pace.step(Motion::Page(1), 1, start), None);
    assert_eq!(
        pace.step(Motion::Page(1), 2, at(start, 80)),
        Some(Duration::from_millis(40))
    );
    // A change of direction starts a new run.
    assert_eq!(pace.step(Motion::Page(-1), 1, at(start, 90)), None);
    // An input of the same kind keeps the run; another kind ends it.
    pace.motion(Motion::Page(-1), start);
    assert!(pace.in_run(Motion::Page(0)));
    pace.motion(Motion::Other, start);
    assert!(!pace.in_run(Motion::Page(0)));
    assert_eq!(pace.step(Motion::Page(-1), 1, at(start, 100)), None);
    // A wheel input ends a page run.
    pace.motion(Motion::Wheel(1), start);
    assert_eq!(pace.step(Motion::Page(-1), 1, at(start, 102)), None);
}

#[test]
fn only_scroll_motions_inside_the_gap_are_fast() {
    let start = Instant::now();
    let gap = Duration::from_millis(100);
    let mut pace = InputPace::default();
    pace.motion(Motion::Line(1), start);
    assert_eq!(pace.fast_until(gap), None, "one press is not fast");
    pace.motion(Motion::Line(1), at(start, 101));
    assert_eq!(pace.fast_until(gap), None, "presses a gap apart");
    pace.motion(Motion::Other, at(start, 110));
    pace.motion(Motion::Resize, at(start, 120));
    assert_eq!(pace.fast_until(gap), None, "only scrolling counts");
    pace.motion(Motion::Wheel(1), at(start, 130));
    assert_eq!(pace.fast_until(gap), Some(at(start, 230)));
    pace.scrolled(at(start, 200));
    assert_eq!(pace.fast_until(gap), Some(at(start, 300)));
}
