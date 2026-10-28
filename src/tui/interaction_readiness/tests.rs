use super::*;
use crate::tui::{file_picker::FilePicker, preview, App};

#[test]
fn picker_host_finishes_before_gated_preview_but_acceptance_still_waits() {
    let path = std::path::Path::new("picker-host.org");
    let key = (path.to_owned(), None);
    let mut nav = crate::tui::navigation::Navigation::new(
        App::new("* Origin\n", path, 100, 30),
        None,
        false,
        path.to_owned(),
    );
    let mut picker = FilePicker::marked_buffers(path, &[], key);
    let (target, gate) = preview::gated_target_for_test("overlay-gated");
    picker.preview.select(target, &mut nav);
    let mut overlay = Overlay::FilePicker(Box::new(picker));
    let Overlay::FilePicker(picker) = &mut overlay else {
        unreachable!()
    };
    assert!(picker.waiting(), "polling remains armed");
    assert!(
        !overlay_pending(&overlay),
        "host publication excludes preview work"
    );
    assert!(!overlay_task_pending(&overlay));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..64 {
            assert!(!overlay_pending(&overlay));
            assert!(!overlay_task_pending(&overlay));
        }
    });
    assert_eq!(allocations, 0);
    let Overlay::FilePicker(picker) = &mut overlay else {
        unreachable!()
    };
    picker.preview.pending_accept = true;
    assert!(
        overlay_pending(&overlay),
        "Enter waits for its selected result"
    );
    gate.store(true, std::sync::atomic::Ordering::Release);
}
