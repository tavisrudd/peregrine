use super::*;
use std::path::PathBuf;

impl Captured {
    /// Facts with nothing captured, for tests that exercise the collection.
    pub(crate) fn bare() -> Self {
        Self {
            line_column: None,
            buffer: String::new(),
            mode: &crate::mode::DIRECTORY_MODE,
            outline_path: Vec::new(),
            entry_id: None,
            context: String::new(),
        }
    }
}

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
        crate::test_fixtures::fixture!("src/lib.rs"),
    ])
}

fn stamp(files: &crate::test_fixtures::FixtureDir, path: &str) -> crate::resource::FileStamp {
    crate::resource::FileStamp::from_metadata(&std::fs::metadata(files.path().join(path)).unwrap())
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

    let mut session = SelectionSession::new();
    assert!(
        session
            .collect(candidate.clone(), Captured::bare())
            .unwrap()
    );
    let mut alias = (*candidate).clone();
    alias.id.producer = "test/search";
    alias.id.key = Arc::from(b"opaque-search-key".as_slice());
    assert!(!session.collect(Arc::new(alias), Captured::bare()).unwrap());
    assert!(!session.collect(candidate, Captured::bare()).unwrap());
    let second =
        crate::position::LiteralPosition::new(&resource, 6, crate::document::Affinity::Before)
            .unwrap();
    assert!(
        session
            .collect(
                Candidate::from_literal(&lookup, &second).unwrap(),
                Captured::bare()
            )
            .unwrap()
    );
    assert_eq!(session.members().len(), 2);
}

#[test]
fn preview_locations_refuse_unstamped_and_pinned_snapshots() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("source", b"text")]);
    let path = fixture.path().join("source");
    for resource in [
        crate::resource::ResourceData::new(b"text".to_vec(), None),
        crate::resource::ResourceData::from_file(b"text".to_vec(), Some("HEAD".to_owned()), &path),
    ] {
        let position =
            crate::position::LiteralPosition::new(&resource, 0, crate::document::Affinity::Before)
                .unwrap();
        assert!(Candidate::from_literal(&path, &position).is_none());
    }
}

#[test]
fn ordering_target_dedup_and_producer_keys() {
    let mut session = SelectionSession::new();
    let one = file("one", b"key", "/one");
    let two = file("two", b"key", "/two");
    session.collect(one.clone(), Captured::bare()).unwrap();
    session.collect(two.clone(), Captured::bare()).unwrap();
    assert_eq!(session.members().len(), 2);
    assert!(
        !session
            .collect(file("bookmark", b"alias", "/one"), Captured::bare())
            .unwrap()
    );
    session
        .toggle(file("bookmark", b"alias", "/one"), Captured::bare())
        .unwrap();
    assert_eq!(session.members().len(), 1);
    session.toggle(one.clone(), Captured::bare()).unwrap();
    session.toggle(one.clone(), Captured::bare()).unwrap();
    session.toggle(one.clone(), Captured::bare()).unwrap();
    assert_eq!(session.members()[0].target, two.target);
    assert_eq!(session.members()[1].target, one.target);
    assert_eq!(session.revision(), 6);
    assert_eq!(
        session.collect(file("one", b"key", "/other"), Captured::bare()),
        Err(SelectionError::ConflictingProof)
    );
}

/// Moving a member swaps it with its neighbour in the selection order and
/// bumps the revision; the ends and an unknown key change nothing. The key
/// and target indexes follow, so later lookups and removals still work.
#[test]
fn moving_a_member_swaps_it_with_its_neighbour() {
    let mut session = SelectionSession::new();
    let [one, two, three] =
        ["/one", "/two", "/three"].map(|path| file("test", path.as_bytes(), path));
    for member in [&one, &two, &three] {
        session.collect(member.clone(), Captured::bare()).unwrap();
    }
    let order = |session: &SelectionSession| {
        session
            .members()
            .iter()
            .map(|member| member.target.path().to_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let revision = session.revision();
    assert_eq!(session.move_id(&one.id, true), Moved::AtEnd);
    assert_eq!(session.move_id(&three.id, false), Moved::AtEnd);
    assert_eq!(
        session.move_id(&file("test", b"/none", "/none").id, true),
        Moved::Missing
    );
    assert_eq!(session.revision(), revision);

    assert_eq!(session.move_id(&three.id, true), Moved::To(1));
    assert_eq!(order(&session), ["/one", "/three", "/two"]);
    assert_eq!(session.revision(), revision + 1);
    assert_eq!(session.move_id(&one.id, false), Moved::To(1));
    assert_eq!(order(&session), ["/three", "/one", "/two"]);
    // The facts captured with each member move with it.
    let orders: Vec<_> = session
        .details()
        .iter()
        .map(|details| details.order)
        .collect();
    assert_eq!(orders, [2, 0, 1]);

    // The indexes follow: a duplicate is still refused, removal by key and
    // by target toggle still find the moved members.
    assert!(!session.collect(one.clone(), Captured::bare()).unwrap());
    assert!(session.remove_id(&one.id));
    assert_eq!(order(&session), ["/three", "/two"]);
    session
        .toggle(file("alias", b"x", "/three"), Captured::bare())
        .unwrap();
    assert_eq!(order(&session), ["/two"]);
}

#[test]
fn raw_path_spellings_are_not_normalized() {
    let mut session = SelectionSession::new();
    session
        .collect(file("files", b"plain", "/one/name"), Captured::bare())
        .unwrap();
    session
        .collect(file("files", b"dot", "/one/./name"), Captured::bare())
        .unwrap();
    session
        .collect(file("files", b"separator", "/one//name"), Captured::bare())
        .unwrap();
    session
        .collect(
            file("files", b"parent", "/one/link/../name"),
            Captured::bare(),
        )
        .unwrap();
    assert_eq!(session.members().len(), 4);
}

#[test]
fn directory_identity_survives_query_labels_and_root_changes() {
    let mut session = SelectionSession::new();
    let path = PathBuf::from("/project/nested");
    let initial = crate::directory::directory_candidate_for(path.clone(), "nested".to_owned());
    session.toggle(initial.clone(), Captured::bare()).unwrap();
    let filtered =
        crate::directory::directory_candidate_for(path.clone(), "project/nested".to_owned());
    assert_eq!(initial.id, filtered.id);
    assert!(session.contains(&filtered.id));
    let sibling = crate::directory::directory_candidate_for(
        PathBuf::from("/project/other"),
        "other".to_owned(),
    );
    session.collect(sibling, Captured::bare()).unwrap();
    assert_eq!(session.members().len(), 2);
    session.toggle(filtered, Captured::bare()).unwrap();
    assert_eq!(session.members().len(), 1);
    assert_eq!(
        session.members()[0].target.path(),
        Path::new("/project/other")
    );
    assert!(!session.contains_target(&Target::Directory(path.clone())));
    session
        .collect(
            file("files", b"same-path", "/project/other"),
            Captured::bare(),
        )
        .unwrap();
    assert_eq!(session.members().len(), 2);
}

#[test]
fn invalid_utf8_lookup_paths_remain_distinct() {
    use std::os::unix::ffi::OsStringExt;
    let mut session = SelectionSession::new();
    for byte in [0xfe, 0xff] {
        session
            .collect(
                Arc::new(Candidate {
                    id: CandidateId {
                        producer: "test/raw",
                        key: Arc::from([byte]),
                    },
                    target: Target::File(PathBuf::from(std::ffi::OsString::from_vec(vec![
                        b'/', byte,
                    ]))),
                    label: "same replacement label".to_owned(),
                }),
                Captured::bare(),
            )
            .unwrap();
    }
    assert_eq!(session.members().len(), 2);
}

#[test]
fn files_locations_and_stale_proof_remain_distinct() {
    let mut session = SelectionSession::new();
    let files = proof_files();
    let first = location(b"first", 0, stamp(&files, "Cargo.toml"));
    let second = location(b"second", 10, stamp(&files, "Cargo.toml"));
    session
        .collect(file("files", b"one", "/one"), Captured::bare())
        .unwrap();
    session.collect(first.clone(), Captured::bare()).unwrap();
    session.collect(second, Captured::bare()).unwrap();
    let changed = location(b"new-proof", 0, stamp(&files, "src/lib.rs"));
    assert_eq!(
        session.collect(changed, Captured::bare()),
        Err(SelectionError::ConflictingProof)
    );
    assert_eq!(session.members().len(), 3);
    assert_eq!(session.members()[1].target, first.target);
    assert_eq!(first.target.file(), Target::File(PathBuf::from("/one")));
}

#[test]
fn rejected_single_additions_leave_collection_unchanged() {
    let mut session = SelectionSession::new();
    session.limits.entries = 2;
    let one = file("files", b"one", "/one");
    session.collect(one.clone(), Captured::bare()).unwrap();
    session.limits.bytes = one.retained_bytes() + 1;
    assert_eq!(
        session.collect(file("files", b"two", "/two"), Captured::bare()),
        Err(SelectionError::ByteLimit)
    );
    assert_eq!(session.members().len(), 1);
    assert_eq!(session.revision(), 1);
    session.limits.bytes = usize::MAX;
    session
        .collect(file("files", b"two", "/two"), Captured::bare())
        .unwrap();
    assert_eq!(
        session.collect(file("files", b"three", "/three"), Captured::bare()),
        Err(SelectionError::EntryLimit)
    );
    assert_eq!(session.members().len(), 2);
    assert_eq!(session.revision(), 2);
    assert!(!session.collect(one.clone(), Captured::bare()).unwrap());
    session.toggle(one, Captured::bare()).unwrap();
    assert!(
        session
            .collect(file("files", b"three", "/three"), Captured::bare())
            .unwrap()
    );
    assert_eq!(session.members().len(), 2);
}

#[test]
fn immutable_snapshots_survive_validation_invalidation() {
    let mut session = SelectionSession::new();
    let candidate = file("files", b"one", "/one");
    session
        .collect(candidate.clone(), Captured::bare())
        .unwrap();
    let before = session.snapshot();
    assert_eq!(before.session_id, session.id());
    assert_eq!(before.revision, 1);
    assert!(before.contains(&candidate.id));
    assert!(before.contains_target(&candidate.target));
    assert!(session.invalidate_validation());
    assert!(!session.invalidate_validation());
    assert!(session.unresolved(&candidate.id));
    assert!(before.unresolved.is_empty());
    assert_eq!(session.members()[0].target, candidate.target);
    assert!(session.clear());
    assert!(!session.clear());
    assert_eq!(session.revision(), 3);
    assert_eq!(before.members.len(), 1);
    let other = SelectionSession::new();
    assert_ne!(session.id(), other.id());
    assert!(other.members().is_empty());
}

#[test]
fn warmed_membership_does_not_allocate() {
    let mut session = SelectionSession::new();
    let candidate = file("files", b"one", "/one");
    session
        .collect(candidate.clone(), Captured::bare())
        .unwrap();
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
    let mut session = SelectionSession::new();
    let candidate = file("files", b"one", "/one");
    session
        .collect(candidate.clone(), Captured::bare())
        .unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert!(session.toggle(candidate.clone(), Captured::bare()).unwrap());
            assert!(session.toggle(candidate.clone(), Captured::bare()).unwrap());
            assert!(
                !session
                    .collect(candidate.clone(), Captured::bare())
                    .unwrap()
            );
        }
    });
    // Each selection made allocates only its one shared record of facts.
    assert_eq!(allocations, 100);
    assert_eq!(session.members().len(), 1);
}

#[test]
fn hashed_target_membership_retains_exact_proofs_and_raw_spelling() {
    let files = proof_files();
    let first = location(b"first", 0, stamp(&files, "Cargo.toml"));
    let changed = location(b"changed", 0, stamp(&files, "src/lib.rs"));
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
