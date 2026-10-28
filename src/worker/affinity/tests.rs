use super::*;

/// `physical` cores with two siblings each, CPUs numbered core-major
/// as Linux numbers them on most hosts: siblings are `n` and
/// `n + physical`. `fast` cores (the first ones) run at 5 GHz, the rest at 3.
fn machine(physical: u32, fast: u32) -> Vec<Cpu> {
    (0..physical * 2)
        .map(|cpu| {
            let core = cpu % physical;
            Cpu {
                cpu,
                core: (0, core),
                max_khz: if core < fast { 5_000_000 } else { 3_000_000 },
            }
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn isolated(case: &str, work: impl FnOnce()) {
    if std::env::var("OV_AFFINITY_TEST_CASE").as_deref() == Ok(case) {
        work();
    } else {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", case, "--nocapture"])
            .env("OV_AFFINITY_TEST_CASE", case)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn dedicated_threads_and_children_restore_startup_placement() {
    isolated(
        "worker::affinity::tests::dedicated_threads_and_children_restore_startup_placement",
        || {
            let inherited = CpuMask::current().unwrap();
            super::super::pool::preserve_startup_affinity(inherited.clone(), |_| {});
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let expected = status
                .lines()
                .find(|line| line.starts_with("Cpus_allowed_list:"))
                .unwrap();
            let mut ui = inherited.clone();
            ui.0.truncate(1);
            ui.apply().unwrap();
            let (send, receive) = std::sync::mpsc::channel();
            super::super::spawn_dedicated("ov-affinity-test", move || {
                send.send(CpuMask::current().unwrap()).unwrap();
            });
            assert_eq!(
                receive
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap(),
                inherited
            );
            let service = super::super::WorkerJob::spawn_service("Affinity test service", |_| {
                CpuMask::current().map_err(|error| error.to_string())
            });
            assert_eq!(service.wait_result().unwrap(), inherited);
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "cat /proc/self/status"]);
            super::super::restore_child_affinity(&mut command);
            let child = command.output().unwrap();
            assert!(child.status.success());
            let child_status = String::from_utf8(child.stdout).unwrap();
            assert_eq!(
                child_status
                    .lines()
                    .find(|line| line.starts_with("Cpus_allowed_list:"))
                    .unwrap(),
                expected
            );
            assert_eq!(CpuMask::current().unwrap(), ui);
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn apply_ui_preserves_placement_for_a_later_pool_thread() {
    isolated(
        "worker::affinity::tests::apply_ui_preserves_placement_for_a_later_pool_thread",
        || {
            let inherited = CpuMask::current().unwrap();
            if inherited.0.len() < 2 {
                // A single allowed CPU cannot demonstrate narrowing.
                return;
            }
            apply_to_pool_thread();
            let expected_worker = CpuMask::current().unwrap();
            inherited.apply().unwrap();
            let plan = UiAffinity {
                ui: CpuMask(vec![inherited.0[0]]),
                collector: CpuMask(inherited.0[1..].to_vec()),
                inherited: inherited.clone(),
            };
            // Exercise the real UI-to-pool startup wiring, with no direct
            // mutation of a pool's saved affinity field.
            plan.apply_ui(|_| {}).unwrap();
            assert_eq!(CpuMask::current().unwrap(), plan.ui);
            assert_eq!(
                super::super::pool::startup_affinity().unwrap().mask,
                inherited
            );
            let job = super::super::WorkerJob::spawn("Affinity startup wiring", |_| {
                CpuMask::current().map_err(|error| error.to_string())
            });
            assert_eq!(job.wait_result().unwrap(), expected_worker);
            assert_eq!(CpuMask::current().unwrap(), plan.ui);
        },
    );
}

#[test]
fn masks_use_compact_cpu_ranges() {
    for (cpus, expected) in [
        (vec![], "none"),
        (vec![4], "4"),
        (vec![0, 1, 2, 3, 12, 13, 14, 15], "0-3,12-15"),
        (vec![2, 3, 5, 7, 8], "2-3,5,7-8"),
        (vec![u32::MAX], "4294967295"),
    ] {
        assert_eq!(CpuMask(cpus).to_string(), expected);
    }
}

#[test]
fn hybrid_ui_and_collector_masks_include_every_sibling() {
    let plan = UiAffinity::plan(&machine(12, 4), &CpuMask((0..24).collect())).unwrap();
    assert_eq!(plan.ui.0, (0..4).chain(12..16).collect::<Vec<_>>());
    assert_eq!(plan.collector.0, (4..12).chain(16..24).collect::<Vec<_>>());
}

#[test]
fn ui_placement_requires_a_large_known_hybrid_topology() {
    assert_eq!(
        UiAffinity::plan(&machine(8, 8), &CpuMask((0..16).collect())),
        None
    );
    assert_eq!(
        UiAffinity::plan(&machine(3, 1), &CpuMask((0..6).collect())),
        None
    );
    assert_eq!(UiAffinity::plan(&[], &CpuMask(Vec::new())), None);
    let mut unknown = machine(12, 4);
    unknown[5].max_khz = 0;
    assert_eq!(
        UiAffinity::plan(&unknown, &CpuMask((0..24).collect())),
        None
    );
    for cpu in &mut unknown {
        cpu.max_khz = 0;
    }
    assert_eq!(
        UiAffinity::plan(&unknown, &CpuMask((0..24).collect())),
        None
    );
}

#[test]
fn ui_plan_intersects_the_inherited_mask() {
    let cpus = machine(12, 4);
    let inherited = CpuMask(vec![0, 2, 4, 7, 12, 16]);
    let plan = UiAffinity::plan(&cpus, &inherited).unwrap();
    assert_eq!(plan.ui, CpuMask(vec![0, 2, 12]));
    assert_eq!(plan.collector, CpuMask(vec![4, 7, 16]));
    assert_eq!(plan.inherited, inherited);
    // Slow-only, fast-only, entirely unknown and empty inherited masks
    // cannot supply two useful, disjoint placements.
    for inherited in [vec![4, 5, 6, 7], vec![0, 1, 12], vec![30, 31], vec![]] {
        assert_eq!(UiAffinity::plan(&cpus, &CpuMask(inherited)), None);
    }
    let partial = UiAffinity::plan(&cpus, &CpuMask(vec![1, 5, 30])).unwrap();
    assert_eq!(partial.ui, CpuMask(vec![1]));
    assert_eq!(partial.collector, CpuMask(vec![5]));
}

#[cfg(target_os = "linux")]
#[test]
fn failed_placement_retains_the_inherited_mask() {
    let inherited = CpuMask::current().unwrap();
    let invalid = CpuMask(vec![libc::CPU_SETSIZE as u32]);
    assert!(invalid.apply_or_restore(&inherited).is_err());
    assert_eq!(CpuMask::current().unwrap(), inherited);
}

#[cfg(target_os = "linux")]
#[test]
fn oversized_masks_are_rejected_without_calling_cpu_set() {
    assert!(CpuMask(vec![libc::CPU_SETSIZE as u32]).apply().is_err());
}

#[test]
fn a_heterogeneous_host_confines_the_pool_to_its_slower_cores() {
    // The Ryzen AI 9 HX 370 shape: four fast cores and eight dense ones.
    let mask = pool_mask(&machine(12, 4)).unwrap();
    let expected: Vec<u32> = (4..12).chain(16..24).collect();
    assert_eq!(mask, expected);
}

#[test]
fn a_uniform_host_keeps_the_first_physical_core_free() {
    let mask = pool_mask(&machine(8, 8)).unwrap();
    let expected: Vec<u32> = (1..8).chain(9..16).collect();
    assert_eq!(mask, expected);
}

#[test]
fn small_or_unreadable_hosts_get_no_plan() {
    assert_eq!(pool_mask(&machine(3, 3)), None);
    assert_eq!(pool_mask(&[]), None);
    // Only one slow logical CPU is left for the pool.
    let mut lopsided = machine(4, 4);
    lopsided.truncate(5);
    lopsided[4].max_khz = 3_000_000;
    assert_eq!(pool_mask(&lopsided), None);
}
