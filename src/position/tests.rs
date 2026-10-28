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
