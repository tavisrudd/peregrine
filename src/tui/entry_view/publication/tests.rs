use super::*;
#[test]
fn deferred_producers_restore_exact_request_cause_without_allocating() {
    use event_trace::{CommandIdentity, EventId};
    let cause = Context::root(EventId(100));
    let identity = CommandIdentity {
        namespace: &["core"],
        mode: None,
        name: "directory-mode",
    };
    let mut evidence = {
        let _context = event_trace::context_guard(cause);
        let _command = event_trace::command_guard(Some(identity));
        Evidence::new(Some(cause))
    };
    let unrelated = Context::root(EventId(200));
    let _context = event_trace::context_guard(unrelated);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        evidence.request(Some(cause), Reason::Discovery);
        let _scope = evidence.enter_request();
        assert_eq!(event_trace::current(), Some(cause));
        assert_eq!(event_trace::current_command(), Some(identity));
    });
    assert_eq!(allocations, 0);
    assert_eq!(event_trace::current(), Some(unrelated));
    {
        let _same_context = event_trace::context_guard(cause);
        let _no_command = event_trace::command_guard(None);
        evidence.request(Some(cause), Reason::Discovery);
        let _scope = evidence.enter_request();
        assert_eq!(event_trace::current_command(), Some(identity));
    }
    evidence.request(Some(Context::root(EventId(300))), Reason::Projection);
    let _scope = evidence.enter_request();
    assert_eq!(event_trace::current_command(), None);
}

#[test]
fn only_successful_visible_generations_publish_and_replacement_restarts() {
    let mut evidence = Evidence::new(None);
    let mut labels = Vec::new();
    evidence.stage(1, true, false);
    evidence.commit_with(Some(1), false, |_, stage, _, _| labels.push(stage));
    assert!(labels.is_empty(), "opening feedback has no accepted rows");
    evidence.accept_rows(7);
    evidence.stage(1, true, false);
    evidence.commit_with(None, false, |_, stage, _, _| labels.push(stage));
    assert!(labels.is_empty());
    evidence.commit_with(Some(2), false, |_, stage, _, _| labels.push(stage));
    assert!(
        labels.is_empty(),
        "a failed stage cannot publish on a later covered frame"
    );
    evidence.stage(1, true, false);
    evidence.commit_with(Some(2), false, |_, stage, _, _| labels.push(stage));
    assert_eq!(labels, [PublicationStage::InitialContent]);
    evidence.stage(1, true, false);
    evidence.commit_with(Some(3), false, |_, stage, _, _| labels.push(stage));
    assert_eq!(labels.len(), 1);
    evidence.request(None, Reason::Discovery);
    evidence.accept_rows(8);
    evidence.stage(1, true, false);
    evidence.commit_with(Some(4), false, |work, stage, _, _| {
        assert_eq!(work.reason, Reason::Discovery);
        labels.push(stage)
    });
    assert_eq!(labels[1], PublicationStage::UpdatedContent);
    let mut replacement = Evidence::new(None);
    replacement.accept_rows(0);
    replacement.stage(1, true, false);
    replacement.commit_with(Some(5), false, |_, stage, _, _| labels.push(stage));
    assert_eq!(labels[2], PublicationStage::InitialContent);
}
#[test]
fn preview_waits_for_matching_painted_candidate_and_warm_commits_allocate_nothing() {
    let mut evidence = Evidence::new(None);
    evidence.select_preview(None);
    evidence.stage(1, true, true);
    evidence.commit_with(Some(1), false, |_, _, _, _| panic!("old preview"));
    evidence.stage(1, true, true);
    let mut count = 0;
    evidence.commit_with(Some(2), true, |_, stage, _, _| {
        assert_eq!(stage, PublicationStage::Preview);
        count += 1;
    });
    assert_eq!(count, 1);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for serial in 3..35 {
            evidence.stage(1, true, true);
            evidence.commit(Some(serial), true, Instant::now());
        }
    });
    assert_eq!(allocations, 0);
}
