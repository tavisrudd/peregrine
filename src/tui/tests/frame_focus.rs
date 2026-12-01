//! Focus, prefix cancellation and minor-mode precedence.

use super::super::*;
use crate::tui::input_orchestration::{ActiveFor, active_minor_modes};
use window::{Frame, FrameId, MouseTarget, WindowId};

#[test]
fn focus_change_cancels_prefix_and_both_which_key_states() {
    let mut frame = Frame::new(FrameId(3), WindowId::at(7));
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(&crate::document::mode::ORG_MODE, &[]);
    for visible in [false, true] {
        assert_eq!(
            keymap.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            KeyResolution::Prefix
        );
        let mut due = Some(frame_state::InputDeadline::Prefix(Instant::now()));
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
        // Identical maps in the new window must not revive the prefix.
        keymap.set_modes(&crate::document::mode::ORG_MODE, &[]);
        assert!(keymap.which_key_choices().is_none());
        assert!(due.is_none());
        assert!(!shown);
        assert_eq!(
            keymap.feed(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)),
            KeyResolution::Command(ViewCommand::PageDown)
        );
    }
}

/// The one rule for a window's minor modes: an overlay takes keys alone,
/// the tree and buffer-local maps take keys only when no input owner does,
/// and `M-x` lists every active mode's commands.
#[test]
fn one_rule_orders_input_owners_tree_and_buffer_local_modes() {
    let tree = MinorModeFacts {
        tree_focused: true,
        buffer: crate::tui::survey::tests::survey_on(),
        ..Default::default()
    };
    assert_eq!(
        active_minor_modes(&tree, ActiveFor::Keys).as_ref(),
        [KeyMode::Tree]
    );
    assert_eq!(
        active_minor_modes(&tree, ActiveFor::Commands).as_ref(),
        [KeyMode::Tree, crate::tui::survey::tests::survey_mode()]
    );
    let search = MinorModeFacts {
        window: Some(KeyMode::Isearch),
        ..tree
    };
    assert_eq!(
        active_minor_modes(&search, ActiveFor::Keys).as_ref(),
        [KeyMode::Minibuffer, KeyMode::Isearch]
    );
    let confirm = MinorModeFacts {
        overlay: Some(KeyMode::Confirm),
        ..search
    };
    assert_eq!(
        active_minor_modes(&confirm, ActiveFor::Keys).as_ref(),
        [KeyMode::Confirm]
    );
    // A confirmation hosts no entries, so `M-x` lists the window's modes.
    assert_eq!(
        active_minor_modes(&confirm, ActiveFor::Commands).as_ref(),
        [
            KeyMode::Minibuffer,
            KeyMode::Isearch,
            KeyMode::Tree,
            crate::tui::survey::tests::survey_mode()
        ]
    );
    let picking = MinorModeFacts {
        window: Some(KeyMode::EntrySearch),
        picker: true,
        ..Default::default()
    };
    assert_eq!(
        active_minor_modes(&picking, ActiveFor::Keys).as_ref(),
        [KeyMode::Minibuffer, KeyMode::EntrySearch, KeyMode::Picker]
    );
    let hosted = MinorModeFacts {
        overlay: Some(KeyMode::Zoxide),
        overlay_hosts: true,
        ..picking
    };
    assert_eq!(
        active_minor_modes(&hosted, ActiveFor::Commands).as_ref(),
        [
            KeyMode::Minibuffer,
            KeyMode::Zoxide,
            KeyMode::EntrySearch,
            KeyMode::Picker
        ]
    );
}
