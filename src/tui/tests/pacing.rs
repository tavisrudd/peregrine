//! Frame intervals, notices, input, page and wheel ramps, and bursts.

use crate::tui::motion::PointMotion;
use crate::tui::{
    frame_interval, frame_wait, half_page, input_pace, paced_frame_interval, App, Canvas,
    LinkPulse, PageRamp, ScrollBurst, WheelRamp,
};
use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[test]
fn position_flash_requires_movement_within_buffer_away_from_link_pulse() {
    let path = Path::new("sample.org");
    let mut app = App::new("* Heading\nBody\n", path, 80, 24);
    assert!(!crate::tui::should_show_position_notice(
        None, &app, 1, false
    ));
    assert!(!crate::tui::should_show_position_notice(
        Some(Path::new("other.org")),
        &app,
        1,
        false
    ));
    assert!(crate::tui::should_show_position_notice(
        Some(path),
        &app,
        1,
        false
    ));
    app.link_flash = Some(LinkPulse::new(1, String::new()));
    assert!(!crate::tui::should_show_position_notice(
        Some(path),
        &app,
        1,
        false
    ));
    assert!(crate::tui::should_show_position_notice(
        Some(path),
        &app,
        2,
        false
    ));
    assert!(!crate::tui::should_show_position_notice(
        Some(path),
        &app,
        2,
        true
    ));
}

#[test]
fn all_frames_use_the_width_based_rate_limit() {
    assert_eq!(frame_interval(40), Duration::from_micros(33_334));
    assert_eq!(frame_interval(60), Duration::from_micros(33_334));
    assert_eq!(frame_interval(61), Duration::from_micros(16_667));
    let now = Instant::now();
    assert_eq!(frame_wait(None, now), Duration::ZERO);
    assert_eq!(frame_wait(Some(now), now), Duration::ZERO);
    assert_eq!(
        frame_wait(Some(now + frame_interval(40)), now),
        frame_interval(40)
    );
    assert_eq!(
        frame_wait(Some(now + frame_interval(40)), now + Duration::from_secs(1)),
        Duration::ZERO
    );
}

#[test]
fn a_fast_run_in_a_previewing_picker_draws_thirty_frames_a_second() {
    use input_pace::{InputPace, Motion, FAST_RUN_FRAME, FAST_RUN_GAP};
    let now = Instant::now();
    let mut pace = InputPace::default();
    pace.motion(Motion::Line(1), now);
    pace.motion(Motion::Line(1), now + Duration::from_millis(11));
    let during = now + Duration::from_millis(12);
    assert_eq!(
        paced_frame_interval(100, &pace, true, during),
        FAST_RUN_FRAME
    );
    // Only pickers that preview are capped; phone width is 30 already.
    assert_eq!(
        paced_frame_interval(100, &pace, false, during),
        frame_interval(100)
    );
    assert_eq!(
        paced_frame_interval(54, &pace, true, during),
        FAST_RUN_FRAME
    );
    // The run ends a gap after its last motion: the full rate is back.
    let after = now + Duration::from_millis(11) + FAST_RUN_GAP;
    assert_eq!(
        paced_frame_interval(100, &pace, true, after),
        frame_interval(100)
    );
}

#[test]
fn resize_keeps_the_last_styled_view_until_a_background_stage_arrives() {
    let mut app = App::new(
        "* Heading\nA paragraph long enough to wrap differently at another width.\n",
        Path::new("note.org"),
        80,
        20,
    );
    let previous = app.view.text.clone();
    app.record_resize(32, 12);
    assert_eq!((app.width, app.height), (32, 12));
    assert_eq!(app.view.text, previous);
    app.draw(&mut Canvas::new(200, 60)).unwrap();
    assert_eq!(app.view.text, previous);
}

#[test]
fn arrow_keys_are_one_row_per_event_and_pages_ramp_only_after_repeats() {
    assert_eq!(ScrollBurst::Line(1).amount(8, 17), 8);
    assert_eq!(ScrollBurst::Line(-1).amount(8, 17), -8);
    let now = Instant::now();
    let mut pace = crate::tui::InputPace::default();
    let mut ramp = PageRamp::default();
    let mut push = |direction, millis| {
        ramp.push(
            &mut pace,
            direction,
            1,
            17,
            now + Duration::from_millis(millis),
        )
    };
    for tick in 0..3 {
        assert_eq!(push(1, tick * 40), 9);
    }
    assert_eq!(push(1, 120), 13);
    assert_eq!(push(1, 160), 17);
    assert_eq!(push(-1, 200), -9);
    assert_eq!(push(-1, 400), -9);
}

#[test]
fn another_input_ends_a_page_run_as_before_the_pace_tracker() {
    let now = Instant::now();
    let at = |millis| now + Duration::from_millis(millis);
    let mut pace = crate::tui::InputPace::default();
    let mut ramp = PageRamp::default();
    for tick in 0..4 {
        pace.motion(crate::tui::Motion::Page(1), now);
        ramp.push(&mut pace, 1, 1, 17, at(tick * 40));
    }
    // Pages coalesced into one burst ramp per page press.
    assert_eq!(ramp.push(&mut pace, 1, 2, 17, at(200)), 34);
    // A key between two fast presses starts the ramp over.
    pace.motion(crate::tui::Motion::Other, now);
    pace.motion(crate::tui::Motion::Page(1), now);
    assert_eq!(ramp.push(&mut pace, 1, 1, 17, at(220)), 9);
    // So does a wheel tick.
    pace.motion(crate::tui::Motion::Wheel(1), now);
    pace.motion(crate::tui::Motion::Page(1), now);
    assert_eq!(ramp.push(&mut pace, 1, 1, 17, at(240)), 9);
}

#[test]
fn trackpad_single_tick_moves_one_row_and_fast_ticks_ramp() {
    let now = Instant::now();
    let at = |millis| now + Duration::from_millis(millis);
    let mut pace = crate::tui::InputPace::default();
    let mut ramp = WheelRamp::default();
    assert_eq!(ramp.push(&mut pace, 1, 1, now), 1);
    assert_eq!(ramp.push(&mut pace, 1, 1, at(40)), 2);
    assert_eq!(ramp.push(&mut pace, 1, 1, at(80)), 2);
    assert_eq!(ramp.take_due(&mut pace, at(154)), None);
    assert_eq!(ramp.take_due(&mut pace, at(155)), Some(1));
    assert_eq!(ramp.take_due(&mut pace, at(180)), None);
    let mut pace = crate::tui::InputPace::default();
    let mut fast = WheelRamp::default();
    assert_eq!(fast.push(&mut pace, 1, 1, now), 1);
    assert_eq!(fast.push(&mut pace, 1, 1, at(10)), 2);
    assert_eq!(fast.push(&mut pace, 1, 1, at(20)), 3);
    assert_eq!(fast.push(&mut pace, 1, 1, at(30)), 4);
    assert_eq!(fast.take_due(&mut pace, at(105)), Some(3));
    assert_eq!(fast.take_due(&mut pace, at(130)), Some(2));
    assert_eq!(fast.take_due(&mut pace, at(155)), Some(1));
    assert_eq!(fast.take_due(&mut pace, at(180)), None);
    assert_eq!(ScrollBurst::Wheel(-1, 2).amount(1, 20), -1);
    let total_for_gap = |gap_ms: u64| {
        let mut pace = crate::tui::InputPace::default();
        let mut ramp = WheelRamp::default();
        let total = (0..12_u64)
            .map(|tick| ramp.push(&mut pace, 1, 1, at(tick * gap_ms)))
            .sum::<isize>();
        total + ramp.take_due(&mut pace, at(2000)).unwrap_or(0)
    };
    assert!(total_for_gap(20) > total_for_gap(40));
    assert!(total_for_gap(40) > total_for_gap(90));
    assert_eq!(total_for_gap(90), 12);
}

#[test]
fn another_input_ends_the_wheel_run_and_its_tail() {
    let now = Instant::now();
    let at = |millis| now + Duration::from_millis(millis);
    let mut pace = crate::tui::InputPace::default();
    let mut ramp = WheelRamp::default();
    for tick in 0..4 {
        pace.motion(crate::tui::Motion::Wheel(1), now);
        ramp.push(&mut pace, 1, 1, at(tick * 10));
    }
    assert_eq!(ramp.tail_due(&pace), Some(at(105)));
    // A wheel tick outside the body keeps the run and its tail.
    pace.motion(crate::tui::Motion::Wheel(1), now);
    assert_eq!(ramp.tail_due(&pace), Some(at(105)));
    // A key ends both: no tail, and the next tick starts at one row.
    pace.motion(crate::tui::Motion::Other, now);
    assert_eq!(ramp.tail_due(&pace), None);
    assert_eq!(ramp.take_due(&mut pace, at(200)), None);
    pace.motion(crate::tui::Motion::Wheel(1), now);
    assert_eq!(ramp.push(&mut pace, 1, 1, at(60)), 1);
    // A change of direction starts over too.
    assert_eq!(ramp.push(&mut pace, 1, 1, at(70)), 2);
    assert_eq!(ramp.push(&mut pace, -1, 1, at(80)), -1);
}

#[test]
fn same_direction_scroll_burst_matches_sequential_document_movement() {
    let source = (0..120)
        .map(|index| format!("* Heading {index}\nBody {index}\n"))
        .collect::<String>();
    for burst in [
        ScrollBurst::Line(1),
        ScrollBurst::Page(1),
        ScrollBurst::Wheel(1, 2),
        ScrollBurst::Line(-1),
        ScrollBurst::Page(-1),
        ScrollBurst::Wheel(-1, 2),
    ] {
        let mut sequential = App::new(&source, Path::new("x.org"), 40, 20);
        let mut combined = App::new(&source, Path::new("x.org"), 40, 20);
        sequential.move_point(80);
        combined.move_point(80);
        for _ in 0..8 {
            match burst {
                ScrollBurst::Line(direction) => sequential.move_point(direction),
                ScrollBurst::Page(direction) => sequential
                    .move_point(direction * half_page(sequential.viewport_height()) as isize),
                ScrollBurst::Wheel(direction, _) => {
                    sequential.mouse(MouseEvent {
                        kind: if direction > 0 {
                            MouseEventKind::ScrollDown
                        } else {
                            MouseEventKind::ScrollUp
                        },
                        column: 0,
                        row: 2,
                        modifiers: KeyModifiers::NONE,
                    });
                }
            }
        }
        combined.apply_scroll_burst(burst, burst.amount(8, combined.viewport_height()));
        assert_eq!(
            (combined.cursor, combined.top),
            (sequential.cursor, sequential.top)
        );
    }
}

#[test]
fn first_input_after_a_pause_skips_frame_pacing() {
    let now = Instant::now();
    let interval = frame_interval(100);
    let mut pace = crate::tui::InputPace::default();
    assert!(pace.input(now, interval));
    assert!(pace.input(now + interval, interval));
    assert!(!pace.input(now + interval * 2 - Duration::from_millis(1), interval));
}
