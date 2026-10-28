use super::*;
#[test]
fn shared_rows_name_masks_and_keep_missing_boundaries_unknown() {
    let wait = InputWait {
        path: InputWaitPath::Query,
        read_ns: Some(10),
        publish_ns: Some(20),
        admission_ns: Some(40),
        cpu: Some(3),
        placement: "unpinned",
        worker_bits: crate::wake::MODE_RESULTS,
        ..Default::default()
    };
    let table = rows(
        &wait,
        Some(ProcessingBits {
            pending: crate::wake::MODE_RESULTS,
            armed: u64::from(super::super::frame_state::SOURCE_DEMAND_DIRTY),
            collected: crate::wake::SOURCE_RESULTS | crate::wake::COLLECTOR_RESULTS,
        }),
    );
    let text = table
        .iter()
        .flat_map(|row| row.iter().map(OrgText::plain))
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "kernel: cursor query",
        "mode results",
        "source demand",
        "source results, collector results",
        "unavailable (no matching boundary)",
        "3 / unpinned",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
}
