//! Window-local restoration across temporary content visibility changes.
//!
//! A parked point is temporary cursor state, never a mark. This reducer has
//! no mark-ring interface and neither hiding nor restoration creates a mark.
//! Producers answer visibility for one indexed source anchor; the reducer
//! never scans source text or searches a document's rendered rows.

use super::cell_map::{CellTarget, Hit, Snapshot, Witness};
use super::{buffer_store::BufferId, window::WindowRef};

/// Visibility and geometry can change while the underlying identity survives.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct CursorOwner {
    window: WindowRef,
    buffer: BufferId,
    snapshot: Snapshot,
}

impl From<&Witness> for CursorOwner {
    fn from(witness: &Witness) -> Self {
        Self {
            window: witness.window,
            buffer: witness.buffer,
            snapshot: witness.snapshot.clone(),
        }
    }
}

/// A producer may identify the visible source boundary before painting its cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProjectedPoint {
    pub hit: Hit,
    pub cell: Option<CellTarget>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Projection {
    /// The requested anchor itself is visible in the new projection.
    Visible { cell: Option<CellTarget> },
    /// A producer-proved visible boundary around the hidden source range.
    Hidden { proxy: ProjectedPoint },
    /// The producer has not yet supplied an applicable projection.
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Keep,
    Proxy,
    Restore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Selection {
    pub point: ProjectedPoint,
    pub action: Action,
}

#[derive(Clone)]
struct Parked<I> {
    owner: I,
    original: Hit,
    proxy: ProjectedPoint,
    epoch: u64,
}

#[derive(Clone)]
struct Captured<I> {
    owner: I,
    original: Hit,
}

/// The generic owner lets the reducer be tested independently of a document.
/// Production owners retain the actual window, buffer and immutable snapshot.
#[derive(Clone)]
pub(super) struct VisibilityState<I> {
    epoch: u64,
    cell_motion_epoch: u64,
    /// The event whose deliberate movement advanced `epoch` last. Deferred
    /// work that point movement releases, such as a link preview load,
    /// records under it.
    motion_owner: crate::event_trace::DeferredOwner,
    parked: Option<Parked<I>>,
    captured: Option<Captured<I>>,
    observed_owner: Option<I>,
}

pub(super) type CursorVisibility = VisibilityState<CursorOwner>;

impl<I> Default for VisibilityState<I> {
    fn default() -> Self {
        Self {
            epoch: 0,
            cell_motion_epoch: 0,
            motion_owner: Default::default(),
            parked: None,
            captured: None,
            observed_owner: None,
        }
    }
}

impl<I: Clone + Eq> VisibilityState<I> {
    /// Call for deliberate point movement, including another cell of the same
    /// wide glyph or tab. Visibility reconciliation must not call this method.
    pub fn explicit_motion(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.motion_owner = crate::event_trace::DeferredOwner::current();
        self.parked = None;
        self.captured = None;
    }

    /// Scalar observation of deliberate intent and proved displayed-cell movement.
    /// Projection reconciliation advances neither epoch.
    pub(super) fn motion_epochs(&self) -> (u64, u64) {
        (self.epoch, self.cell_motion_epoch)
    }

    /// The event that moved point last; a Copy read for deferred producers.
    pub(super) fn motion_owner(&self) -> crate::event_trace::DeferredOwner {
        self.motion_owner
    }

    /// The cursor dispatcher calls this only after comparing proved cells.
    pub(super) fn record_cell_motion(&mut self) {
        self.cell_motion_epoch = self.cell_motion_epoch.wrapping_add(1);
    }

    /// A reveal command follows the content anchor while its proxy is untouched.
    pub fn parked_anchor(&self, current: Hit) -> Option<Hit> {
        let owner = self.observed_owner.as_ref()?;
        self.parked
            .as_ref()
            .filter(|parked| {
                parked.owner == *owner && parked.epoch == self.epoch && parked.proxy.hit == current
            })
            .map(|parked| parked.original)
    }

    /// Capture before a projection adapter can replace point with its nearest
    /// visible row. The last observed owner supplies snapshot authority; the
    /// next producer query rejects the capture if that owner has changed.
    /// Repeated captures retain the content anchor, never an interim proxy.
    pub fn capture_before_projection(&mut self, current: Hit) {
        let Some(owner) = self.observed_owner.as_ref() else {
            return;
        };
        let original = self
            .parked
            .as_ref()
            .filter(|parked| parked.owner == *owner && parked.epoch == self.epoch)
            .map(|parked| parked.original)
            .or_else(|| {
                self.captured
                    .as_ref()
                    .filter(|captured| captured.owner == *owner)
                    .map(|captured| captured.original)
            })
            .unwrap_or(current);
        self.captured = Some(Captured {
            owner: owner.clone(),
            original,
        });
    }

    /// Ask the producer about this anchor, then pass its answer to reconcile.
    /// A changed owner or an independently installed point retires restoration.
    pub fn anchor_for(&mut self, owner: &I, current: Hit) -> Hit {
        self.observed_owner = Some(owner.clone());
        if self
            .captured
            .as_ref()
            .is_some_and(|captured| captured.owner != *owner)
        {
            self.captured = None;
        }
        if self.parked.as_ref().is_some_and(|parked| {
            parked.owner != *owner || parked.epoch != self.epoch || parked.proxy.hit != current
        }) {
            self.parked = None;
        }
        self.content_anchor(owner, current)
    }

    /// The content anchor the next reconciliation keeps for `current`, without
    /// retiring anything: a capture, else a parked anchor while its proxy is
    /// untouched, else `current` itself. Reconciliation changes point between
    /// a proxy and this anchor but never the anchor, so a command deferred
    /// across a projection compares it to know point has not moved.
    pub fn content_anchor(&self, owner: &I, current: Hit) -> Hit {
        self.captured
            .as_ref()
            .filter(|captured| captured.owner == *owner)
            .map(|captured| captured.original)
            .or_else(|| {
                self.parked
                    .as_ref()
                    .filter(|parked| {
                        parked.owner == *owner
                            && parked.epoch == self.epoch
                            && parked.proxy.hit == current
                    })
                    .map(|parked| parked.original)
            })
            .unwrap_or(current)
    }

    /// Apply a visibility answer without changing the movement epoch. The
    /// returned source point can be installed through either window adapter.
    pub fn reconcile(&mut self, owner: &I, current: Hit, projection: Projection) -> Selection {
        let anchor = self.anchor_for(owner, current);
        match projection {
            Projection::Visible { cell } => {
                let parked = self.parked.take().is_some();
                let captured = self.captured.take().is_some();
                Selection {
                    point: ProjectedPoint { hit: anchor, cell },
                    action: if parked || captured {
                        Action::Restore
                    } else {
                        Action::Keep
                    },
                }
            }
            Projection::Hidden { proxy } => {
                self.captured = None;
                self.parked = Some(Parked {
                    owner: owner.clone(),
                    original: anchor,
                    proxy,
                    epoch: self.epoch,
                });
                Selection {
                    point: proxy,
                    action: Action::Proxy,
                }
            }
            Projection::Unavailable => Selection {
                point: ProjectedPoint {
                    hit: current,
                    cell: None,
                },
                action: Action::Keep,
            },
        }
    }
}

#[cfg(test)]
mod tests {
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
}
