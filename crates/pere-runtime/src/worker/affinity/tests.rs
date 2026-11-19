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
                capacity: None,
            }
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn isolated(case: &str, work: impl FnOnce()) {
    if std::env::var("PERE_AFFINITY_TEST_CASE").as_deref() == Ok(case) {
        work();
    } else {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", case, "--nocapture"])
            .env("PERE_AFFINITY_TEST_CASE", case)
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
            super::super::spawn_dedicated("pere-affinity-test", move || {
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
            plan.apply_ui(PlacedThread::current(), |_| {}).unwrap();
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
    assert_eq!(UiAffinity::plan(&cpus, &CpuMask(vec![1, 5, 30])), None);
}

#[cfg(target_os = "linux")]
#[test]
fn failed_placement_retains_the_inherited_mask() {
    isolated(
        "worker::affinity::tests::failed_placement_retains_the_inherited_mask",
        || {
            let inherited = CpuMask::current().unwrap();
            inherited.set().unwrap();
            let (result, allocations) = pere_test_support::count_allocations(|| inherited.set());
            result.unwrap();
            assert_eq!(allocations, 0);
            let invalid = CpuMask(vec![libc::CPU_SETSIZE as u32]);
            assert!(invalid.apply_or_restore(&inherited).is_err());
            assert_eq!(CpuMask::current().unwrap(), inherited);
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn oversized_masks_are_rejected_without_calling_cpu_set() {
    assert!(CpuMask(vec![libc::CPU_SETSIZE as u32]).apply().is_err());
}

#[test]
fn a_heterogeneous_host_confines_the_pool_to_its_slower_cores() {
    // The Ryzen AI 9 HX 370 shape: four fast cores and eight dense ones.
    let mask = pool_mask(&machine(12, 4), &CpuMask((0..24).collect())).unwrap();
    let expected: Vec<u32> = (4..12).chain(16..24).collect();
    assert_eq!(mask, expected);
}

#[test]
fn a_uniform_host_keeps_the_first_physical_core_free() {
    let mask = pool_mask(&machine(8, 8), &CpuMask((0..16).collect())).unwrap();
    let expected: Vec<u32> = (1..8).chain(9..16).collect();
    assert_eq!(mask, expected);
}

#[test]
fn small_or_unreadable_hosts_get_no_plan() {
    assert_eq!(pool_mask(&machine(3, 3), &CpuMask((0..6).collect())), None);
    assert_eq!(pool_mask(&[], &CpuMask(vec![])), None);
    // Only one slow logical CPU is left for the pool.
    let mut lopsided = machine(4, 4);
    lopsided.truncate(5);
    lopsided[4].max_khz = 3_000_000;
    assert_eq!(pool_mask(&lopsided, &CpuMask((0..5).collect())), None);
}

#[test]
fn preferred_core_frequencies_share_the_fast_class() {
    let mut cpus = machine(6, 3);
    for cpu in &mut cpus {
        if cpu.core.1 == 0 {
            cpu.max_khz = 5_200_000;
        } else if cpu.core.1 < 3 {
            cpu.max_khz = 5_000_000;
        }
    }
    let inherited = CpuMask((0..12).collect());
    let plan = UiAffinity::plan(&cpus, &inherited).unwrap();
    assert_eq!(plan.ui.0, vec![0, 1, 2, 6, 7, 8]);
    assert_eq!(
        pool_mask(&cpus, &inherited).unwrap(),
        vec![3, 4, 5, 9, 10, 11]
    );
}

#[test]
fn pool_plan_stays_within_inherited_cpus() {
    let cpus = machine(6, 3);
    let inherited = CpuMask(vec![0, 1, 3, 4]);
    let pool = pool_mask(&cpus, &inherited).unwrap();
    assert!(pool.iter().all(|cpu| inherited.0.contains(cpu)));
}

#[test]
fn classification_uses_capacity_before_frequency_and_declines_ambiguity() {
    let mut cpus = machine(6, 3);
    for cpu in &mut cpus {
        cpu.capacity = Some(if cpu.core.1 < 3 { 1024 } else { 512 });
        cpu.max_khz = if cpu.core.1 < 3 { 3_000_000 } else { 5_000_000 };
        if cpu.core.1 == 5 {
            cpu.core.0 = 1;
        }
    }
    let inherited = CpuMask((0..12).collect());
    assert_eq!(
        UiAffinity::plan(&cpus, &inherited).unwrap().ui.0,
        vec![0, 1, 2, 6, 7, 8]
    );
    for cpu in &mut cpus {
        cpu.capacity = Some(1024);
    }
    assert_eq!(classify(&cpus), Some(Classes::Uniform));
    assert!(UiAffinity::plan(&cpus, &inherited).is_none());
    for cpu in &mut cpus {
        cpu.capacity = None;
        cpu.max_khz = 3_000_000 + u64::from(cpu.core.1 % 3) * 1_000_000;
    }
    assert_eq!(classify(&cpus), None); // Equal adjacent gaps.
    cpus[0].max_khz = 0;
    assert_eq!(classify(&cpus), None);
    cpus = machine(6, 3);
    cpus[0].capacity = Some(1024); // Partial capacity falls back to frequency.
    std::assert_matches!(classify(&cpus), Some(Classes::Split(_)));
    cpus[6].max_khz = 3_000_000; // Siblings cannot cross classes.
    assert_eq!(classify(&cpus), None);
}

#[test]
fn topology_reader_rejects_missing_online_core_facts() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("online"), "0").unwrap();
    let cpu = root.path().join("cpu0");
    std::fs::create_dir_all(cpu.join("topology")).unwrap();
    std::fs::write(cpu.join("topology/physical_package_id"), "0").unwrap();
    assert!(read_topology_at(root.path()).is_err());
    std::fs::write(cpu.join("topology/core_id"), "0").unwrap();
    assert_eq!(read_topology_at(root.path()).unwrap().len(), 1);
    let offline = root.path().join("cpu1");
    std::fs::create_dir(&offline).unwrap();
    std::fs::write(offline.join("online"), "0").unwrap();
    assert_eq!(read_topology_at(root.path()).unwrap().len(), 1);
    std::fs::write(offline.join("online"), "1").unwrap();
    std::fs::write(root.path().join("online"), "0-1").unwrap();
    assert!(read_topology_at(root.path()).is_err());
    std::fs::write(offline.join("online"), "0").unwrap();
    assert!(read_topology_at(root.path()).is_err()); // Global and per-CPU lists disagree.
    std::fs::write(root.path().join("online"), "0").unwrap();
    std::fs::create_dir(root.path().join("cpu999999999999999999999")).unwrap();
    assert!(read_topology_at(root.path()).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn pool_application_respects_a_narrower_thread_mask() {
    isolated(
        "worker::affinity::tests::pool_application_respects_a_narrower_thread_mask",
        || {
            let original = CpuMask::current().unwrap();
            if original.0.len() < 4 {
                return;
            }
            let inherited = CpuMask(original.0[..3].to_vec());
            inherited.apply().unwrap();
            POOL_PLAN
                .set(Ok(PoolCapture {
                    cpus: Vec::new(),
                    inherited: inherited.clone(),
                    mask: Some(original.0[1..4].to_vec()),
                }))
                .unwrap();
            apply_to_pool_thread();
            assert_eq!(
                CpuMask::current().unwrap(),
                CpuMask(inherited.0[1..].to_vec())
            );
        },
    );
}

#[cfg(target_os = "linux")]
#[test]
fn captured_pool_plan_survives_ui_startup_with_restricted_mask() {
    isolated(
        "worker::affinity::tests::captured_pool_plan_survives_ui_startup_with_restricted_mask",
        || {
            let original = CpuMask::current().unwrap();
            if original.0.len() < 8 {
                return;
            }
            let inherited = CpuMask(original.0[..8].to_vec());
            inherited.apply().unwrap();
            let mut cpus = machine(4, 2);
            for (cpu, id) in cpus.iter_mut().zip(&original.0) {
                cpu.cpu = *id;
            }
            capture_pool_with(true, || Ok((cpus.clone(), inherited.clone()))).unwrap();
            let plan = UiAffinity::plan(&cpus, &inherited).unwrap();
            plan.apply_ui(PlacedThread::current(), |_| {}).unwrap();
            let job = super::super::WorkerJob::spawn("Affinity restricted pool", |_| {
                CpuMask::current().map_err(|error| error.to_string())
            });
            let effective = job.wait_result().unwrap();
            assert_eq!(effective, plan.collector);
            assert!(effective.0.iter().all(|id| inherited.0.contains(id)));
            assert_eq!(CpuMask::current().unwrap(), plan.ui);
        },
    );
}

/// Placement resolves off the UI thread: narrowing names the UI thread by id
/// and leaves the resolving thread's own mask alone.
#[cfg(target_os = "linux")]
#[test]
fn apply_ui_narrows_another_thread_by_id() {
    isolated(
        "worker::affinity::tests::apply_ui_narrows_another_thread_by_id",
        || {
            let inherited = CpuMask::current().unwrap();
            if inherited.0.len() < 2 {
                return;
            }
            let (send_id, receive_id) = std::sync::mpsc::channel();
            let (send_go, receive_go) = std::sync::mpsc::channel::<()>();
            let ui = std::thread::spawn(move || {
                send_id.send(PlacedThread::current()).unwrap();
                receive_go.recv().unwrap();
                CpuMask::current().unwrap()
            });
            let thread = receive_id.recv().unwrap();
            let plan = UiAffinity {
                ui: CpuMask(vec![inherited.0[0]]),
                collector: CpuMask(inherited.0[1..].to_vec()),
                inherited: inherited.clone(),
            };
            plan.apply_ui(thread, |_| {}).unwrap();
            send_go.send(()).unwrap();
            assert_eq!(ui.join().unwrap(), plan.ui);
            assert_eq!(CpuMask::current().unwrap(), inherited);
            assert_eq!(
                super::super::pool::startup_affinity().unwrap().mask,
                inherited
            );
        },
    );
}
