use super::{CommandPalette, Overlay};

#[test]
fn overlay_take_keeps_a_different_overlay_open() {
    let mut overlay = Overlay::CommandPalette(CommandPalette::new(
        &crate::tui::keymap::Keymap::document_defaults(),
        &crate::mode::ORG_MODE,
    ));
    assert!(overlay.is_menu());
    assert!(overlay.take_xref().is_none());
    assert!(overlay.take_file_picker().is_none());
    assert!(overlay.take_mark_picker().is_none());
    assert!(matches!(overlay, Overlay::CommandPalette(_)));
    assert!(overlay.take_command_palette().is_some());
    assert!(overlay.is_none());
    assert!(!overlay.is_menu());
}
