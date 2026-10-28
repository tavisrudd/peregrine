use super::*;

#[test]
fn startup_intent_is_bounded_utf8_and_allocation_free() {
    let target = InitialTarget::Jump(JumpTarget::Heading("界".repeat(100)));
    let request = Request::new(Some(&target), true);
    assert_eq!(request.target.original_len, 300);
    assert_eq!(
        std::str::from_utf8(&request.target.value[..63])
            .unwrap()
            .chars()
            .count(),
        21
    );
    assert_eq!(request.target.value[63], 0);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::hint::black_box(Request::new(Some(&target), false));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn startup_intent_survives_semantic_retention_and_keeps_exact_numeric_locations() {
    let target = InitialTarget::Source {
        line: usize::MAX,
        column: usize::MAX,
    };
    let request = Request::new(Some(&target), false);
    assert_eq!(request.target.line(), Some(usize::MAX as u64));
    assert_eq!(request.target.column(), Some(usize::MAX as u64));
    let mut context = super::super::interaction_event_context::EventContext::default();
    let mut records = std::collections::VecDeque::with_capacity(4);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        context.observe(Record::StartupRequest {
            id: request.context.event_id,
            target: request.target,
        });
        context.append_records(request.context.event_id, &mut records);
    });
    assert_eq!(allocations, 0);
    assert!(
        matches!(records.front(), Some(Record::StartupRequest { id, target })
        if *id == request.context.event_id && target.line() == Some(usize::MAX as u64)
            && target.column() == Some(usize::MAX as u64))
    );
}
