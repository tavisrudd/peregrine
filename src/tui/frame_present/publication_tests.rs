use super::*;

#[test]
fn cursor_publication_has_no_payload_or_allocation() {
    assert_eq!(std::mem::size_of::<CursorPublication>(), 0);
    assert_eq!(std::mem::size_of::<CursorPublicationState>(), 1);
    assert_eq!(
        std::mem::size_of::<Draft<Composing>>(),
        std::mem::size_of::<Draft<Ready>>()
    );
    let mut state = CursorPublicationState::default();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        state.fresh_input(CursorPublication::controller());
        state.activate();
        let CursorPublicationState::Admitted(_permit) = std::mem::take(&mut state) else {
            panic!("fresh admission owns a permit");
        };
        state = CursorPublicationState::Published;
        state.independent();
    });
    assert_eq!(allocations, 0);
}

#[test]
fn borrowed_draft_transports_only_storage_and_publication_authority() {
    assert!(
        std::mem::size_of::<Draft<Ready, &mut FrameScratch>>() <= 2 * std::mem::size_of::<usize>()
    );
}

#[test]
fn synthetic_resolution_cannot_issue_cursor_authority() {
    let mut state = CursorPublicationState::default();
    state.activate();
    assert!(matches!(state, CursorPublicationState::None));
    state = CursorPublicationState::Published;
    state.activate();
    assert!(matches!(state, CursorPublicationState::Published));
    state.independent();
    state.activate();
    assert!(matches!(state, CursorPublicationState::None));
}

#[test]
fn independent_work_preserves_an_unpublished_cursor_admission() {
    let mut state = CursorPublicationState::default();
    state.fresh_input(CursorPublication::controller());
    state.activate();
    state.independent();
    assert!(matches!(state, CursorPublicationState::Admitted(_)));
    state = CursorPublicationState::Published;
    state.independent();
    assert!(matches!(state, CursorPublicationState::None));
}
