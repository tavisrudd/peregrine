use super::*;
#[test]
fn serial_query_order_preserves_stability_and_unicode_order() {
    let mut records = vec![(2, 0), (1, 1), (2, 2), (1, 3)];
    stable_order(
        &mut records,
        |left, right| Ok(left.0.cmp(&right.0)),
        &WorkerPermit::for_test(),
    )
    .unwrap();
    assert_eq!(records, [(1, 1), (1, 3), (2, 0), (2, 2)]);
    let prefix = "λ".repeat(32768);
    assert_eq!(
        checked_text_order(
            &format!("{prefix}a"),
            &format!("{prefix}β"),
            &WorkerPermit::for_test()
        )
        .unwrap(),
        Ordering::Less
    );
}
#[test]
fn serial_query_order_stops_after_worker_cancellation() {
    use crate::worker::WorkerJob;
    let (ready, entered) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let (finished, result) = std::sync::mpsc::channel();
    let job = WorkerJob::spawn("query ordering cancellation fixture", move |permit| {
        let mut records = (0..8192).rev().collect::<Vec<_>>();
        let mut comparisons = 0;
        let outcome = stable_order(
            &mut records,
            |left, right| {
                comparisons += 1;
                if comparisons == 1 {
                    ready.send(()).unwrap();
                    wait.recv().unwrap();
                }
                Ok(left.cmp(right))
            },
            permit,
        );
        finished.send((outcome, comparisons)).unwrap();
        Ok(())
    });
    entered.recv().unwrap();
    drop(job);
    release.send(()).unwrap();
    let (outcome, comparisons) = result.recv().unwrap();
    assert!(outcome.unwrap_err().contains("cancelled"));
    assert_eq!(comparisons, 1);
}
#[test]
fn files_globs_stay_below_a_directory_scope() {
    let parse = |options: &str| {
        Spec::parse(&format!("pere-query {options} :query \"(exists CARD_ID)\"")).map(|_| ())
    };
    parse(":scope \"..\" :files \"C*/index.org\"").unwrap();
    parse(":scope project :files \"**/index.org\"").unwrap();
    for glob in ["", "/C1/index.org", "../C1/index.org", "./index.org", "C*/"] {
        let error = parse(&format!(":scope project :files \"{glob}\"")).unwrap_err();
        assert!(error.contains("below the scope"), "{glob}: {error}");
    }
    let error = parse(":scope project :files \"[\"").unwrap_err();
    assert!(error.contains("invalid files glob"), "{error}");
    for scope in ["", ":scope file"] {
        let error = parse(&format!("{scope} :files \"*.org\"")).unwrap_err();
        assert!(error.contains("directory scope"), "{error}");
    }
}
