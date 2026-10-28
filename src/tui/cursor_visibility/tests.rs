use super::*;
use crate::document::Affinity;

fn hit(byte: usize) -> Hit {
    Hit {
        byte,
        affinity: Affinity::Before,
    }
}

fn point(byte: usize, column: usize) -> ProjectedPoint {
    ProjectedPoint {
        hit: hit(byte),
        cell: Some(CellTarget {
            hit: hit(byte),
            column,
            row: 2,
        }),
    }
}

#[test]
fn hide_reveal_restores_exact_content_anchor_without_a_mark() {
    let mut state = VisibilityState::<u64>::default();
    let original = Hit {
        byte: 37,
        affinity: Affinity::After,
    };
    let proxy = point(12, 3);
    let hidden = state.reconcile(&1, original, Projection::Hidden { proxy });
    assert_eq!(hidden.point, proxy);
    assert_eq!(hidden.action, Action::Proxy);
    assert_eq!(state.anchor_for(&1, proxy.hit), original);
    let revealed = state.reconcile(&1, proxy.hit, Projection::Visible { cell: None });
    assert_eq!(revealed.point.hit, original);
    assert_eq!(revealed.action, Action::Restore);
    assert!(state.parked.is_none());
    assert_eq!(state.epoch, 0);
    // Temporary state is entirely consumed. There is no mark-ring effect
    // or saved navigation entry to undo after the visibility round trip.
}

#[test]
fn content_anchor_is_unchanged_by_reconciliation_and_retires_nothing() {
    let mut state = VisibilityState::<u64>::default();
    let proxy = point(12, 3);
    state.reconcile(&1, hit(37), Projection::Hidden { proxy });
    state.capture_before_projection(proxy.hit);
    // Before the frame reconciles, both the proxy and the restored point
    // name the same content anchor; another owner's query names its own.
    assert_eq!(state.content_anchor(&1, proxy.hit), hit(37));
    assert_eq!(state.content_anchor(&2, proxy.hit), proxy.hit);
    assert!(state.captured.is_some() && state.parked.is_some());
    let revealed = state.reconcile(&1, proxy.hit, Projection::Visible { cell: None });
    assert_eq!(revealed.action, Action::Restore);
    assert_eq!(state.content_anchor(&1, revealed.point.hit), hit(37));
    // Movement leaves nothing to restore.
    state.reconcile(&1, hit(37), Projection::Hidden { proxy });
    state.explicit_motion();
    assert_eq!(state.content_anchor(&1, proxy.hit), proxy.hit);
}

#[test]
fn explicit_motion_cancels_restoration_even_when_source_byte_is_unchanged() {
    for moved in [point(12, 4), point(15, 5)] {
        let mut state = VisibilityState::<u64>::default();
        let proxy = point(12, 3);
        state.reconcile(&1, hit(37), Projection::Hidden { proxy });
        state.explicit_motion();
        assert_eq!(state.anchor_for(&1, moved.hit), moved.hit);
        let revealed = state.reconcile(&1, moved.hit, Projection::Visible { cell: moved.cell });
        assert_eq!(revealed.point, moved);
        assert_eq!(revealed.action, Action::Keep);
    }
}

#[test]
fn repeated_hides_and_unavailable_projection_preserve_original() {
    let mut state = VisibilityState::<u64>::default();
    let first = point(12, 3);
    let second = point(8, 1);
    state.reconcile(&1, hit(37), Projection::Hidden { proxy: first });
    state.reconcile(&1, first.hit, Projection::Unavailable);
    assert_eq!(state.anchor_for(&1, first.hit), hit(37));
    state.reconcile(&1, first.hit, Projection::Hidden { proxy: second });
    assert_eq!(state.anchor_for(&1, second.hit), hit(37));
    let restored = state.reconcile(&1, second.hit, Projection::Visible { cell: None });
    assert_eq!(restored.point.hit, hit(37));
    assert_eq!(restored.action, Action::Restore);
}

#[test]
fn changed_snapshot_or_owner_retires_parked_anchor() {
    let mut state = VisibilityState::<u64>::default();
    let proxy = point(12, 3);
    state.reconcile(&1, hit(37), Projection::Hidden { proxy });
    state.reconcile(&2, proxy.hit, Projection::Unavailable);
    assert!(state.parked.is_none());
    assert_eq!(state.anchor_for(&2, proxy.hit), proxy.hit);
    let visible = state.reconcile(&2, proxy.hit, Projection::Visible { cell: None });
    assert_eq!(visible.point.hit, proxy.hit);
    assert_eq!(visible.action, Action::Keep);
}

#[test]
fn external_point_installation_does_not_restore_an_unrelated_anchor() {
    let mut state = VisibilityState::<u64>::default();
    state.reconcile(
        &1,
        hit(37),
        Projection::Hidden {
            proxy: point(12, 3),
        },
    );
    assert_eq!(state.anchor_for(&1, hit(80)), hit(80));
    assert!(state.parked.is_none());
}

#[test]
fn captured_anchor_survives_a_projection_adapters_fallback() {
    let mut state = VisibilityState::<u64>::default();
    state.reconcile(&1, hit(37), Projection::Visible { cell: None });
    state.capture_before_projection(hit(37));
    assert_eq!(state.anchor_for(&1, hit(12)), hit(37));
    let proxy = point(8, 1);
    state.reconcile(&1, hit(12), Projection::Hidden { proxy });
    assert!(state.captured.is_none());
    assert_eq!(state.anchor_for(&1, proxy.hit), hit(37));
    let restored = state.reconcile(&1, proxy.hit, Projection::Visible { cell: None });
    assert_eq!(restored.point.hit, hit(37));
    assert_eq!(restored.action, Action::Restore);
}

#[test]
fn resize_and_staged_clone_retain_captured_content() {
    let mut state = VisibilityState::<u64>::default();
    let original = Hit {
        byte: 37,
        affinity: Affinity::After,
    };
    state.reconcile(&1, original, Projection::Visible { cell: None });
    state.capture_before_projection(original);
    let mut staged = state.clone();
    staged.reconcile(&1, hit(12), Projection::Unavailable);
    staged.capture_before_projection(hit(12));
    assert_eq!(staged.anchor_for(&1, hit(12)), original);
    let restored = staged.reconcile(&1, hit(12), Projection::Visible { cell: None });
    assert_eq!(restored.point.hit, original);
    assert_eq!(restored.action, Action::Restore);
    assert!(staged.captured.is_none());
    assert_eq!(staged.epoch, 0);
}

#[test]
fn snapshot_change_or_explicit_motion_cancels_a_capture() {
    for change_owner in [false, true] {
        let mut state = VisibilityState::<u64>::default();
        state.reconcile(&1, hit(37), Projection::Visible { cell: None });
        state.capture_before_projection(hit(37));
        let owner = if change_owner {
            2
        } else {
            state.explicit_motion();
            1
        };
        state.reconcile(&owner, hit(12), Projection::Unavailable);
        assert!(state.captured.is_none());
        assert_eq!(state.anchor_for(&owner, hit(12)), hit(12));
    }
}

#[test]
fn nested_capture_retains_parked_original_instead_of_proxy() {
    let mut state = VisibilityState::<u64>::default();
    let proxy = point(12, 3);
    state.reconcile(&1, hit(37), Projection::Hidden { proxy });
    state.capture_before_projection(proxy.hit);
    state.capture_before_projection(hit(8));
    assert_eq!(state.anchor_for(&1, hit(8)), hit(37));
    let restored = state.reconcile(&1, hit(8), Projection::Visible { cell: None });
    assert_eq!(restored.point.hit, hit(37));
    assert!(state.parked.is_none());
    assert!(state.captured.is_none());
}
