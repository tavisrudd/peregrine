use super::*;

struct Rows(bool);
impl StyledRows for Rows {
    fn visible_rows_styled(&mut self) -> bool {
        self.0
    }
}

#[test]
fn readiness_reads_geometry_after_styling_can_install_it() {
    struct Installing {
        pending: bool,
    }
    impl StyledRows for Installing {
        fn visible_rows_styled(&mut self) -> bool {
            self.pending = false;
            true
        }
        fn geometry_pending(&self) -> bool {
            self.pending
        }
    }
    let mut rows = Installing { pending: true };
    let mut since = Some(Instant::now());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert!(!hold_for_styling(&mut rows, &mut since, Instant::now()));
    });
    assert_eq!(allocations, 0);
    assert!(since.is_none());
}

#[test]
fn geometry_waits_past_the_styling_safety_bound() {
    struct Preparing;
    impl StyledRows for Preparing {
        fn geometry_pending(&self) -> bool {
            true
        }
        fn visible_rows_styled(&mut self) -> bool {
            false
        }
    }
    let now = Instant::now();
    let mut since = Some(now - STYLE_HOLD_LIMIT - Duration::from_secs(1));
    assert!(hold_for_styling(&mut Preparing, &mut since, now));
    assert!(since.is_none());
}

#[test]
fn a_frame_is_held_until_rows_are_styled_but_not_past_the_limit() {
    let now = Instant::now();
    let mut since = None;
    assert!(hold_for_styling(&mut Rows(false), &mut since, now));
    assert!(hold_for_styling(
        &mut Rows(false),
        &mut since,
        now + STYLE_HOLD_LIMIT / 2
    ));
    assert!(!hold_for_styling(
        &mut Rows(false),
        &mut since,
        now + STYLE_HOLD_LIMIT
    ));
    assert!(!hold_for_styling(&mut Rows(true), &mut since, now));
    assert_eq!(since, None);
}

#[test]
fn outline_notice_preserves_buffer_and_frame_effects() {
    use crate::tui::frame_state::{session, Fixture};
    let fixture = Fixture::new("outline-notice-policy");
    let mut runtime = session(&fixture, 100);
    let mut echo = None;
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert!(!outline_notice(None, OutlineNotice::Buffer(&mut echo)));
    });
    assert_eq!(allocations, 0);
    assert!(echo.is_none());
    assert!(outline_notice(
        Some(NO_OUTLINE.to_owned()),
        OutlineNotice::Buffer(&mut echo)
    ));
    assert_eq!(echo.unwrap().to_string(), NO_OUTLINE);
    assert!(runtime.frame.echo.pulse.is_none());
    assert!(outline_notice(
        Some(NO_OUTLINE.to_owned()),
        OutlineNotice::Frame(&mut runtime.frame.echo)
    ));
    assert_eq!(runtime.frame.echo.notice.as_ref().unwrap().0, NO_OUTLINE);
    assert!(runtime.frame.echo.notice.as_ref().unwrap().1.is_some());
    assert!(runtime.frame.echo.pulse.is_some());
}
