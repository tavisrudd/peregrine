//! Cold formatting shared by interaction details and existing frame outliers.
use crate::event_trace::{InputWait, InputWaitPath, ProcessingBits};
use crate::org_node::OrgText;

fn mask_names(mask: u64) -> String {
    let mut names = Vec::new();
    let mut named = 0;
    for &(bit, name) in super::frame_state::OPTIONAL_WORK_NAMES {
        if mask & u64::from(bit) != 0 {
            names.push(name);
            named |= u64::from(bit);
        }
    }
    for &(bit, name) in crate::wake::WORKER_BIT_NAMES {
        if mask & bit != 0 && named & bit == 0 {
            names.push(name);
            named |= bit;
        }
    }
    let mut text = if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    };
    if mask & !named != 0 {
        text.push_str(&format!("; unknown bits {:#x}", mask & !named));
    }
    text
}

pub(super) fn rows(wait: &InputWait, work: Option<ProcessingBits>) -> Vec<Vec<OrgText>> {
    let path = match wait.path {
        InputWaitPath::Queued => "already queued".to_owned(),
        InputWaitPath::Direct => "direct terminal/kernel".to_owned(),
        InputWaitPath::Monitored => "monitored MWAITX slice".to_owned(),
        InputWaitPath::Recheck => "post-arm recheck; MWAITX skipped".to_owned(),
        InputWaitPath::Expired => "kernel: activity window expired".to_owned(),
        InputWaitPath::Uncovered(owner) => format!("kernel: uncovered {owner}"),
        InputWaitPath::Unavailable => "kernel: hardware unavailable or hint disabled".to_owned(),
    };
    let ended = match wait.ended {
        crate::event_trace::WaitEnd::None => "unavailable (no observed idle boundary)",
        crate::event_trace::WaitEnd::Store => "store to monitored line observed",
        crate::event_trace::WaitEnd::SliceTimeout => "slice timeout",
        crate::event_trace::WaitEnd::Spurious => "spurious / early return",
        crate::event_trace::WaitEnd::Recheck => "post-arm readiness recheck",
        crate::event_trace::WaitEnd::KernelWake => "kernel wake",
        crate::event_trace::WaitEnd::KernelTimeout => "kernel timeout",
    };
    let row = |label: &str, value: String| vec![OrgText::from(label), OrgText::from(value)];
    let mut rows = vec![
        row("Wait before admission", path),
        row("Wait ended", ended.to_owned()),
        row(
            "UI core / placement",
            format!(
                "{} / {}",
                wait.cpu
                    .map_or_else(|| "unavailable".to_owned(), |cpu| cpu.to_string()),
                wait.placement
            ),
        ),
        row(
            "Monitored slices",
            format!(
                "{}; store {}, timeout {}, spurious {}, post-arm recheck {}",
                wait.monitored, wait.store, wait.timeout, wait.spurious, wait.recheck
            ),
        ),
        row(
            "Kernel waits",
            format!(
                "expired {}, uncovered {}, unavailable {}",
                wait.kernel_expired, wait.kernel_uncovered, wait.kernel_unavailable
            ),
        ),
        row(
            "Worker mask taken at collection",
            mask_names(wait.worker_bits),
        ),
        row(
            "Notification generation",
            wait.notification_generation.to_string(),
        ),
    ];
    for (name, before, after) in [
        ("Queue: read → publish", wait.read_ns, wait.publish_ns),
        (
            "Queue: publish → doorbell",
            wait.publish_ns,
            wait.publish_ns,
        ),
        ("Queue: doorbell → UI wake", wait.publish_ns, wait.wake_ns),
        (
            "Queue: UI wake → admission",
            wait.wake_ns,
            wait.admission_ns,
        ),
        ("Queue: read → admission", wait.read_ns, wait.admission_ns),
    ] {
        let elapsed = before
            .zip(after)
            .and_then(|(before, after)| after.checked_sub(before));
        rows.push(vec![
            name.into(),
            elapsed
                .map_or_else(
                    || "unavailable (no matching boundary)".to_owned(),
                    |ns| {
                        if ns < 1000 {
                            format!("{ns} ns")
                        } else {
                            super::interaction_statistics::format_us(ns / 1000)
                        }
                    },
                )
                .into(),
        ]);
    }
    for (name, bits) in [
        ("Pending at admission", work.map(|work| work.pending)),
        ("Armed by this event", work.map(|work| work.armed)),
        ("Collected in this pass", work.map(|work| work.collected)),
    ] {
        rows.push(vec![
            name.into(),
            bits.map_or_else(|| "unavailable".to_owned(), mask_names)
                .into(),
        ]);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_rows_name_masks_and_keep_missing_boundaries_unknown() {
        let wait = InputWait {
            path: InputWaitPath::Uncovered("attached windows"),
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
            "uncovered attached windows",
            "mode results",
            "source demand",
            "source results, collector results",
            "unavailable (no matching boundary)",
            "3 / unpinned",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
    }
}
