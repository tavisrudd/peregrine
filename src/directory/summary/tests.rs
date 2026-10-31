use super::*;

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
