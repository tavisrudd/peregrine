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
mod tests;
