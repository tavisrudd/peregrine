//! Destination pulse selection and composition.

use super::support::rgb;
use crate::navigation_target::{InitialTarget, JumpTarget};
use crate::tui::{App, Canvas, LinkPulse, link_target_needle};
use std::{path::Path, time::Duration};

#[test]
fn link_pulse_prefers_visible_destination_text() {
    let source = "* Root\n#+begin_src sh\necho ok # (ref:day)\n#+end_src\nSee <<anchor>> and exact phrase.\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 20);
    for (line, target, needle) in [
        (3, "(day)", "(ref:day)"),
        (5, "anchor", ""),
        (5, "file:x.org::exact phrase", "exact phrase"),
    ] {
        app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Line(line)))
            .unwrap();
        app.pulse_link_target(target);
        let pulse = app.link_flash.as_ref().unwrap();
        assert_eq!(pulse.line, line);
        assert_eq!(pulse.needle, needle);
    }
    app.pulse_link_target("file:x.org::/exact\\s+phrase/");
    assert_eq!(app.link_flash.as_ref().unwrap().needle, "exact phrase");
    app.pulse_link_target("line:5");
    assert_eq!(app.link_flash.as_ref().unwrap().needle, "");
    assert_eq!(link_target_needle("(day)").as_deref(), Some("(ref:day)"));
}

#[test]
fn org_id_link_pulses_the_landed_headline() {
    let source = "* TODO Target heading\n:PROPERTIES:\n:ID: org:target\n:END:\nBody text.\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 20);
    app.apply_initial_target(&InitialTarget::Jump(JumpTarget::Id("org:target".into())))
        .unwrap();
    app.pulse_link_target("id:org:target");
    let pulse = app.link_flash.as_ref().unwrap();
    assert_eq!(pulse.line, 1);
    assert_eq!(pulse.needle, "Target heading");
    assert_eq!(link_target_needle("id:org:target"), None);
}

#[test]
fn custom_id_link_pulses_its_headline() {
    let source = "* TODO Custom heading\n:PROPERTIES:\n:CUSTOM_ID: custom\n:END:\n";
    let mut app = App::new(source, Path::new("x.org"), 80, 20);
    let Some(crate::tui::InternalLink::Here(target)) =
        crate::tui::internal_link(source, Path::new("x.org"), "#custom").unwrap()
    else {
        panic!("custom ID did not resolve");
    };
    app.apply_initial_target(&target).unwrap();
    app.pulse_link_target("file:x.org::#custom");
    assert_eq!(app.link_flash.as_ref().unwrap().needle, "Custom heading");
}

#[test]
fn file_link_custom_id_pulses_remote_headline() {
    use crate::test_fixtures::{FixtureDir, fixture};
    let dir = FixtureDir::new(&[
        fixture!("examples/link-test/links.org"),
        fixture!("examples/link-test/other.org"),
    ]);
    let fixture = dir.path().join("examples/link-test/links.org");
    let link = crate::tui::file_link_target(&fixture, "file:other.org::#remote-custom").unwrap();
    let (app, _, _) = crate::tui::open_org_file_link(&link, 80, 24).unwrap();
    assert_eq!(app.link_flash.as_ref().unwrap().needle, "Remote target");
    let link =
        crate::tui::file_link_target(&fixture, "file:other.org::/unique\\s+remote\\s+phrase/")
            .unwrap();
    let (app, _, _) = crate::tui::open_org_file_link(&link, 80, 24).unwrap();
    assert_eq!(
        app.link_flash.as_ref().unwrap().needle,
        "unique remote phrase"
    );
}

#[test]
fn stage_adoption_keeps_a_pulse_only_for_the_same_prepared_text() {
    let source = "* Target\nbody\n";
    let path = Path::new("pulse-stage.org");
    let document = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        source,
        path,
    );
    let mut app = App::from_document(&document, path, 80, 20);
    app.link_flash = Some(LinkPulse::new(1, "Target".to_owned()));
    let started = app.link_flash.as_ref().unwrap().started;

    app.adopt_stage(App::from_document(&document, path, 54, 20));
    assert_eq!(app.link_flash.as_ref().unwrap().started, started);

    let replacement = crate::document::OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        source,
        path,
    );
    app.adopt_stage(App::from_document(&replacement, path, 54, 20));
    assert!(app.link_flash.is_none());
}

/// `line` on a one-row canvas with `pulse` painted over it at `at`.
fn pulsed(line: &str, pulse: &LinkPulse, at: std::time::Instant) -> Canvas {
    let mut canvas = Canvas::new(40, 1);
    canvas.text_mapped(0, 0, line, 40);
    crate::tui::draw_link_pulse(&mut canvas, 0, pulse, at, None);
    canvas
}

#[test]
fn link_pulse_eases_up_and_down_on_only_the_target_span() {
    let pulse = LinkPulse::new(1, "target".into());
    let start = pulse.started;
    let line = "before target after";
    let painted = pulsed(line, &pulse, start + Duration::from_millis(300));
    assert_eq!(painted.row_text(0).trim_end(), line);
    let row = painted.row(0);
    assert_eq!(rgb(&painted, row[6].bg), None);
    assert!((7..13).all(|column| rgb(&painted, row[column].bg) == Some([44, 93, 164])));
    assert_eq!(rgb(&painted, row[13].bg), None);
    let start_bg = pulse.background_rgb(start, None);
    let rising = pulse.background_rgb(start + Duration::from_millis(150), None);
    let peak = pulse.background_rgb(start + Duration::from_millis(300), None);
    let falling = pulse.background_rgb(start + Duration::from_millis(550), None);
    let end_bg = pulse.background_rgb(start + Duration::from_millis(800), None);
    assert_eq!(start_bg, end_bg);
    assert_eq!(rising, falling);
    assert_ne!(start_bg, rising);
    assert_ne!(rising, peak);
    assert_eq!(pulse.next_deadline(), start + Duration::from_millis(16));
    let mut slot = Some(pulse);
    assert!(crate::tui::pulse::tick(
        &mut slot,
        start + Duration::from_millis(16)
    ));
    let pulse = slot.as_ref().unwrap();
    assert_eq!(pulse.next_deadline(), start + Duration::from_millis(32));
    assert!(pulse.active(start));
}

#[test]
fn pulse_slots_tick_without_allocation_and_clear_at_the_deadline() {
    let mut slots = [
        Some(LinkPulse::new(1, "first".to_owned())),
        Some(LinkPulse::new(2, "second".to_owned())),
    ];
    let start = slots[0].as_ref().unwrap().started;
    let second_start = slots[1].as_ref().unwrap().started;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert!(!crate::tui::pulse::tick(
            &mut slots[0],
            start + Duration::from_millis(15)
        ));
        assert!(!crate::tui::pulse::tick(
            &mut slots[1],
            start + Duration::from_millis(15)
        ));
        assert!(crate::tui::pulse::tick(
            &mut slots[0],
            start + Duration::from_millis(16)
        ));
        assert!(crate::tui::pulse::tick(
            &mut slots[0],
            start + Duration::from_millis(800)
        ));
        assert!(slots[0].is_none());
        assert!(slots[1].is_some());
        assert!(crate::tui::pulse::tick(
            &mut slots[1],
            second_start + Duration::from_millis(800)
        ));
        assert!(slots[1].is_none());
    });
    assert_eq!(allocations, 0);
}

#[test]
fn pulse_composites_over_each_syntax_frame_without_resetting_foreground() {
    let pulse = LinkPulse::new(1, "target".into());
    let first = "\x1b[38;2;81;175;239mtar\x1b[0m\x1b[38;2;201;150;110mget\x1b[0m tail";
    let second = "\x1b[38;2;130;190;90mtar\x1b[0m\x1b[38;2;230;180;120mget\x1b[0m tail";
    // The blue link colour is lightened at the pulse's peak; others stay.
    for (frame, colors) in [
        (first, [[235, 242, 255], [201, 150, 110]]),
        (second, [[130, 190, 90], [230, 180, 120]]),
    ] {
        let painted = pulsed(frame, &pulse, pulse.started + Duration::from_millis(300));
        assert_eq!(painted.row_text(0).trim_end(), "target tail");
        let row = painted.row(0);
        assert_eq!(rgb(&painted, row[0].fg), Some(colors[0]));
        assert_eq!(rgb(&painted, row[3].fg), Some(colors[1]));
        assert!((0..6).all(|column| rgb(&painted, row[column].bg) == Some([44, 93, 164])));
        assert_eq!(rgb(&painted, row[7].bg), None);
    }
}

#[test]
fn shared_painter_uses_the_callers_cell_span_and_under_color_without_allocation() {
    let pulse = LinkPulse::new(1, "not-used-for-geometry".to_owned());
    let now = pulse.started + Duration::from_millis(300);
    let mut canvas = Canvas::new(40, 1);
    canvas.text_mapped(0, 0, "before target after", 40);
    let under = Some([12, 34, 56]);
    crate::tui::pulse::paint(
        &mut canvas,
        0,
        &pulse,
        now,
        under.map(crate::tui::pulse::PulseUnderlay::Row),
        Some((7, 13)),
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        crate::tui::pulse::paint(
            &mut canvas,
            0,
            &pulse,
            now,
            under.map(crate::tui::pulse::PulseUnderlay::Row),
            Some((7, 13)),
        );
    });
    assert_eq!(allocations, 0);
    assert_eq!(canvas.row_text(0).trim_end(), "before target after");
    let row = canvas.row(0);
    let expected = pulse.background_rgb(now, under);
    assert_eq!(rgb(&canvas, row[6].bg), None);
    assert!((7..13).all(|column| rgb(&canvas, row[column].bg) == Some(expected)));
    assert_eq!(rgb(&canvas, row[13].bg), None);
}

#[test]
fn pulse_lightens_only_blue_foreground_and_restores_it_after_target() {
    let pulse = LinkPulse::new(1, "link".into());
    let line = "\x1b[38;2;81;175;239mlink tail\x1b[0m";
    let peak = pulsed(line, &pulse, pulse.started + Duration::from_millis(300));
    assert_eq!(peak.row_text(0).trim_end(), "link tail");
    assert_eq!(rgb(&peak, peak.row(0)[0].fg), Some([235, 242, 255]));
    assert_eq!(rgb(&peak, peak.row(0)[4].fg), Some([81, 175, 239]));
    let beginning = pulsed(line, &pulse, pulse.started);
    assert_eq!(
        rgb(&beginning, beginning.row(0)[0].fg),
        Some([81, 175, 239])
    );
    let red = "\x1b[38;2;230;150;110mlink tail\x1b[0m";
    let red_painted = pulsed(red, &pulse, pulse.started + Duration::from_millis(300));
    assert_eq!(
        rgb(&red_painted, red_painted.row(0)[0].fg),
        Some([230, 150, 110])
    );
}

#[test]
fn line_fallback_pulses_text_without_padding() {
    let pulse = LinkPulse::new(1, String::new());
    let painted = pulsed(
        "  visible text   ",
        &pulse,
        pulse.started + Duration::from_millis(300),
    );
    assert_eq!(painted.row_text(0).trim_end(), "  visible text");
    let row = painted.row(0);
    assert_eq!(rgb(&painted, row[1].bg), None);
    assert!((2..14).all(|column| rgb(&painted, row[column].bg) == Some([44, 93, 164])));
    assert_eq!(rgb(&painted, row[14].bg), None);
}

#[test]
fn first_cell_underlay_does_not_spread_across_the_landing_pulse() {
    use crate::tui::pulse::{PulseUnderlay, paint};
    let mut pulse = LinkPulse::new(1, "target".into());
    let now = pulse.started + Duration::from_millis(550);
    let color = [38, 38, 38];
    for (span, limit) in [
        (Some((0, 6)), None),
        (Some((2, 6)), None),
        (Some((0, 6)), Some(1)),
        (Some((0, 0)), None),
        (None, None),
    ] {
        pulse.max_columns = limit;
        let mut canvas = Canvas::new(8, 1);
        canvas.text_mapped(0, 0, "target", 8);
        canvas.fill_background(0, 0, 1, color);
        let under = Some(PulseUnderlay::FirstCell(color));
        paint(&mut canvas, 0, &pulse, now, under, span);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                paint(&mut canvas, 0, &pulse, now, under, span);
            }
        });
        assert_eq!(allocations, 0);
        for column in 0..8 {
            let painted = span.is_some_and(|(from, to)| {
                let to = limit.map_or(to, |limit| to.min(from + limit));
                (from..to).contains(&column)
            });
            let expected = if painted {
                Some(pulse.background_rgb(now, (column == 0).then_some(color)))
            } else {
                (column == 0).then_some(color)
            };
            assert_eq!(
                rgb(&canvas, canvas.row(0)[column].bg),
                expected,
                "column {column}"
            );
        }
    }
}
