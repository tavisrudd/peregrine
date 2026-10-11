//! Window-owned collection, independent of provider rows and projections.
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub(crate) use super::preview::SourceHint;
use super::window::WindowRef;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CandidateId {
    pub(crate) producer: &'static str,
    pub(crate) key: Arc<[u8]>,
}

#[derive(Clone, Debug)]
pub(crate) enum Target {
    File(PathBuf),
    Directory(PathBuf),
    Location { path: PathBuf, hint: SourceHint },
}
impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        if self.path().as_os_str() != other.path().as_os_str() {
            return false;
        }
        match (self, other) {
            (Self::File(_), Self::File(_)) | (Self::Directory(_), Self::Directory(_)) => true,
            (Self::Location { hint, .. }, Self::Location { hint: other, .. }) => hint == other,
            _ => false,
        }
    }
}
impl Eq for Target {}
impl Hash for Target {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // The source stamp participates in equality, while this hash groups
        // proof revisions at the same physical byte. Equal targets always
        // have the same hash, without exposing FileStamp internals.
        self.path().as_os_str().hash(state);
        self.kind().hash(state);
        self.byte().hash(state);
    }
}
impl Target {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::File(path) | Self::Directory(path) | Self::Location { path, .. } => path,
        }
    }

    pub(crate) fn kind(&self) -> u8 {
        match self {
            Self::File(_) => 1,
            Self::Directory(_) => 2,
            Self::Location { .. } => 3,
        }
    }

    #[cfg(test)]
    pub(crate) fn file(&self) -> Self {
        Self::File(self.path().to_path_buf())
    }

    fn byte(&self) -> Option<usize> {
        match self {
            Self::File(_) | Self::Directory(_) => None,
            Self::Location { hint, .. } => Some(hint.byte),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub(crate) id: CandidateId,
    pub(crate) target: Target,
    pub(crate) label: String,
}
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
            label: crate::input_safety::sanitize_label_owned(format!(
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
            label: crate::input_safety::sanitize_label_owned(crate::paths::display_path(&path)),
            target: Target::File(path),
        })
    }
    fn retained_bytes(&self) -> usize {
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

#[derive(Clone, Debug)]
pub(crate) struct SelectionSnapshot {
    pub(crate) session_id: u64,
    pub(in crate::tui) owner: WindowRef,
    pub(crate) revision: u64,
    pub(crate) members: Vec<Arc<Candidate>>,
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

#[derive(Debug)]
pub(crate) struct SelectionSession {
    id: u64,
    owner: WindowRef,
    revision: u64,
    members: Vec<Arc<Candidate>>,
    ids: HashMap<CandidateId, usize>,
    targets: HashMap<TargetIdentity, usize>,
    unresolved: HashSet<CandidateId>,
    retained_bytes: usize,
    limits: SelectionLimits,
}
impl SelectionSession {
    pub(in crate::tui) fn new(owner: WindowRef) -> Self {
        static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            owner,
            revision: 0,
            members: Vec::new(),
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
    pub(in crate::tui) fn owner(&self) -> WindowRef {
        self.owner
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

    pub(crate) fn snapshot(&self) -> SelectionSnapshot {
        SelectionSnapshot {
            session_id: self.id,
            owner: self.owner,
            revision: self.revision,
            members: self.members.clone(),
            unresolved: self.unresolved.clone(),
        }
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

    pub(crate) fn toggle(&mut self, candidate: Arc<Candidate>) -> Result<bool, SelectionError> {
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
        self.collect(candidate)
    }

    pub(crate) fn collect(&mut self, candidate: Arc<Candidate>) -> Result<bool, SelectionError> {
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
        let bytes = self
            .retained_bytes
            .saturating_add(candidate.retained_bytes());
        if bytes > self.limits.bytes {
            return Err(SelectionError::ByteLimit);
        }
        self.append(candidate);
        self.retained_bytes = bytes;
        self.revision += 1;
        Ok(true)
    }

    pub(crate) fn clear(&mut self) -> bool {
        if self.members.is_empty() {
            return false;
        }
        self.members.clear();
        self.ids.clear();
        self.targets.clear();
        self.unresolved.clear();
        self.retained_bytes = 0;
        self.revision += 1;
        true
    }

    fn remove(&mut self, index: usize) {
        let removed = self.members.remove(index);
        self.ids.remove(&removed.id);
        self.targets.remove(&TargetIdentity(removed.clone()));
        self.unresolved.remove(&removed.id);
        self.retained_bytes -= removed.retained_bytes();
        for (offset, member) in self.members[index..].iter().enumerate() {
            *self.ids.get_mut(&member.id).expect("retained member key") = index + offset;
            *self
                .targets
                .get_mut(&TargetIdentity(member.clone()))
                .expect("retained target key") = index + offset;
        }
        self.revision += 1;
    }

    fn append(&mut self, candidate: Arc<Candidate>) {
        self.ids.insert(candidate.id.clone(), self.members.len());
        self.targets
            .insert(TargetIdentity(candidate.clone()), self.members.len());
        self.members.push(candidate);
    }
}

#[cfg(test)]
mod tests {
    use super::super::window::{FrameId, WindowId};
    use super::*;

    fn file(producer: &'static str, key: &[u8], path: &str) -> Arc<Candidate> {
        Arc::new(Candidate {
            id: CandidateId {
                producer,
                key: Arc::from(key),
            },
            target: Target::File(PathBuf::from(path)),
            label: path.to_owned(),
        })
    }

    fn location(key: &[u8], byte: usize, stamp: crate::resource::FileStamp) -> Arc<Candidate> {
        Arc::new(Candidate {
            id: CandidateId {
                producer: "test/search",
                key: Arc::from(key),
            },
            target: Target::Location {
                path: PathBuf::from("/one"),
                hint: SourceHint { byte, stamp },
            },
            label: "location".to_owned(),
        })
    }

    /// Two real files of different size, whose stamps differ.
    fn proof_files() -> crate::test_fixtures::FixtureDir {
        crate::test_fixtures::FixtureDir::new(&[
            crate::test_fixtures::fixture!("Cargo.toml"),
            crate::test_fixtures::fixture!("src/main.rs"),
        ])
    }

    fn stamp(files: &crate::test_fixtures::FixtureDir, path: &str) -> crate::resource::FileStamp {
        crate::resource::FileStamp::from_metadata(
            &std::fs::metadata(files.path().join(path)).unwrap(),
        )
    }

    #[test]
    fn preview_locations_keep_literal_proof_and_raw_lookup_spelling() {
        let text = "a\té\r\nnext\n";
        let fixture = crate::test_fixtures::FixtureDir::new(&[("source", text.as_bytes())]);
        let loaded_path = fixture.path().join("source");
        let resource =
            crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, &loaded_path);
        let position =
            crate::position::LiteralPosition::new(&resource, 4, crate::document::Affinity::Before)
                .unwrap();
        let lookup = fixture.path().join("alias/../source");
        let candidate = Candidate::from_literal(&lookup, &position).unwrap();
        assert_eq!(candidate.id.producer, "core/picker-mode");
        assert_eq!(candidate.target.path().as_os_str(), lookup.as_os_str());
        let Target::Location { hint, .. } = &candidate.target else {
            panic!("literal preview must produce a location");
        };
        assert_eq!(hint.byte, 4);
        assert_eq!(Some(&hint.stamp), resource.file_stamp.as_ref());
        assert!(candidate.label.ends_with(":1:4"));

        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        assert!(session.collect(candidate.clone()).unwrap());
        let mut alias = (*candidate).clone();
        alias.id.producer = "test/search";
        alias.id.key = Arc::from(b"opaque-search-key".as_slice());
        assert!(!session.collect(Arc::new(alias)).unwrap());
        assert!(!session.collect(candidate).unwrap());
        let second =
            crate::position::LiteralPosition::new(&resource, 6, crate::document::Affinity::Before)
                .unwrap();
        assert!(session
            .collect(Candidate::from_literal(&lookup, &second).unwrap())
            .unwrap());
        assert_eq!(session.members().len(), 2);
    }

    #[test]
    fn preview_locations_refuse_unstamped_and_pinned_snapshots() {
        let fixture = crate::test_fixtures::FixtureDir::new(&[("source", b"text")]);
        let path = fixture.path().join("source");
        for resource in [
            crate::resource::ResourceData::new(b"text".to_vec(), None),
            crate::resource::ResourceData::from_file(
                b"text".to_vec(),
                Some("HEAD".to_owned()),
                &path,
            ),
        ] {
            let position = crate::position::LiteralPosition::new(
                &resource,
                0,
                crate::document::Affinity::Before,
            )
            .unwrap();
            assert!(Candidate::from_literal(&path, &position).is_none());
        }
    }

    #[test]
    fn ordering_target_dedup_and_producer_keys() {
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        let one = file("one", b"key", "/one");
        let two = file("two", b"key", "/two");
        session.collect(one.clone()).unwrap();
        session.collect(two.clone()).unwrap();
        assert_eq!(session.members().len(), 2);
        assert!(!session.collect(file("bookmark", b"alias", "/one")).unwrap());
        session.toggle(file("bookmark", b"alias", "/one")).unwrap();
        assert_eq!(session.members().len(), 1);
        session.toggle(one.clone()).unwrap();
        session.toggle(one.clone()).unwrap();
        session.toggle(one.clone()).unwrap();
        assert_eq!(session.members()[0].target, two.target);
        assert_eq!(session.members()[1].target, one.target);
        assert_eq!(session.revision(), 6);
        assert_eq!(
            session.collect(file("one", b"key", "/other")),
            Err(SelectionError::ConflictingProof)
        );
    }

    #[test]
    fn raw_path_spellings_are_not_normalized() {
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        session
            .collect(file("files", b"plain", "/one/name"))
            .unwrap();
        session
            .collect(file("files", b"dot", "/one/./name"))
            .unwrap();
        session
            .collect(file("files", b"separator", "/one//name"))
            .unwrap();
        session
            .collect(file("files", b"parent", "/one/link/../name"))
            .unwrap();
        assert_eq!(session.members().len(), 4);
    }

    #[test]
    fn directory_identity_survives_query_labels_and_root_changes() {
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        let path = PathBuf::from("/project/nested");
        let initial = crate::directory::directory_candidate_for(path.clone(), "nested".to_owned());
        session.toggle(initial.clone()).unwrap();
        let filtered =
            crate::directory::directory_candidate_for(path.clone(), "project/nested".to_owned());
        assert_eq!(initial.id, filtered.id);
        assert!(session.contains(&filtered.id));
        let sibling = crate::directory::directory_candidate_for(
            PathBuf::from("/project/other"),
            "other".to_owned(),
        );
        session.collect(sibling).unwrap();
        assert_eq!(session.members().len(), 2);
        session.toggle(filtered).unwrap();
        assert_eq!(session.members().len(), 1);
        assert_eq!(
            session.members()[0].target.path(),
            Path::new("/project/other")
        );
        assert!(!session.contains_target(&Target::Directory(path.clone())));
        session
            .collect(file("files", b"same-path", "/project/other"))
            .unwrap();
        assert_eq!(session.members().len(), 2);
    }

    #[test]
    fn invalid_utf8_lookup_paths_remain_distinct() {
        use std::os::unix::ffi::OsStringExt;
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        for byte in [0xfe, 0xff] {
            session
                .collect(Arc::new(Candidate {
                    id: CandidateId {
                        producer: "test/raw",
                        key: Arc::from([byte]),
                    },
                    target: Target::File(PathBuf::from(std::ffi::OsString::from_vec(vec![
                        b'/', byte,
                    ]))),
                    label: "same replacement label".to_owned(),
                }))
                .unwrap();
        }
        assert_eq!(session.members().len(), 2);
    }

    #[test]
    fn files_locations_and_stale_proof_remain_distinct() {
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        let files = proof_files();
        let first = location(b"first", 0, stamp(&files, "Cargo.toml"));
        let second = location(b"second", 10, stamp(&files, "Cargo.toml"));
        session.collect(file("files", b"one", "/one")).unwrap();
        session.collect(first.clone()).unwrap();
        session.collect(second).unwrap();
        let changed = location(b"new-proof", 0, stamp(&files, "src/main.rs"));
        assert_eq!(
            session.collect(changed),
            Err(SelectionError::ConflictingProof)
        );
        assert_eq!(session.members().len(), 3);
        assert_eq!(session.members()[1].target, first.target);
        assert_eq!(first.target.file(), Target::File(PathBuf::from("/one")));
    }

    #[test]
    fn rejected_single_additions_leave_collection_unchanged() {
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        session.limits.entries = 2;
        let one = file("files", b"one", "/one");
        session.collect(one.clone()).unwrap();
        session.limits.bytes = one.retained_bytes() + 1;
        assert_eq!(
            session.collect(file("files", b"two", "/two")),
            Err(SelectionError::ByteLimit)
        );
        assert_eq!(session.members().len(), 1);
        assert_eq!(session.revision(), 1);
        session.limits.bytes = usize::MAX;
        session.collect(file("files", b"two", "/two")).unwrap();
        assert_eq!(
            session.collect(file("files", b"three", "/three")),
            Err(SelectionError::EntryLimit)
        );
        assert_eq!(session.members().len(), 2);
        assert_eq!(session.revision(), 2);
        assert!(!session.collect(one.clone()).unwrap());
        session.toggle(one).unwrap();
        assert!(session.collect(file("files", b"three", "/three")).unwrap());
        assert_eq!(session.members().len(), 2);
    }

    #[test]
    fn immutable_snapshots_and_owner_survive_validation_invalidation() {
        let owner = WindowRef {
            frame: FrameId(3),
            window: WindowId::at(2),
        };
        let mut session = SelectionSession::new(owner);
        let candidate = file("files", b"one", "/one");
        session.collect(candidate.clone()).unwrap();
        let before = session.snapshot();
        assert_eq!(before.owner, owner);
        assert_eq!(before.session_id, session.id());
        assert_eq!(before.revision, 1);
        assert!(before.contains(&candidate.id));
        assert!(before.contains_target(&candidate.target));
        assert_eq!(session.owner(), owner);
        assert!(session.invalidate_validation());
        assert!(!session.invalidate_validation());
        assert!(session.unresolved(&candidate.id));
        assert!(before.unresolved.is_empty());
        assert_eq!(session.members()[0].target, candidate.target);
        assert!(session.clear());
        assert!(!session.clear());
        assert_eq!(session.revision(), 3);
        assert_eq!(before.members.len(), 1);
        let other = SelectionSession::new(WindowRef::PRIMARY);
        assert_ne!(session.id(), other.id());
        assert!(other.members().is_empty());
    }

    #[test]
    fn warmed_membership_does_not_allocate() {
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        let candidate = file("files", b"one", "/one");
        session.collect(candidate.clone()).unwrap();
        let missing = CandidateId {
            producer: "files",
            key: Arc::from(&b"missing"[..]),
        };
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(session.contains(&candidate.id));
                assert!(session.contains_target(&candidate.target));
                assert!(!session.contains(&missing));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn warmed_single_toggle_reuses_collection_storage() {
        let mut session = SelectionSession::new(WindowRef::PRIMARY);
        let candidate = file("files", b"one", "/one");
        session.collect(candidate.clone()).unwrap();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(session.toggle(candidate.clone()).unwrap());
                assert!(session.toggle(candidate.clone()).unwrap());
                assert!(!session.collect(candidate.clone()).unwrap());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(session.members().len(), 1);
    }

    #[test]
    fn hashed_target_membership_retains_exact_proofs_and_raw_spelling() {
        let files = proof_files();
        let first = location(b"first", 0, stamp(&files, "Cargo.toml"));
        let changed = location(b"changed", 0, stamp(&files, "src/main.rs"));
        let plain = file("files", b"plain", "/one/name");
        let dotted = file("files", b"dot", "/one/./name");
        let targets: HashSet<&Target> = [&first.target, &plain.target].into_iter().collect();
        assert!(targets.contains(&first.target));
        assert!(!targets.contains(&changed.target));
        assert!(!targets.contains(&dotted.target));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                assert!(targets.contains(&first.target));
                assert!(!targets.contains(&changed.target));
            }
        });
        assert_eq!(allocations, 0);
    }
}
