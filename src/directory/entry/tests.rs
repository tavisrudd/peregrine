//! A projection's late link-kind resolution also controls collection.
use super::*;
use crate::directory::tests::link_fixture;

#[test]
fn late_link_resolution_keeps_broken_links_out_of_file_selection() {
    let (tree, _) = link_fixture();
    let facts = tree.facts();
    let permit = WorkerPermit::for_test();
    let mut summary = facts.summary("", 40, None, &permit).unwrap();
    for row in &mut summary.rows {
        row.link = None;
    }
    let projection = project_directory(&facts, summary, None, &permit).unwrap();
    for (name, collects) in [("dangling", false), ("readme-link.md", true)] {
        let row = projection
            .rows
            .iter()
            .find(|row| {
                row.target
                    .as_ref()
                    .is_some_and(|target| target.0 == tree.0.join(name))
            })
            .expect("the link remains navigable");
        assert_eq!(matches!(row.selects, RowSelects::File), collects, "{name}");
    }
}
