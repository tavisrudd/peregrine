//! Immutable positional maps shared by content preparation and view transfer.
use crate::resource::{FileStamp, ResourceData};
use crate::worker::WorkerPermit;
use crate::{document::prepared_text::PreparedPosition, file_link::LinkTarget};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Affinity {
    Before,
    After,
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) path: PathBuf,
    pub(crate) resource: Arc<ResourceData>,
}
impl Snapshot {
    /// Whether a window visiting `visit` shows this snapshot as `displayed`'s
    /// own text prepared under another spelling. Its relative links then
    /// resolve from the visit (window plan, =decision-resource-alias-identity=);
    /// included members and mounted origins keep their own authority.
    pub(crate) fn visited_elsewhere(&self, displayed: &Arc<ResourceData>, visit: &Path) -> bool {
        Arc::ptr_eq(&self.resource, displayed)
            && self.resource.origin.is_none()
            && self.path != visit
    }
    /// Re-anchor `target`'s relative authored base from this spelling's
    /// directory on the directory of `visit`.
    pub(crate) fn rebase_on_visit(&self, target: &mut LinkTarget, visit: &Path) {
        if let (Some(from), Some(to)) = (self.path.parent(), visit.parent()) {
            target.rebase(from, to);
        }
    }
}
pub(crate) struct Origin {
    pub(crate) source: Arc<Snapshot>,
    pub(crate) offset: usize,
}
impl Origin {
    pub(crate) fn line_column(&self) -> (usize, usize) {
        self.source
            .resource
            .line_column(self.offset)
            .expect("validated source origin")
    }
}

/// Worker-produced byte hint whose stamp must match the destination snapshot.
/// This value alone grants no landing or source-coordinate authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceHint {
    pub(crate) stamp: FileStamp,
    pub(crate) byte: usize,
}
/// Validated byte in an immutable literal source snapshot. Display sanitation
/// does not change the raw source authority or invent interior control bytes.
#[derive(Clone)]
pub(crate) struct LiteralPosition {
    resource: Arc<ResourceData>,
    byte: usize,
    affinity: Affinity,
}
impl LiteralPosition {
    pub(crate) fn new(
        resource: &Arc<ResourceData>,
        byte: usize,
        affinity: Affinity,
    ) -> Option<Self> {
        let text = resource.text().ok()?;
        (byte <= text.len() && text.is_char_boundary(byte)).then(|| Self {
            resource: resource.clone(),
            byte,
            affinity,
        })
    }
    pub(crate) fn byte(&self) -> usize {
        self.byte
    }
    pub(crate) fn affinity(&self) -> Affinity {
        self.affinity
    }
    pub(crate) fn belongs_to(&self, resource: &Arc<ResourceData>) -> bool {
        Arc::ptr_eq(&self.resource, resource)
    }
    pub(crate) fn resource(&self) -> &Arc<ResourceData> {
        &self.resource
    }
}
impl PartialEq for LiteralPosition {
    fn eq(&self, other: &Self) -> bool {
        self.belongs_to(&other.resource)
            && self.byte == other.byte
            && self.affinity == other.affinity
    }
}
impl Eq for LiteralPosition {}
impl std::fmt::Debug for LiteralPosition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiteralPosition")
            .field("byte", &self.byte)
            .field("affinity", &self.affinity)
            .finish()
    }
}
/// Saved positions retain their actual headless snapshot owner. UI buffer IDs
/// remain external; neither variant introduces a registry or fake document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SnapshotPosition {
    Prepared(PreparedPosition),
    Literal(LiteralPosition),
}
impl SnapshotPosition {
    pub(crate) fn prepared(&self) -> Option<&PreparedPosition> {
        if let Self::Prepared(position) = self {
            Some(position)
        } else {
            None
        }
    }
    pub(crate) fn literal(&self) -> Option<&LiteralPosition> {
        if let Self::Literal(position) = self {
            Some(position)
        } else {
            None
        }
    }
    /// Whether both positions name bytes of the same immutable snapshot, the
    /// only case where their byte and affinity compare as proof.
    pub(crate) fn same_snapshot(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Prepared(left), Self::Prepared(right)) => left.revision() == right.revision(),
            (Self::Literal(left), Self::Literal(right)) => left.belongs_to(&right.resource),
            _ => false,
        }
    }
}

/// The one saved-location comparison. Positions of one snapshot are equal
/// exactly when byte and affinity are; `None` means the proof is absent (a
/// side lacks a position, or they belong to different snapshots) and the
/// caller compares physical line and column.
pub(crate) fn exact_verdict(
    left: Option<&SnapshotPosition>,
    right: Option<&SnapshotPosition>,
) -> Option<bool> {
    position_verdict(left, right, SnapshotPosition::same_snapshot)
}

pub(crate) fn literal_verdict(
    left: Option<&LiteralPosition>,
    right: Option<&LiteralPosition>,
) -> Option<bool> {
    position_verdict(left, right, |left, right| left.belongs_to(right.resource()))
}

fn position_verdict<T: PartialEq>(
    left: Option<&T>,
    right: Option<&T>,
    same_snapshot: impl FnOnce(&T, &T) -> bool,
) -> Option<bool> {
    let (left, right) = (left?, right?);
    same_snapshot(left, right).then(|| left == right)
}

/// Unique source-line anchors, built only by the reload worker. Ambiguous or
/// removed lines have no mapping; callers clamp point and discard stale folds.
pub(crate) struct LineMap<'a> {
    new: Vec<&'a str>,
    offsets: Vec<usize>,
    old_offsets: Vec<usize>,
    mapped: Vec<Option<usize>>,
    unchanged: bool,
}
fn line_slices<'a>(
    text: &'a str,
    permit: &WorkerPermit,
) -> Result<(Vec<&'a str>, Vec<usize>), String> {
    let mut offsets = Vec::new();
    if !text.is_empty() {
        offsets.push(0);
    }
    for (chunk, bytes) in text.as_bytes().chunks(65536).enumerate() {
        permit.check()?;
        for (index, byte) in bytes.iter().enumerate() {
            let next = chunk * 65536 + index + 1;
            if *byte == b'\n' && next < text.len() {
                offsets.push(next);
            }
        }
    }
    let mut lines = Vec::with_capacity(offsets.len());
    for (index, &start) in offsets.iter().enumerate() {
        permit.check()?;
        let end = offsets.get(index + 1).copied().unwrap_or(text.len());
        let line = &text[start..end];
        let line = line
            .strip_suffix('\n')
            .map_or(line, |line| line.trim_suffix('\r'));
        lines.push(line);
    }
    Ok((lines, offsets))
}
fn fingerprint(text: &str, permit: &WorkerPermit) -> Result<u64, String> {
    use std::hash::Hasher;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for chunk in text.as_bytes().chunks(65536) {
        permit.check()?;
        hash.write(chunk);
    }
    Ok(hash.finish())
}
pub(crate) fn equal(left: &str, right: &str, permit: &WorkerPermit) -> Result<bool, String> {
    equal_checked(left, right, &mut || permit.check())
}

fn equal_checked(
    left: &str,
    right: &str,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<bool, String> {
    if left.len() != right.len() {
        return Ok(false);
    }
    for (left, right) in left
        .as_bytes()
        .chunks(65536)
        .zip(right.as_bytes().chunks(65536))
    {
        check()?;
        if left != right {
            return Ok(false);
        }
    }
    Ok(true)
}
impl<'a> LineMap<'a> {
    pub(crate) fn new(old: &'a str, new: &'a str, permit: &WorkerPermit) -> Result<Self, String> {
        permit.check()?;
        let unchanged = equal(old, new, permit)?;
        let (old, old_offsets) = line_slices(old, permit)?;
        let (new, offsets) = line_slices(new, permit)?;
        if unchanged {
            return Ok(Self {
                new,
                offsets,
                old_offsets,
                mapped: Vec::new(),
                unchanged,
            });
        }
        fn unique(
            lines: &[&str],
            permit: &WorkerPermit,
        ) -> Result<HashMap<u64, Option<usize>>, String> {
            let mut keys = HashMap::new();
            for (index, line) in lines.iter().enumerate() {
                permit.check()?;
                keys.entry(fingerprint(line, permit)?)
                    .and_modify(|index| *index = None)
                    .or_insert(Some(index));
            }
            Ok(keys)
        }
        // Fingerprint collisions conservatively discard an anchor, never create
        // a correspondence. A surviving pair must also compare equal bytewise.
        let old_unique = unique(&old, permit)?;
        let new_unique = unique(&new, permit)?;
        let mut mapped = Vec::with_capacity(old.len());

        for (index, line) in old.iter().enumerate() {
            permit.check()?;
            let hash = fingerprint(line, permit)?;
            let next = old_unique
                .get(&hash)
                .filter(|value| **value == Some(index))
                .and_then(|_| new_unique.get(&hash).copied().flatten());
            mapped.push(match next {
                Some(next) if equal(line, new[next], permit)? => Some(next + 1),
                _ => None,
            });
        }
        Ok(Self {
            new,
            offsets,
            old_offsets,
            mapped,
            unchanged,
        })
    }
    pub(crate) fn mapped_line(&self, line: usize) -> Option<usize> {
        if self.unchanged {
            return (line <= self.new.len()).then_some(line);
        }
        self.mapped.get(line.checked_sub(1)?).copied().flatten()
    }
    pub(crate) fn old_line(&self, offset: usize) -> usize {
        self.old_offsets
            .partition_point(|start| *start <= offset)
            .max(1)
    }
    pub(crate) fn new_line(&self, offset: usize) -> usize {
        self.offsets
            .partition_point(|start| *start <= offset)
            .max(1)
    }
    pub(crate) fn point(&self, line: usize) -> usize {
        self.mapped_line(line)
            .unwrap_or_else(|| line.clamp(1, self.new.len().max(1)))
    }
    pub(crate) fn offset(&self, line: usize) -> Option<usize> {
        self.offsets.get(line.checked_sub(1)?).copied()
    }
    pub(crate) fn column(
        &self,
        line: usize,
        column: usize,
        permit: &WorkerPermit,
    ) -> Result<usize, String> {
        let mut count = 1;
        if let Some(text) = self.new.get(line.saturating_sub(1)) {
            for (index, _) in text.chars().take(column.saturating_sub(1)).enumerate() {
                if index % 1024 == 0 {
                    permit.check()?;
                }
                count += 1;
            }
        }
        Ok(count)
    }
}

/// Only unique anchors on both snapshots may retain state across an edit.
pub(crate) type NodeKey<'a> = (Option<&'a str>, &'a str, bool);
pub(crate) fn unique_matches(
    old: &[NodeKey<'_>],
    new: &[NodeKey<'_>],
    permit: &WorkerPermit,
) -> Result<Vec<Option<usize>>, String> {
    unique_matches_checked(old, new, 0..old.len(), &mut || permit.check())
}

pub(crate) fn unique_matches_checked(
    old: &[NodeKey<'_>],
    new: &[NodeKey<'_>],
    requested: impl Iterator<Item = usize>,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<Vec<Option<usize>>, String> {
    fn hash(
        key: NodeKey<'_>,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<u64, String> {
        use std::hash::Hasher;
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        hash.write_u8(u8::from(key.0.is_some()));
        for text in [key.0.unwrap_or(""), key.1] {
            hash.write_usize(text.len());
            for chunk in text.as_bytes().chunks(65536) {
                check()?;
                hash.write(chunk);
            }
        }
        hash.write_u8(u8::from(key.2));
        Ok(hash.finish())
    }
    fn unique(
        keys: &[NodeKey<'_>],
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<HashMap<u64, Option<usize>>, String> {
        let mut values = HashMap::new();
        for (index, &key) in keys.iter().enumerate() {
            check()?;
            values
                .entry(hash(key, check)?)
                .and_modify(|value| *value = None)
                .or_insert(Some(index));
        }
        Ok(values)
    }
    let old_unique = unique(old, check)?;
    let new_unique = unique(new, check)?;
    let mut matches = Vec::with_capacity(requested.size_hint().0);
    for index in requested {
        check()?;
        let Some(&key) = old.get(index) else {
            matches.push(None);
            continue;
        };
        let hash = hash(key, check)?;
        let next = old_unique
            .get(&hash)
            .filter(|value| **value == Some(index))
            .and_then(|_| new_unique.get(&hash).copied().flatten());
        matches.push(match next {
            Some(next)
                if key.0.is_some() == new[next].0.is_some()
                    && key.2 == new[next].2
                    && equal_checked(key.0.unwrap_or(""), new[next].0.unwrap_or(""), check)?
                    && equal_checked(key.1, new[next].1, check)? =>
            {
                Some(next)
            }
            _ => None,
        });
    }
    Ok(matches)
}

/// A unique node correspondence; only restoring a scope may use an ancestor.
pub(crate) struct NodeMap {
    old_keys: Vec<usize>,
    ancestors: Vec<Option<usize>>,
    mapped: Vec<Option<usize>>,
}
impl NodeMap {
    pub(crate) fn new(
        old_keys: Vec<usize>,
        parents: Vec<Option<usize>>,
        new_keys: &[usize],
        matches: Vec<Option<usize>>,
        permit: &WorkerPermit,
    ) -> Result<Self, String> {
        let mut mapped = Vec::with_capacity(matches.len());
        let mut ancestors = Vec::with_capacity(matches.len());
        for (index, next) in matches.into_iter().enumerate() {
            permit.check()?;
            let next = next.map(|next| new_keys[next]);
            mapped.push(next);
            ancestors.push(next.or_else(|| {
                parents[index].and_then(|parent| ancestors.get(parent).copied().flatten())
            }));
        }
        Ok(Self {
            old_keys,
            ancestors,
            mapped,
        })
    }
    pub(crate) fn node(&self, key: usize) -> Option<usize> {
        self.old_keys
            .binary_search(&key)
            .ok()
            .and_then(|index| self.mapped[index])
    }
    pub(crate) fn contains(&self, key: usize) -> bool {
        self.old_keys.binary_search(&key).is_ok()
    }
    pub(crate) fn scope(&self, key: usize) -> Option<usize> {
        let index = self
            .old_keys
            .partition_point(|old| *old <= key)
            .checked_sub(1)?;
        self.ancestors[index]
    }
}

#[cfg(test)]
mod tests;
