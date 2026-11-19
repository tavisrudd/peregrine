use super::*;

/// The collector waits on the plan before it aggregates, so resolution work
/// that never runs, or unwinds, must still settle it.
#[test]
fn resolution_dropped_unrun_settles_the_plan() {
    let plan = Plan::default();
    drop(Resolve {
        plan: plan.clone(),
        placement: None,
    });
    assert!(plan.wait().is_none());
}

#[test]
fn a_panicking_resolution_settles_the_plan() {
    let plan = Plan::default();
    let job = Resolve {
        plan: plan.clone(),
        placement: None,
    };
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _job = job;
        panic!("placement failed");
    }));
    assert!(unwound.is_err());
    assert!(plan.wait().is_none());
}

#[test]
fn published_reports_are_taken_in_order() {
    publish(Report::Applied("UI CPU affinity applied: 0-3".to_owned()));
    publish(Report::Warning("Collector CPU affinity: denied".to_owned()));
    let taken: Vec<_> = take_reports()
        .into_iter()
        .map(|report| match report {
            Report::Applied(text) => ("applied", text),
            Report::Warning(text) => ("warning", text),
        })
        .collect();
    assert!(
        taken.ends_with(&[
            ("applied", "UI CPU affinity applied: 0-3".to_owned()),
            ("warning", "Collector CPU affinity: denied".to_owned()),
        ]),
        "{taken:?}"
    );
}
