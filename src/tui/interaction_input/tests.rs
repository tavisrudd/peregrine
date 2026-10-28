use super::*;
#[test]
fn observed_queue_preserves_one_publication_but_replay_cannot_mint() {
    let mut queue = std::collections::VecDeque::with_capacity(1);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        queue.push_back(InputEvent::observed(
            Event::Resize(54, 24),
            Kind::Resize,
            Instant::now(),
        ));
        let mut queued = queue.pop_front().unwrap();
        assert!(queued.take_cursor_publication().is_some());
        assert!(queued.take_cursor_publication().is_none());
        let (event, stamp) = queued.into_parts();
        let mut replay = InputEvent::with_stamp(event, stamp);
        assert!(replay.take_cursor_publication().is_none());
        let mut synthetic = InputEvent::synthetic(Event::Resize(54, 24));
        assert!(synthetic.take_cursor_publication().is_none());
    });
    assert_eq!(allocations, 0);
}

#[test]
fn payload_replacement_moves_the_original_stamp_without_minting_a_sample() {
    let started = Instant::now();
    let original = InputEvent::with_stamp(
        Event::Resize(100, 30),
        Some(Stamp {
            id: 7,
            kind: Kind::Resize,
            started,
        }),
    );
    let (_, stamp) = original.into_parts();
    let resized = InputEvent::with_stamp(Event::Resize(54, 24), stamp);
    assert_eq!(
        resized.stamp.unwrap(),
        Stamp {
            id: 7,
            kind: Kind::Resize,
            started
        }
    );
    assert!(InputEvent::synthetic(Event::Resize(54, 24)).stamp.is_none());
}
