use super::Diagnostics;
#[test]
fn immutable_diagnostics_report_once_without_warm_allocations() {
    let messages: Diagnostics = vec!["Problem\u{1b} in prepared input".into()].into();
    let peer = messages.clone();
    assert!(!messages[0].contains('\u{1b}'));
    assert_eq!(peer.claim().unwrap().len(), 1);
    assert_eq!(
        messages
            .0
            .as_ref()
            .unwrap()
            .report_attempts
            .load(super::Ordering::Relaxed),
        1
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(messages.claim().is_none());
            assert!(Diagnostics::default().claim().is_none());
            assert_eq!(messages.len(), 1);
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        messages
            .0
            .as_ref()
            .unwrap()
            .report_attempts
            .load(super::Ordering::Relaxed),
        1,
        "settled section and peer claims must not enter the atomic exchange"
    );
}

#[test]
fn racing_diagnostic_claims_keep_one_canonical_winner() {
    let messages: Diagnostics = vec!["Shared preparation warning".into()].into();
    let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
    let jobs: Vec<_> = (0..2)
        .map(|_| {
            let messages = messages.clone();
            let gate = gate.clone();
            crate::worker::WorkerJob::spawn("Diagnostic claim test", move |_| {
                gate.wait();
                Ok(messages.claim().is_some())
            })
        })
        .collect();
    assert_eq!(
        jobs.into_iter()
            .filter(|job| job.wait_result().unwrap())
            .count(),
        1
    );
    assert!(messages.claim().is_none());
}
