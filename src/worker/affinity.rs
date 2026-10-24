//! Startup CPU placement, planned from the online sysfs topology.
//! Hybrid hosts keep UI work on the whole fast set and the collector on the
//! slower set. Pool placement remains independently opt-in.

use std::{
    fmt, io,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};

/// Below this many physical cores the plan leaves placement to the kernel.
const MIN_PHYSICAL_CORES: usize = 4;
/// A mask with fewer logical CPUs than this is not worth confining to.
const MIN_POOL_CPUS: usize = 2;

/// One online logical CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cpu {
    pub(super) cpu: u32,
    /// Package and core id: logical CPUs sharing it are SMT siblings.
    pub(super) core: (u32, u32),
    /// Peak frequency in kHz, 0 when unknown.
    pub(super) max_khz: u64,
}

/// The logical CPUs pool threads may run on, or None to leave them alone.
/// On a host whose cores differ in peak frequency, the slower cores; else
/// every core but the first physical one, siblings included.
pub(super) fn pool_mask(cpus: &[Cpu]) -> Option<Vec<u32>> {
    let mut cores: Vec<(u32, u32)> = cpus.iter().map(|cpu| cpu.core).collect();
    cores.sort_unstable();
    cores.dedup();
    if cores.len() < MIN_PHYSICAL_CORES {
        return None;
    }
    let fastest = cpus.iter().map(|cpu| cpu.max_khz).max()?;
    let slowest = cpus.iter().map(|cpu| cpu.max_khz).min()?;
    let mask: Vec<u32> = if fastest != slowest {
        cpus.iter()
            .filter(|cpu| cpu.max_khz < fastest)
            .map(|cpu| cpu.cpu)
            .collect()
    } else {
        cpus.iter()
            .filter(|cpu| cpu.core != cores[0])
            .map(|cpu| cpu.cpu)
            .collect()
    };
    (mask.len() >= MIN_POOL_CPUS).then_some(mask)
}

static POOL_PLAN: OnceLock<Option<Vec<u32>>> = OnceLock::new();

/// Resolve the opt-in policy before the viewer starts; pool creation reads no env.
pub(super) fn capture_pool(enabled: bool) {
    POOL_PLAN.get_or_init(|| {
        enabled
            .then(read_topology)
            .and_then(|cpus| pool_mask(&cpus))
    });
}

/// Confines a pool thread to the already captured plan, if enabled.
pub(super) fn apply_to_pool_thread() {
    if let Some(Some(mask)) = POOL_PLAN.get() {
        let _ = pin(mask);
    }
}

/// A calling-thread affinity mask. Applying it verifies the effective mask so
/// a cpuset restriction cannot silently turn a requested mask into another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CpuMask(pub(super) Vec<u32>);

impl fmt::Display for CpuMask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("none");
        }
        let mut cpus = self.0.iter().copied().peekable();
        let mut separator = "";
        while let Some(start) = cpus.next() {
            let mut end = start;
            while cpus
                .peek()
                .is_some_and(|next| end.checked_add(1) == Some(*next))
            {
                end = cpus.next().unwrap();
            }
            write!(f, "{separator}{start}")?;
            if end != start {
                write!(f, "-{end}")?;
            }
            separator = ",";
        }
        Ok(())
    }
}

impl CpuMask {
    /// The raw placement syscall, also safe in a post-fork pre_exec hook:
    /// no allocation, mask readback, locks or callbacks.
    pub(crate) fn set(&self) -> io::Result<()> {
        pin(&self.0)
    }

    pub(crate) fn apply(&self) -> io::Result<()> {
        self.set()?;
        if Self::current()? != *self {
            return Err(io::Error::other("CPU affinity was not applied exactly"));
        }
        Ok(())
    }

    /// Attempt placement, restoring the inherited mask if it fails or the
    /// kernel admits only part of the request. The caller reports the warning.
    pub(crate) fn apply_or_restore(&self, inherited: &Self) -> io::Result<()> {
        self.apply().inspect_err(|_| {
            let _ = pin(&inherited.0);
        })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn current() -> io::Result<Self> {
        // SAFETY: zeroed cpu_set_t is valid, and the pointer is writable.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: the buffer has the declared size; 0 names this thread.
        if unsafe { libc::sched_getaffinity(0, std::mem::size_of_val(&set), &mut set) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(
            (0..libc::CPU_SETSIZE as u32)
                .filter(|cpu| {
                    // SAFETY: the CPU index is within this initialized mask.
                    unsafe { libc::CPU_ISSET(*cpu as usize, &set) }
                })
                .collect(),
        ))
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn current() -> io::Result<Self> {
        Ok(Self(Vec::new()))
    }
}

/// Original worker placement and a shared, bounded runtime warning sink.
/// The pool owners retain this startup configuration; threads only borrow it
/// while restoring placement. A failed restoration never prevents their work.
#[derive(Debug)]
pub(super) struct StartupAffinity {
    pub(super) mask: CpuMask,
    report: fn(String),
    warned: AtomicBool,
}

impl StartupAffinity {
    pub(super) fn new(mask: CpuMask, report: fn(String)) -> Self {
        Self {
            mask,
            report,
            warned: AtomicBool::new(false),
        }
    }

    pub(super) fn restore(&self) {
        if let Err(error) = self.mask.apply() {
            if !self.warned.swap(true, Ordering::Relaxed) {
                (self.report)(format!(
                    "CPU affinity restoration: {error}; continuing with available CPUs"
                ));
            }
        }
    }
}

/// The two disjoint masks on a sufficiently large, fully known hybrid host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UiAffinity {
    pub(crate) ui: CpuMask,
    pub(crate) collector: CpuMask,
    pub(crate) inherited: CpuMask,
}

impl UiAffinity {
    fn plan(cpus: &[Cpu], inherited: &CpuMask) -> Option<Self> {
        let mut cores: Vec<_> = cpus.iter().map(|cpu| cpu.core).collect();
        cores.sort_unstable();
        cores.dedup();
        if cores.len() < MIN_PHYSICAL_CORES || cpus.iter().any(|cpu| cpu.max_khz == 0) {
            return None;
        }
        let fastest = cpus.iter().map(|cpu| cpu.max_khz).max()?;
        let ui: Vec<_> = cpus
            .iter()
            .filter(|cpu| cpu.max_khz == fastest && inherited.0.contains(&cpu.cpu))
            .map(|cpu| cpu.cpu)
            .collect();
        let collector: Vec<_> = cpus
            .iter()
            .filter(|cpu| cpu.max_khz < fastest && inherited.0.contains(&cpu.cpu))
            .map(|cpu| cpu.cpu)
            .collect();
        (!ui.is_empty() && !collector.is_empty() && ui != inherited.0).then_some(Self {
            ui: CpuMask(ui),
            collector: CpuMask(collector),
            inherited: inherited.clone(),
        })
    }

    /// Capture the setting and topology once before narrowing UI affinity.
    pub(crate) fn capture() -> io::Result<Option<Self>> {
        if !cfg!(target_os = "linux")
            || std::env::var_os("OV_UI_AFFINITY").as_deref() == Some("off".as_ref())
        {
            return Ok(None);
        }
        let inherited = CpuMask::current()?;
        Ok(Self::plan(&read_topology(), &inherited))
    }

    pub(crate) fn apply_ui(&self, report: fn(String)) -> io::Result<()> {
        // Pool-owned startup state retains the inherited placement before the
        // UI mask can affect newly started threads. Existing pool threads have
        // not inherited the narrowed mask and need no change.
        super::pool::preserve_startup_affinity(self.inherited.clone(), report);
        self.ui.apply_or_restore(&self.inherited)
    }

    pub(crate) fn applied_message(&self, collector_applied: bool) -> String {
        if !collector_applied {
            return format!("CPU affinity applied: UI {}; collector unchanged", self.ui);
        }
        format!(
            "CPU affinity applied: UI {}; collector {}",
            self.ui, self.collector
        )
    }
}

#[cfg(target_os = "linux")]
fn pin(mask: &[u32]) -> io::Result<()> {
    #[cfg(test)]
    crate::cli::startup_audit::check("CPU affinity change");
    if mask.iter().any(|cpu| *cpu >= libc::CPU_SETSIZE as u32) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    // SAFETY: the initialized C bitmask is filled with bounded CPU indices;
    // sched_setaffinity reads it and 0 names the calling thread.
    let result = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for cpu in mask {
            libc::CPU_SET(*cpu as usize, &mut set);
        }
        libc::sched_setaffinity(0, std::mem::size_of_val(&set), &set)
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn pin(_mask: &[u32]) -> io::Result<()> {
    Ok(())
}

/// Online CPUs with their core ids and peak frequencies, from sysfs.
fn read_topology() -> Vec<Cpu> {
    let root = std::path::Path::new("/sys/devices/system/cpu");
    let read = |path: std::path::PathBuf| -> Option<u64> {
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut cpus: Vec<Cpu> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let cpu: u32 = name.to_str()?.strip_prefix("cpu")?.parse().ok()?;
            let dir = entry.path();
            // cpu0 often has no `online` file; it is always online.
            if read(dir.join("online")).is_some_and(|online| online == 0) {
                return None;
            }
            let topology = dir.join("topology");
            let package = read(topology.join("physical_package_id"))? as u32;
            let core = read(topology.join("core_id"))? as u32;
            let max_khz = read(dir.join("cpufreq/cpuinfo_max_freq")).unwrap_or(0);
            Some(Cpu {
                cpu,
                core: (package, core),
                max_khz,
            })
        })
        .collect();
    cpus.sort_unstable_by_key(|cpu| cpu.cpu);
    cpus
}

#[cfg(test)]
mod tests {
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
                let service =
                    super::super::WorkerJob::spawn_service("Affinity test service", |_| {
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
}
