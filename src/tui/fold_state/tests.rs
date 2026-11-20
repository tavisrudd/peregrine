use super::*;

#[test]
fn fold_undo_capture_shares_an_immutable_snapshot_without_allocating() {
    let before = (0..100_000).collect::<Folds>();
    let mut undo = FoldUndo::default();
    undo.record(&before, &Folds::new(), 0);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            let snapshot = undo.clone();
            assert!(undo.same_snapshot(&snapshot));
        }
    });
    assert_eq!(allocations, 0);
    let mut snapshot = undo.clone();
    undo.record(&Folds::from([100_001]), &Folds::new(), 0);
    assert!(!undo.same_snapshot(&snapshot));
    let mut restored = Folds::new();
    snapshot.undo(&mut restored, 0);
    assert_eq!(restored, before);
}

#[test]
fn mapped_fold_undo_keeps_conditional_values_and_drops_colliding_keys() {
    let before = (0..4).collect::<Folds>();
    let after = Folds::new();
    let mut undo = FoldUndo::default();
    undo.record(&before, &after, 0);
    let permit = crate::worker::WorkerPermit::for_test();
    let mut mapped = undo
        .mapped(
            |key| {
                Ok(match key {
                    0 => Some(10),
                    1 | 2 => Some(20),
                    _ => None,
                })
            },
            &permit,
        )
        .unwrap();
    let mut current = Folds::from([99]);
    mapped.undo(&mut current, 0);
    assert_eq!(current, Folds::from([10, 99]));
    let mut undo = undo
        .mapped(|key| Ok((key == 0).then_some(10)), &permit)
        .unwrap();
    let mut conflicting = Folds::from([10, 99]);
    undo.undo(&mut conflicting, 0);
    assert_eq!(conflicting, Folds::from([10, 99]));
}

#[test]
fn fallible_fold_visitors_stop_at_the_first_error() {
    fn stopped(snapshot: &Folds) {
        let mut visited = 0;
        let result = snapshot.try_visit(|_, _| {
            visited += 1;
            if visited == 3 {
                Err("cancelled")
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err("cancelled"));
        assert_eq!(visited, 3);
        assert_eq!(snapshot.iter().count(), 1024);
    }
    let mut folds = Folds::default();
    for key in 0..1024 {
        folds.set(key, Some(Fold::Subtree));
    }
    stopped(&folds);
}
