//! The entry command hands following and return to the shared opening slot.
use super::super::entry_window;
use super::*;
use crate::mode::DIRECTORY_MODE;
use crate::tui::entry_view::Opening;
use std::os::unix::fs::symlink;

fn finish(runtime: &mut SessionRuntime, pending: &mut Option<Opening>) {
    pending
        .as_mut()
        .expect("a pending opening")
        .wait_ready_for_test();
    assert!(Opening::poll_or_cancel(
        pending,
        &mut runtime.navigation,
        false
    ));
}

#[test]
fn directory_follow_command_opens_and_history_returns_through_the_frame_slot() {
    for width in [100, 54] {
        let fixture = Fixture::new("follow-command");
        fs::create_dir(fixture.path("docs")).unwrap();
        fs::write(fixture.path("docs/guide.org"), "* Guide\n").unwrap();
        symlink("docs", fixture.path("doclink")).unwrap();
        let mut runtime = session(&fixture, width);
        let mut pending = Opening::start_project_at(
            &mut runtime.navigation,
            &DIRECTORY_MODE,
            Some(fixture.path("doclink")),
            runtime.frame.display.requested,
        );
        finish(&mut runtime, &mut pending);
        assert_eq!(
            runtime.navigation.app.entries.as_ref().unwrap().root(),
            fixture.path("doclink")
        );
        assert!(matches!(
            entry_window(
                Command::EntryFollowLink,
                named(),
                &mut runtime,
                &mut pending
            ),
            Some(Turn::Redraw)
        ));
        finish(&mut runtime, &mut pending);
        assert_eq!(
            runtime.navigation.app.entries.as_ref().unwrap().root(),
            fixture.path("docs")
        );
        assert!(matches!(
            entry_window(
                Command::EntryHistoryBack,
                named(),
                &mut runtime,
                &mut pending
            ),
            Some(Turn::Redraw)
        ));
        finish(&mut runtime, &mut pending);
        assert_eq!(
            runtime.navigation.app.entries.as_ref().unwrap().root(),
            fixture.path("doclink")
        );
    }
}
