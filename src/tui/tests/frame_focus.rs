//! Focus, prefix cancellation and minor-mode precedence.

use super::super::*;
use window::{Frame, FrameId, MouseTarget, WindowId};

#[test]
fn focus_change_cancels_prefix_and_both_which_key_states() {
    let mut frame = Frame::new(FrameId(3), WindowId::at(7));
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
    for visible in [false, true] {
        assert_eq!(
            keymap.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            KeyResolution::Prefix
        );
        let mut due = Some(Instant::now());
        let mut shown = visible;
        // Clicks in the same window or a frame panel retain the prefix.
        for target in [
            MouseTarget::Window(frame.selected()),
            MouseTarget::Frame(FrameId(3)),
        ] {
            assert!(!select_input_window(
                &mut frame,
                target,
                &mut keymap,
                &mut due,
                &mut shown,
            ));
            assert!(keymap.which_key_choices().is_some());
            assert!(due.is_some());
            assert_eq!(shown, visible);
        }
        let next = frame.split_selected(window::Axis::Columns).unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert!(select_input_window(
                &mut frame,
                MouseTarget::Window(next),
                &mut keymap,
                &mut due,
                &mut shown,
            ));
        });
        assert_eq!(allocations, 0);
        assert_eq!(frame.selected(), next);
        assert_eq!(frame.focused(|id| id), next);
        // Identical maps in the new window must not revive the prefix.
        keymap.set_modes(&crate::mode::ORG_MODE, &[], &[]);
        assert!(keymap.which_key_choices().is_none());
        assert!(due.is_none());
        assert!(!shown);
        assert_eq!(
            keymap.feed(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            KeyResolution::Command(ViewCommand::PageDown)
        );
    }
}

#[test]
fn minor_modes_follow_focused_window_and_overlay_precedes_them() {
    let mut frame = Frame::new(FrameId(0), WindowId::FIRST);
    let second = frame.split_selected(window::Axis::Columns).unwrap();
    let modes = |id: WindowId| [Some(KeyMode::Tree), Some(KeyMode::Isearch)][id.slot()];
    assert_eq!(
        active_minor_modes(&frame, &Overlay::None, modes).as_ref(),
        [KeyMode::Tree]
    );
    assert!(frame.focus(window::FocusTarget::Window(second)));
    assert!(!frame.focus(window::FocusTarget::Window(WindowId::at(5))));
    assert_eq!(
        active_minor_modes(&frame, &Overlay::None, modes).as_ref(),
        [KeyMode::Minibuffer, KeyMode::Isearch]
    );
    let overlay = Overlay::Confirm(Confirmation::new(
        ConfirmAction::OpenUrl("https://example.com".into()),
        Instant::now(),
    ));
    assert_eq!(
        active_minor_modes(&frame, &overlay, |_| panic!("overlay owns input")).as_ref(),
        [KeyMode::Confirm]
    );
    assert!(frame.focus(window::FocusTarget::Window(WindowId::FIRST)));
    assert_eq!(
        active_minor_modes(&frame, &Overlay::None, modes).as_ref(),
        [KeyMode::Tree]
    );
}
