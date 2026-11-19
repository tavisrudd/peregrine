//! The session's selections, independent of provider rows and projections.
//! Every window shares one collection: it outlives buffer switches, splits
//! and leaving a listing. Each member keeps the facts captured when it was
//! selected ([`SelectionDetails`]); nothing is recomputed per frame.
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::position::SourceHint;
use crate::selection::{Candidate, CandidateId, Target};
use pere_core::mode::MajorMode;

impl Candidate {
    /// A picker-owned location from producer-proved literal source bytes.
    /// Keep the lookup spelling supplied by the mark; snapshot loading may use
    /// another spelling of the same file. The stamp is validation proof only.
    pub(crate) fn from_literal(
        path: &Path,
        position: &crate::position::LiteralPosition,
    ) -> Option<Arc<Self>> {
        let resource = position.resource();
        if resource.revision.is_some() || !resource.has_physical_origin() {
            return None;
        }
        let stamp = resource.file_stamp.clone()?;
        let (line, column) = resource.line_column(position.byte())?;
        let mut key = path.as_os_str().as_encoded_bytes().to_vec();
        key.extend_from_slice(b"\0L");
        key.extend_from_slice(&(position.byte() as u64).to_be_bytes());
        Some(Arc::new(Self {
            id: CandidateId {
                producer: "core/picker-mode",
                key: key.into(),
            },
            target: Target::Location {
                path: path.to_owned(),
                hint: SourceHint {
                    stamp,
                    byte: position.byte(),
                },
            },
            label: pere_text::sanitize_label_owned(format!(
                "{}:{line}:{column}",
                crate::paths::display_path(path)
            )),
        }))
    }

    /// The collection provider owns derived file keys; original producer keys
    /// remain opaque. Exact target deduplication joins this file to other aliases.
    pub(crate) fn containing_file(&self) -> Arc<Self> {
        let path = self.target.path().to_owned();
        Arc::new(Self {
            id: CandidateId {
                producer: "core/picker-mode",
                key: Arc::from(path.as_os_str().as_encoded_bytes()),
            },
            label: pere_text::sanitize_label_owned(crate::paths::display_path(&path)),
            target: Target::File(path),
        })
    }
    pub(in crate::tui) fn retained_bytes(&self) -> usize {
        // Count raw lookup spelling, never its lossy display representation.
        std::mem::size_of::<Self>()
            .saturating_add(self.id.key.len())
            .saturating_add(self.id.producer.len())
            .saturating_add(self.target.path().as_os_str().as_encoded_bytes().len())
            .saturating_add(self.label.len())
    }
}

/// A key that borrows the retained candidate through Arc. The stamp is proof,
/// not target identity; a changed stamp at the same byte must be rejected.
#[derive(Clone, Debug)]
struct TargetIdentity(Arc<Candidate>);
impl PartialEq for TargetIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.0.target.path().as_os_str() == other.0.target.path().as_os_str()
            && self.0.target.byte() == other.0.target.byte()
            && self.0.target.kind() == other.0.target.kind()
    }
}
impl Eq for TargetIdentity {}
impl Hash for TargetIdentity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.target.path().as_os_str().hash(state);
        self.0.target.kind().hash(state);
        self.0.target.byte().hash(state);
    }
}

/// The facts a window captures with a selection, at the moment it is made:
/// where it was selected and what surrounded it. The review rows
/// ([`review`]) and the session result read them; nothing derives them
/// again.
#[derive(Clone, Debug)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the session result (C1321) reads the buffer, mode, outline and ID"
    )
)]
pub(crate) struct Captured {
    /// A location's one-based line and column in Unicode scalar values,
    /// when the selecting window knew them.
    pub(crate) line_column: Option<(usize, usize)>,
    /// The name of the buffer it was selected in, as its modeline shows it.
    pub(crate) buffer: String,
    /// That buffer's major mode.
    pub(crate) mode: &'static MajorMode,
    /// The Org outline path or the source symbol path at the position,
    /// outermost first; empty where there is none.
    pub(crate) outline_path: Vec<String>,
    /// The `ID` of the nearest Org entry around the position that has one.
    pub(crate) entry_id: Option<String>,
    /// The source line or the listing row it was selected from.
    pub(crate) context: String,
}

impl Captured {
    /// A selection from a listing row: its label is its context.
    pub(crate) fn row(candidate: &Candidate, buffer: String, mode: &'static MajorMode) -> Self {
        Self {
            line_column: None,
            buffer,
            mode,
            outline_path: Vec::new(),
            entry_id: None,
            context: candidate.label.clone(),
        }
    }

    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.buffer.len())
            .saturating_add(
                self.outline_path
                    .iter()
                    .map(|segment| std::mem::size_of::<String>() + segment.len())
                    .sum::<usize>(),
            )
            .saturating_add(self.entry_id.as_ref().map_or(0, String::len))
            .saturating_add(self.context.len())
    }
}

/// One selection's facts: what its window captured, when, in which order,
/// and the annotation slot a later card fills.
#[derive(Clone, Debug)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the session result (C1321) reads the time and the annotation"
    )
)]
pub(crate) struct SelectionDetails {
    pub(crate) captured: Captured,
    pub(crate) selected_at: SystemTime,
    /// The session's running count when it was selected.
    pub(crate) order: u64,
    pub(crate) annotation: Option<String>,
}

impl SelectionDetails {
    fn retained_bytes(&self) -> usize {
        (std::mem::size_of::<Self>() - std::mem::size_of::<Captured>())
            .saturating_add(self.captured.retained_bytes())
            .saturating_add(self.annotation.as_ref().map_or(0, String::len))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SelectionLimits {
    pub(crate) entries: usize,
    pub(crate) bytes: usize,
}
impl Default for SelectionLimits {
    fn default() -> Self {
        Self {
            entries: 4096,
            bytes: 8 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionError {
    EntryLimit,
    ByteLimit,
    ConflictingProof,
}
impl std::fmt::Display for SelectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::EntryLimit => "Selection entry limit reached",
            Self::ByteLimit => "Selection storage limit reached",
            Self::ConflictingProof => {
                "Collected target changed; remove it before collecting the new target"
            }
        })
    }
}

/// The session's selections at one revision, shared by every view that
/// shows them: listings mark rows from it, and the review rows
/// ([`review`]) of the `*selections*` buffer and the review overlay are
/// built from it on a worker.
#[derive(Clone, Debug)]
pub(crate) struct SelectionSnapshot {
    pub(crate) session_id: u64,
    pub(crate) revision: u64,
    pub(crate) members: Vec<Arc<Candidate>>,
    /// Each member's facts, at the same index.
    pub(crate) details: Vec<Arc<SelectionDetails>>,
    pub(crate) unresolved: HashSet<CandidateId>,
}
impl SelectionSnapshot {
    #[cfg(test)]
    pub(crate) fn contains(&self, id: &CandidateId) -> bool {
        self.members.iter().any(|member| &member.id == id)
    }

    #[cfg(test)]
    pub(crate) fn contains_target(&self, target: &Target) -> bool {
        self.members.iter().any(|member| &member.target == target)
    }
}

/// What [`SelectionSession::move_id`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moved {
    /// The member is now at this index.
    To(usize),
    /// The member is already first (moving up) or last (moving down).
    AtEnd,
    /// No member has the key.
    Missing,
}

/// The session's selections, in selection order, with each member's
/// [`SelectionDetails`] at the same index.
#[derive(Debug)]
pub(crate) struct SelectionSession {
    id: u64,
    revision: u64,
    members: Vec<Arc<Candidate>>,
    details: Vec<Arc<SelectionDetails>>,
    /// The snapshot of the last revision a view asked for.
    snapshot: Arc<SelectionSnapshot>,
    /// The order the next selection gets.
    next_order: u64,
    ids: HashMap<CandidateId, usize>,
    targets: HashMap<TargetIdentity, usize>,
    unresolved: HashSet<CandidateId>,
    retained_bytes: usize,
    limits: SelectionLimits,
}
impl SelectionSession {
    pub(in crate::tui) fn new() -> Self {
        static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        Self {
            id,
            revision: 0,
            members: Vec::new(),
            details: Vec::new(),
            // Made now, so asking for the snapshot of an unchanged
            // collection never allocates.
            snapshot: Arc::new(SelectionSnapshot {
                session_id: id,
                revision: 0,
                members: Vec::new(),
                details: Vec::new(),
                unresolved: HashSet::new(),
            }),
            next_order: 0,
            ids: HashMap::new(),
            targets: HashMap::new(),
            unresolved: HashSet::new(),
            retained_bytes: 0,
            limits: SelectionLimits::default(),
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }
    pub(crate) fn len(&self) -> usize {
        self.members.len()
    }
    /// Each member's facts, at the member's index.
    pub(crate) fn details(&self) -> &[Arc<SelectionDetails>] {
        &self.details
    }
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }
    pub(crate) fn members(&self) -> &[Arc<Candidate>] {
        &self.members
    }
    pub(crate) fn contains(&self, id: &CandidateId) -> bool {
        self.ids.contains_key(id)
    }
    #[cfg(test)]
    pub(crate) fn contains_target(&self, target: &Target) -> bool {
        self.members.iter().any(|member| &member.target == target)
    }
    #[cfg(test)]
    pub(crate) fn unresolved(&self, id: &CandidateId) -> bool {
        self.unresolved.contains(id)
    }

    /// The selections at the current revision. Made once per revision and
    /// shared: O(selections) when the collection changed since the last
    /// call, else one reference count.
    pub(crate) fn snapshot(&mut self) -> Arc<SelectionSnapshot> {
        if self.snapshot.revision != self.revision {
            self.snapshot = Arc::new(SelectionSnapshot {
                session_id: self.id,
                revision: self.revision,
                members: self.members.clone(),
                details: self.details.clone(),
                unresolved: self.unresolved.clone(),
            });
        }
        self.snapshot.clone()
    }

    /// Remove the member with key `id`. Returns whether it was selected.
    pub(crate) fn remove_id(&mut self, id: &CandidateId) -> bool {
        let Some(index) = self.ids.get(id).copied() else {
            return false;
        };
        self.remove(index);
        true
    }

    /// Move the member with key `id` one place earlier (`up`) or later in
    /// the selection order, the order the session writes on exit.
    pub(crate) fn move_id(&mut self, id: &CandidateId, up: bool) -> Moved {
        let Some(index) = self.ids.get(id).copied() else {
            return Moved::Missing;
        };
        let other = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1).filter(|other| *other < self.members.len())
        };
        let Some(other) = other else {
            return Moved::AtEnd;
        };
        self.members.swap(index, other);
        self.details.swap(index, other);
        for at in [index, other] {
            let member = &self.members[at];
            *self.ids.get_mut(&member.id).expect("retained member key") = at;
            *self
                .targets
                .get_mut(&TargetIdentity(member.clone()))
                .expect("retained target key") = at;
        }
        self.revision += 1;
        Moved::To(other)
    }

    pub(crate) fn invalidate_validation(&mut self) -> bool {
        let previous = self.unresolved.len();
        self.unresolved.extend(self.ids.keys().cloned());
        let changed = previous != self.unresolved.len();
        if changed {
            self.revision += 1;
        }
        changed
    }

    /// Remove the member with `candidate`'s key or target, else select it
    /// with the facts `captured` with it.
    pub(crate) fn toggle(
        &mut self,
        candidate: Arc<Candidate>,
        captured: Captured,
    ) -> Result<bool, SelectionError> {
        if let Some(index) = self.ids.get(&candidate.id).copied() {
            // Removal by stable key deliberately does not refresh the proof.
            self.remove(index);
            return Ok(true);
        }
        if let Some(index) = self
            .targets
            .get(&TargetIdentity(candidate.clone()))
            .copied()
        {
            if self.members[index].target != candidate.target {
                return Err(SelectionError::ConflictingProof);
            }
            self.remove(index);
            return Ok(true);
        }
        self.collect(candidate, captured)
    }

    /// Select `candidate` with the facts `captured` with it, unless its
    /// target is already selected.
    pub(crate) fn collect(
        &mut self,
        candidate: Arc<Candidate>,
        captured: Captured,
    ) -> Result<bool, SelectionError> {
        let key = TargetIdentity(candidate.clone());
        let existing = if self.contains(&candidate.id) {
            Some(self.ids[&candidate.id])
        } else {
            self.targets.get(&key).copied()
        };
        if let Some(index) = existing {
            return if self.members[index].target == candidate.target {
                Ok(false)
            } else {
                Err(SelectionError::ConflictingProof)
            };
        }
        if self.members.len() >= self.limits.entries {
            return Err(SelectionError::EntryLimit);
        }
        let details = Arc::new(SelectionDetails {
            captured,
            selected_at: SystemTime::now(),
            order: self.next_order,
            annotation: None,
        });
        let bytes = self
            .retained_bytes
            .saturating_add(Self::member_bytes(&candidate, &details));
        if bytes > self.limits.bytes {
            return Err(SelectionError::ByteLimit);
        }
        self.next_order += 1;
        self.append(candidate, details);
        self.retained_bytes = bytes;
        self.revision += 1;
        Ok(true)
    }

    /// A member's share of the retained-data limit: its candidate and the
    /// facts captured with it.
    fn member_bytes(candidate: &Candidate, details: &SelectionDetails) -> usize {
        candidate
            .retained_bytes()
            .saturating_add(details.retained_bytes())
    }

    pub(crate) fn clear(&mut self) -> bool {
        if self.members.is_empty() {
            return false;
        }
        self.members.clear();
        self.details.clear();
        self.ids.clear();
        self.targets.clear();
        self.unresolved.clear();
        self.retained_bytes = 0;
        self.revision += 1;
        true
    }

    fn remove(&mut self, index: usize) {
        let removed = self.members.remove(index);
        let details = self.details.remove(index);
        self.ids.remove(&removed.id);
        self.targets.remove(&TargetIdentity(removed.clone()));
        self.unresolved.remove(&removed.id);
        self.retained_bytes -= Self::member_bytes(&removed, &details);
        for (offset, member) in self.members[index..].iter().enumerate() {
            *self.ids.get_mut(&member.id).expect("retained member key") = index + offset;
            *self
                .targets
                .get_mut(&TargetIdentity(member.clone()))
                .expect("retained target key") = index + offset;
        }
        self.revision += 1;
    }

    fn append(&mut self, candidate: Arc<Candidate>, details: Arc<SelectionDetails>) {
        self.ids.insert(candidate.id.clone(), self.members.len());
        self.targets
            .insert(TargetIdentity(candidate.clone()), self.members.len());
        self.members.push(candidate);
        self.details.push(details);
    }
}

pub(crate) mod review;

#[cfg(test)]
mod tests;
