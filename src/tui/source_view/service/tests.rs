use super::*;
use pere_core::mode::MajorMode;
use pere_lang::modes::JSON_MODE;

fn submit(work: &mut OutlineWork, mode: &'static MajorMode, source: &[u8]) {
    let source = source.to_vec();
    let send = work.start.as_ref().unwrap().clone();
    work.published = false;
    work.job = Some(WorkerJob::spawn(
        "Source outline outcome fixture",
        move |permit| {
            let symbols = source_outline::parse(mode, &source)?;
            permit.check()?;
            let ready = prepare_outline(symbols, crate::resource::line_starts(&source).len(), mode);
            send.publish(ready)
                .map_err(|_| "Outline outcome receiver closed".to_owned())?;
            Ok(())
        },
    ));
    work.job.as_mut().unwrap().wait_ready();
}
fn published() -> (OutlineWork, Arc<PreparedOutline>) {
    let (send, receive) = crate::worker::ui_channel(0);
    let mut work = OutlineWork::new(receive, Some(send));
    submit(&mut work, &JSON_MODE, b"{\"preserved\":{}}");
    let ready = work.outcome().unwrap().unwrap();
    assert_eq!(ready.symbols.iter().filter(|s| !s.preamble).count(), 1);
    (work, ready)
}
#[test]
fn failed_builtin_job_retains_complete_outline_but_empty_success_replaces_it() {
    let (mut work, previous) = published();
    WorkerJob::<()>::fail_next_start_for_test();
    submit(&mut work, &JSON_MODE, b"{}");
    assert!(work.outcome().unwrap().is_err());
    assert!(Arc::ptr_eq(work.ready.as_ref().unwrap(), &previous));
    submit(&mut work, &JSON_MODE, b"{}");
    let empty = work.outcome().unwrap().unwrap();
    assert!(!Arc::ptr_eq(&empty, &previous));
    assert!(empty.symbols.iter().all(|s| s.preamble));
    assert!(work.failure.is_none());
}
#[cfg(feature = "ext")]
#[test]
#[ignore = "requires the source-built outline component"]
fn trapping_guest_through_shared_dispatch_and_worker_retains_previous_publication() {
    let (mode, guest) = crate::ext::outline::tests::guest_mode(&JSON_MODE);
    let (mut work, previous) = published();
    submit(&mut work, mode, b"__pere_trap_outline__");
    let error = work.outcome().unwrap().err().unwrap();
    assert!(error.contains("outline-fixture"), "{error}");
    assert!(error.contains("outline"), "{error}");
    assert!(
        error.contains("unreachable") || error.contains("trap"),
        "{error}"
    );
    assert_eq!(guest.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(work.ready.as_ref().unwrap(), &previous));
    submit(&mut work, mode, b"{}");
    let empty = work.outcome().unwrap().unwrap();
    assert!(!Arc::ptr_eq(&empty, &previous));
    assert!(empty.symbols.iter().all(|s| s.preamble));
}

#[cfg(feature = "ext")]
#[test]
#[ignore = "requires the source-built outline component"]
fn qualification_reservation_refusal_retains_previous_publication() {
    use pere_syntax::outline::qualification::{Reservation, reserve};
    // Capacity overflow deterministically exercises real try_reserve refusal,
    // without exhausting the process allocator or introducing global fail state.
    let refusals: [Reservation; 2] = [
        |_, slots| reserve(usize::MAX, slots),
        |bytes, _| reserve(bytes, usize::MAX),
    ];
    for refusal in refusals {
        let (mode, guest) =
            crate::ext::outline::tests::guest_mode_with_reservation(&JSON_MODE, refusal);
        let (mut work, previous) = published();
        submit(&mut work, mode, b"{\"new\":{}}");
        let error = work.outcome().unwrap().err().unwrap();
        assert!(error.contains("Outline allocation refused"), "{error}");
        assert_eq!(guest.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            !work.published,
            "refusal must not publish even an empty outline"
        );
        assert!(Arc::ptr_eq(work.ready.as_ref().unwrap(), &previous));
    }
}
