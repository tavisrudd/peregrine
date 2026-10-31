use super::*;

#[test]
fn selection_skips_duplicate_unretained_identity() {
    let (tree, facts, directory, file) = super::super::tests::duplicate_name_fixture();
    let mut retained = vec![false; facts.len()];
    retained[file] = true;
    assert!(!retained[directory]);
    assert_eq!(
        selected_entry(
            &facts,
            &tree.0.join("same.rs"),
            &retained,
            &WorkerPermit::for_test()
        )
        .unwrap(),
        Some(file)
    );
}

#[test]
fn selection_tries_duplicate_directory_branches() {
    let tree = super::super::tests::Tree::new();
    tree.file("a-dir/other.txt");
    tree.file("b-dir/target.txt");
    let permit = WorkerPermit::for_test();
    let mut facts = Facts::scan(
        &tree.0,
        super::super::Policy::default(),
        super::super::Limits::default(),
        &permit,
    )
    .unwrap();
    let directories: Vec<_> = facts.nodes[0].children().collect();
    let first = directories[0];
    let second = directories[1];
    facts.nodes[second].name = facts.nodes[first].name.clone();
    facts.nodes[second].label = facts.nodes[first].label.clone();
    let target = facts.nodes[second].children().next().unwrap();
    let retained = vec![true; facts.len()];
    assert_eq!(
        selected_entry(&facts, &tree.0.join("a-dir/target.txt"), &retained, &permit).unwrap(),
        Some(target)
    );

    // Both branches now resolve the same path, but the second branch's leaf
    // precedes the first branch's leaf in node order, as staged discovery can.
    let earlier = facts.nodes[first].children().next().unwrap();
    facts.nodes[earlier].name = facts.nodes[target].name.clone();
    facts.nodes[earlier].label = facts.nodes[target].label.clone();
    facts.nodes[first].set_children(target..target + 1);
    facts.nodes[second].set_children(earlier..earlier + 1);
    facts.nodes[earlier].parent = second as u32;
    facts.nodes[target].parent = first as u32;
    assert_eq!(
        selected_entry(&facts, &tree.0.join("a-dir/target.txt"), &retained, &permit).unwrap(),
        Some(earlier.min(target))
    );
}

#[test]
fn selection_lookup_descends_without_allocating_for_other_entries() {
    for count in [200, 400] {
        let tree = super::super::tests::Tree::new();
        for index in 0..count {
            tree.file(&format!("a-unrelated/item-{index:03}.txt"));
        }
        tree.file("z-target/selected.txt");
        let permit = WorkerPermit::for_test();
        let facts = Facts::scan(
            &tree.0,
            super::super::Policy::default(),
            super::super::Limits::default(),
            &permit,
        )
        .unwrap();
        let path = tree.0.join("z-target/selected.txt");
        let mut retained = vec![true; facts.len()];
        super::super::PATH_LOOKUP_VISITS.with(|visits| visits.set(0));
        let (selected, allocations) = crate::alloc_count::count_allocations(|| {
            selected_entry(&facts, &path, &retained, &permit).unwrap()
        });
        let visits = super::super::PATH_LOOKUP_VISITS.with(|visits| visits.get());
        assert!(visits <= 3, "lookup inspected {visits} entries");
        let entry = selected.unwrap();
        assert_eq!(facts.path(entry), path);
        assert_eq!(allocations, 0);
        retained[entry] = false;
        assert_eq!(
            selected_entry(&facts, &path, &retained, &permit).unwrap(),
            None
        );
        assert_eq!(
            selected_entry(&facts, &tree.0, &retained, &permit).unwrap(),
            Some(0)
        );
        assert_eq!(
            selected_entry(&facts, &tree.0.join("missing"), &retained, &permit).unwrap(),
            None
        );
        assert_eq!(
            selected_entry(&facts, &tree.0.join("../outside"), &retained, &permit).unwrap(),
            None
        );
    }
}
