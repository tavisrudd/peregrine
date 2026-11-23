use super::{CommandPalette, Overlay};

#[test]
fn overlay_take_keeps_a_different_overlay_open() {
    let mut overlay = Overlay::CommandPalette(CommandPalette::new(
        &crate::tui::keymap::Keymap::document_defaults(crate::test_fixtures::catalog()),
        &crate::document::mode::ORG_MODE,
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

#[test]
fn background_work_alone_does_not_take_input() {
    use super::{BackgroundWork, Completion, FilePicker, Navigation, ScreenSize};
    use std::time::Duration;

    struct WorkOnly;
    impl BackgroundWork for WorkOnly {
        fn applicable(&self, _: &Navigation) -> bool {
            true
        }
        fn capture_origin(&mut self, _: &Navigation) {}
        fn pending_work(&self) -> bool {
            true
        }
        fn wait_interval(&self) -> Option<Duration> {
            Some(Duration::ZERO)
        }
        fn fit(&mut self, _: ScreenSize, _: Duration) {}
        fn poll(&mut self) -> bool {
            false
        }
        fn take_completion(&mut self) -> Option<(Completion, Option<Box<FilePicker>>, bool)> {
            None
        }
    }
    let mut work = WorkOnly;
    assert!(work.pending_work());
    assert!(work.entry_host().is_none());
    assert!(work.pending_work());
}
