use super::*;
#[test]
fn validation_and_policy_round_trip() {
    assert_eq!(FrameRate::default(), FrameRate::Unrestricted);
    for policy in FpsPolicy::ALL {
        assert_eq!(policy.label().parse::<FpsPolicy>(), Ok(policy));
        for width in [54, 100] {
            assert_eq!(policy.resolve(width).policy(), policy);
        }
    }
    for invalid in [-1, 0, 1, 5, 10, 15, 59, 61, 240, 241, i64::MAX] {
        assert!(FrameRate::from_fps(invalid).is_none());
    }
}
#[test]
fn default_is_unrestricted_at_every_width() {
    for width in [0, 1, 54, 60, 61, 100, 157] {
        let rate = FrameRate::startup(None, width, None);
        assert_eq!(rate, FrameRate::Unrestricted);
        assert_eq!(rate.interval(), Duration::ZERO);
        assert_eq!(rate.resized(54), FrameRate::Unrestricted);
    }
    for spelling in ["none", "no"] {
        assert_eq!(spelling.parse::<FpsPolicy>(), Ok(FpsPolicy::Unrestricted));
    }
}

#[test]
fn auto_resolves_desktop_and_phone_and_tracks_terminal_resize() {
    for width in [0, 1, 54, 60] {
        let rate = FrameRate::startup(Some(FpsPolicy::Auto), width, None);
        assert_eq!(rate, FrameRate::AutoPhone);
        assert_eq!(rate.interval(), FrameRate::Fps60.interval());
        assert_eq!(rate.resized(100), FrameRate::AutoDesktop);
    }
    for width in [61, 100, 157] {
        let rate = FrameRate::startup(Some(FpsPolicy::Auto), width, None);
        assert_eq!(rate, FrameRate::AutoDesktop);
        assert_eq!(rate.interval(), Duration::ZERO);
        assert_eq!(rate.resized(54), FrameRate::AutoPhone);
    }
}

#[test]
fn cli_overrides_configuration_and_explicit_rates_survive_resize() {
    for width in [54, 100] {
        for policy in [
            FpsPolicy::Unrestricted,
            FpsPolicy::Auto,
            FpsPolicy::Fps30,
            FpsPolicy::Fps60,
            FpsPolicy::Fps120,
        ] {
            assert_eq!(
                FrameRate::startup(Some(FpsPolicy::Fps120), width, Some(policy)),
                policy.resolve(width)
            );
            assert_eq!(
                FrameRate::startup(Some(policy), width, None),
                policy.resolve(width)
            );
        }
    }
    for policy in [FpsPolicy::Fps30, FpsPolicy::Fps60, FpsPolicy::Fps120] {
        let rate = policy.resolve(100);
        assert_eq!(rate.resized(54), rate);
    }
    for invalid in ["0", "unrestricted", "fast", "240", "AUTO", "NONE"] {
        assert!(invalid.parse::<FpsPolicy>().is_err());
    }
}

#[test]
fn the_menu_selects_the_current_policy_and_applies_the_chosen_one() {
    use crate::tui::choice_list::{
        tests::{key, test_layout},
        Action, ChoiceEffects,
    };
    use crate::tui::{message_log::MessageLog, navigation::Navigation, App};
    use crossterm::event::KeyCode;
    use std::path::Path;

    let mut nav = Navigation::new(
        App::new("* Heading\n", Path::new("x.org"), 80, 24),
        None,
        false,
        "x.org".into(),
    );
    let mut messages = MessageLog::default();
    let mut view = None;
    // Automatic policy at either width selects auto.
    for (current, columns) in [(FrameRate::AutoPhone, 54), (FrameRate::Fps60, 100)] {
        let mut list = menu(current);
        let entries: Vec<_> = list.entries().collect();
        assert_eq!(
            entries.iter().map(|(label, _)| *label).collect::<Vec<_>>(),
            ["none", "auto", "30", "60", "120"]
        );
        let selected = list.selected();
        assert_eq!(selected, if current == FrameRate::Fps60 { 3 } else { 1 });
        for (index, (_, note)) in entries.iter().enumerate() {
            assert_eq!(note.ends_with(", current"), index == selected, "{note}");
        }
        // Esc leaves the rate alone.
        assert_eq!(
            list.handle(
                key(KeyCode::Esc),
                &mut nav.app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Cancel
        );

        // `auto` resolves against the terminal's width.
        let mut list = menu(current);
        list.set_query("auto");
        let Action::Accept(entry) = list.handle(
            key(KeyCode::Enter),
            &mut nav.app,
            &mut view,
            24,
            test_layout(24),
        ) else {
            panic!("RET accepts");
        };
        let mut rate = current;
        list.accept(
            entry,
            &mut ChoiceEffects {
                navigation: &mut nav,
                messages: &mut messages,
                frame_rate: &mut rate,
                columns,
            },
        );
        let expected = FpsPolicy::Auto.resolve(columns);
        assert_eq!(rate, expected);
        assert_eq!(
            nav.app.echo_message.as_deref(),
            Some(format!("Frame rate: {expected}").as_str())
        );
    }

    // An explicit rate applies at every width.
    let mut list = menu(FrameRate::Unrestricted);
    assert_eq!(list.selected(), 0);
    list.set_query("120");
    let Action::Accept(entry) = list.handle(
        key(KeyCode::Enter),
        &mut nav.app,
        &mut view,
        24,
        test_layout(24),
    ) else {
        panic!("RET accepts");
    };
    let mut rate = FrameRate::Unrestricted;
    list.accept(
        entry,
        &mut ChoiceEffects {
            navigation: &mut nav,
            messages: &mut messages,
            frame_rate: &mut rate,
            columns: 54,
        },
    );
    assert_eq!(rate, FrameRate::Fps120);
    assert_eq!(nav.app.echo_message.as_deref(), Some("Frame rate: 120 fps"));
}

#[test]
fn exact_intervals() {
    for (rate, nanos) in [
        (FrameRate::Fps30, 33_333_334),
        (FrameRate::Fps60, 16_666_667),
        (FrameRate::Fps120, 8_333_334),
    ] {
        assert_eq!(rate.interval(), Duration::from_nanos(nanos));
    }
}
