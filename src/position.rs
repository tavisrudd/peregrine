//! Immutable positional maps shared by content preparation and view transfer.
use crate::worker::WorkerPermit;
use std::collections::HashMap;

/// Worker-produced byte hint whose stamp must match the destination snapshot.
/// This value alone grants no landing or source-coordinate authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceHint {
    pub(crate) stamp: crate::resource::FileStamp,
    pub(crate) byte: usize,
}
/// Validated byte in an immutable literal source snapshot. Display sanitation
/// does not change the raw source authority or invent interior control bytes.
#[derive(Clone)]
pub(crate) struct LiteralPosition {
    resource: std::sync::Arc<crate::resource::ResourceData>,
    byte: usize,
    affinity: crate::document::Affinity,
}
impl LiteralPosition {
    pub(crate) fn new(
        resource: &std::sync::Arc<crate::resource::ResourceData>,
        byte: usize,
        affinity: crate::document::Affinity,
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
    pub(crate) fn affinity(&self) -> crate::document::Affinity {
        self.affinity
    }
    pub(crate) fn belongs_to(
        &self,
        resource: &std::sync::Arc<crate::resource::ResourceData>,
    ) -> bool {
        std::sync::Arc::ptr_eq(&self.resource, resource)
    }
    pub(crate) fn resource(&self) -> &std::sync::Arc<crate::resource::ResourceData> {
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
    Prepared(crate::document::PreparedPosition),
    Literal(LiteralPosition),
}
impl SnapshotPosition {
    pub(crate) fn prepared(&self) -> Option<&crate::document::PreparedPosition> {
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
    let (left, right) = (left?, right?);
    left.same_snapshot(right).then(|| left == right)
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
            .map_or(line, |line| line.strip_suffix('\r').unwrap_or(line));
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
    if left.len() != right.len() {
        return Ok(false);
    }
    for (left, right) in left
        .as_bytes()
        .chunks(65536)
        .zip(right.as_bytes().chunks(65536))
    {
        permit.check()?;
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
    fn hash(key: NodeKey<'_>, permit: &WorkerPermit) -> Result<u64, String> {
        use std::hash::Hasher;
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        hash.write_u8(u8::from(key.0.is_some()));
        for text in [key.0.unwrap_or(""), key.1] {
            hash.write_usize(text.len());
            for chunk in text.as_bytes().chunks(65536) {
                permit.check()?;
                hash.write(chunk);
            }
        }
        hash.write_u8(u8::from(key.2));
        Ok(hash.finish())
    }
    fn unique(
        keys: &[NodeKey<'_>],
        permit: &WorkerPermit,
    ) -> Result<HashMap<u64, Option<usize>>, String> {
        let mut values = HashMap::new();
        for (index, &key) in keys.iter().enumerate() {
            permit.check()?;
            values
                .entry(hash(key, permit)?)
                .and_modify(|value| *value = None)
                .or_insert(Some(index));
        }
        Ok(values)
    }
    let old_unique = unique(old, permit)?;
    let new_unique = unique(new, permit)?;
    let mut matches = Vec::with_capacity(old.len());
    for (index, &key) in old.iter().enumerate() {
        permit.check()?;
        let hash = hash(key, permit)?;
        let next = old_unique
            .get(&hash)
            .filter(|value| **value == Some(index))
            .and_then(|_| new_unique.get(&hash).copied().flatten());
        matches.push(match next {
            Some(next)
                if key.0.is_some() == new[next].0.is_some()
                    && key.2 == new[next].2
                    && equal(key.0.unwrap_or(""), new[next].0.unwrap_or(""), permit)?
                    && equal(key.1, new[next].1, permit)? =>
            {
                Some(next)
            }
            _ => None,
        });
    }
    Ok(matches)
}
/// Append a potentially long immutable label without losing worker cancellation.
pub(crate) fn append_label(
    target: &mut String,
    text: &str,
    permit: &WorkerPermit,
) -> Result<(), String> {
    let mut start = 0;
    while start < text.len() {
        permit.check()?;
        let mut end = (start + 65536).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        target.push_str(&text[start..end]);
        start = end;
    }
    Ok(())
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
mod tests {
    use super::*;
    use crate::worker::WorkerJob;

    #[test]
    fn transfer_maps_bound_long_unicode_keys_and_reject_ambiguous_nodes() {
        let permit = WorkerPermit::for_test();
        let long = "αβ".repeat(65536);
        let old = format!("{long}\nunique\nrepeated\nrepeated\n");
        let new = format!("inserted\n{long}\nunique\nrepeated\n");
        let map = LineMap::new(&old, &new, &permit).unwrap();
        assert_eq!(map.mapped_line(1), Some(2));
        assert_eq!(map.mapped_line(3), None);
        assert_eq!(map.column(2, 100000, &permit).unwrap(), 100000);
        let matches = unique_matches(
            &[
                (None, &long, false),
                (None, "duplicate", false),
                (None, "duplicate", false),
            ],
            &[(None, "duplicate", false), (None, &long, false)],
            &permit,
        )
        .unwrap();
        assert_eq!(matches, vec![Some(1), None, None]);
        let nodes = NodeMap::new(
            vec![0, 10, 20],
            vec![None, Some(0), Some(1)],
            &[3],
            vec![Some(0), None, None],
            &permit,
        )
        .unwrap();
        assert_eq!(nodes.node(20), None);
        assert_eq!(nodes.scope(20), Some(3));
    }

    #[test]
    fn prepared_position_map_lookups_and_unicode_columns_allocate_nothing() {
        let permit = WorkerPermit::for_test();
        let lines = LineMap::new("αβγ\nunique\n", "inserted\nαβγ\nunique\n", &permit).unwrap();
        let nodes = NodeMap::new(
            vec![0, 10, 20],
            vec![None, Some(0), Some(1)],
            &[4, 14],
            vec![Some(0), Some(1), None],
            &permit,
        )
        .unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                assert_eq!(lines.mapped_line(1), Some(2));
                assert_eq!(lines.point(2), 3);
                assert_eq!(lines.old_line(7), 2);
                assert_eq!(lines.new_line(9), 2);
                assert_eq!(lines.offset(2), Some(9));
                assert_eq!(lines.column(2, 100, &permit).unwrap(), 4);
                assert_eq!(lines.column(2, 2, &permit).unwrap(), 2);
                assert!(nodes.contains(20));
                assert_eq!(nodes.node(10), Some(14));
                assert_eq!(nodes.node(20), None);
                assert_eq!(nodes.scope(21), Some(14));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn transfer_line_columns_preserve_a_final_standalone_carriage_return() {
        let permit = WorkerPermit::for_test();
        let map = LineMap::new("α\r\nβ\r", "α\r\nβ\r", &permit).unwrap();
        assert_eq!(map.column(1, 10, &permit).unwrap(), 2);
        assert_eq!(map.column(2, 10, &permit).unwrap(), 3);
    }

    #[test]
    fn cancelled_transfer_mapping_propagates_an_error_without_fallback() {
        let (ready, started) = std::sync::mpsc::channel();
        let (send, recv) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let job = WorkerJob::spawn("Transfer cancellation", move |permit| {
            ready.send(()).unwrap();
            wait.recv().unwrap();
            let text = "λ".repeat(65536);
            let lines = LineMap::new(&text, &text, permit).err();
            let matches =
                unique_matches(&[(None, &text, false)], &[(None, &text, false)], permit).err();
            send.send((lines, matches)).unwrap();
            Ok(())
        });
        started.recv().unwrap();
        drop(job);
        release.send(()).unwrap();
        let (lines, matches) = recv.recv().unwrap();
        assert_eq!(lines.as_deref(), Some("cancelled"));
        assert_eq!(matches.as_deref(), Some("cancelled"));
    }
}
