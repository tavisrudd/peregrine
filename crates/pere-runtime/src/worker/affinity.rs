//! Startup CPU placement, planned from the online sysfs topology.
//! Hybrid hosts keep UI work on the whole fast set and the collector on the
//! slower set. Pool placement remains independently opt-in.

use std::{
    fmt, io,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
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
    pub(super) capacity: Option<u64>,
}

/// One classification shared by both placement plans.
#[derive(Debug, PartialEq, Eq)]
enum Classes {
    Uniform,
    Split(Vec<bool>),
}

fn classify(cpus: &[Cpu]) -> Option<Classes> {
    let values: Vec<u64> = if cpus.iter().all(|cpu| cpu.capacity.is_some_and(|v| v > 0)) {
        cpus.iter().map(|cpu| cpu.capacity.unwrap()).collect()
    } else {
        if cpus.iter().any(|cpu| cpu.max_khz == 0) {
            return None;
        }
        cpus.iter().map(|cpu| cpu.max_khz).collect()
    };
    let mut distinct = values.clone();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() == 1 {
        return Some(Classes::Uniform);
    }
    let threshold = if cpus.iter().all(|cpu| cpu.capacity.is_some_and(|v| v > 0)) {
        *distinct.last()?
    } else {
        let gaps: Vec<_> = distinct.windows(2).map(|w| w[1] - w[0]).collect();
        let largest = *gaps.iter().max()?;
        if gaps.iter().filter(|gap| **gap == largest).count() != 1 {
            return None;
        }
        distinct[gaps.iter().position(|gap| *gap == largest)? + 1]
    };
    let fast: Vec<bool> = values.iter().map(|value| *value >= threshold).collect();
    for (i, cpu) in cpus.iter().enumerate() {
        if cpus
            .iter()
            .zip(&fast)
            .any(|(other, class)| other.core == cpu.core && *class != fast[i])
        {
            return None;
        }
    }
    Some(Classes::Split(fast))
}

fn usable_cores(cpus: &[Cpu], inherited: &CpuMask) -> Vec<(u32, u32)> {
    let mut cores: Vec<_> = cpus
        .iter()
        .filter(|cpu| inherited.0.contains(&cpu.cpu))
        .map(|cpu| cpu.core)
        .collect();
    cores.sort_unstable();
    cores.dedup();
    cores
}

/// The pool's optional plan is always a subset of inherited placement.
fn pool_mask(cpus: &[Cpu], inherited: &CpuMask) -> Option<Vec<u32>> {
    let cores = usable_cores(cpus, inherited);
    if cores.len() < MIN_PHYSICAL_CORES {
        return None;
    }
    let classes = classify(cpus)?;
    let mask: Vec<_> = cpus
        .iter()
        .enumerate()
        .filter(|(i, cpu)| {
            inherited.0.contains(&cpu.cpu)
                && match &classes {
                    Classes::Uniform => cpu.core != cores[0],
                    Classes::Split(fast) => !fast[*i],
                }
        })
        .map(|(_, cpu)| cpu.cpu)
        .collect();
    (mask.len() >= MIN_POOL_CPUS).then_some(mask)
}

#[derive(Debug)]
struct PoolCapture {
    cpus: Vec<Cpu>,
    inherited: CpuMask,
    mask: Option<Vec<u32>>,
}

static POOL_PLAN: OnceLock<Result<PoolCapture, String>> = OnceLock::new();

fn capture_facts() -> io::Result<(Vec<Cpu>, CpuMask)> {
    let inherited = CpuMask::current()?;
    Ok((read_topology()?, inherited))
}

pub(super) fn capture_pool(enabled: bool) -> io::Result<()> {
    capture_pool_with(enabled, capture_facts)
}

fn capture_pool_with(
    enabled: bool,
    facts: impl FnOnce() -> io::Result<(Vec<Cpu>, CpuMask)>,
) -> io::Result<()> {
    if enabled && cfg!(target_os = "linux") {
        POOL_PLAN
            .get_or_init(|| {
                let (cpus, inherited) = facts().map_err(|error| error.to_string())?;
                let mask = pool_mask(&cpus, &inherited);
                Ok(PoolCapture {
                    cpus,
                    inherited,
                    mask,
                })
            })
            .as_ref()
            .map_err(|error| io::Error::other(error.clone()))?;
    }
    Ok(())
}

pub(super) fn apply_to_pool_thread() {
    if let Some(Ok(PoolCapture {
        mask: Some(mask), ..
    })) = POOL_PLAN.get()
        && let Ok(current) = CpuMask::current()
    {
        let confined = CpuMask(
            mask.iter()
                .copied()
                .filter(|cpu| current.0.contains(cpu))
                .collect(),
        );
        if confined.0.len() >= MIN_POOL_CPUS {
            let _ = confined.apply_or_restore(&current);
        }
    }
}

/// A thread of this process whose placement another thread may change: its
/// kernel thread id on Linux, where placement is supported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedThread {
    #[cfg(target_os = "linux")]
    id: rustix::process::Pid,
}

impl PlacedThread {
    /// The calling thread.
    pub fn current() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            id: rustix::thread::gettid(),
        }
    }
}

/// A thread affinity mask, the calling thread's unless a [`PlacedThread`] is
/// named. Applying it verifies the effective mask so a cpuset restriction
/// cannot silently turn a requested mask into another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuMask(pub Vec<u32>);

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
    pub fn set(&self) -> io::Result<()> {
        pin(None, &self.0)
    }

    pub fn apply(&self) -> io::Result<()> {
        self.apply_to(None)
    }

    fn apply_to(&self, thread: Option<PlacedThread>) -> io::Result<()> {
        pin(thread, &self.0)?;
        if Self::of(thread)? != *self {
            return Err(io::Error::other("CPU affinity was not applied exactly"));
        }
        Ok(())
    }

    /// Attempt placement, restoring the inherited mask if it fails or the
    /// kernel admits only part of the request. The caller reports the warning.
    pub fn apply_or_restore(&self, inherited: &Self) -> io::Result<()> {
        self.apply_to_or_restore(None, inherited)
    }

    /// [`Self::apply_or_restore`] for `thread`, or the calling thread.
    fn apply_to_or_restore(
        &self,
        thread: Option<PlacedThread>,
        inherited: &Self,
    ) -> io::Result<()> {
        self.apply_to(thread).inspect_err(|_| {
            let _ = pin(thread, &inherited.0);
        })
    }

    pub fn current() -> io::Result<Self> {
        Self::of(None)
    }

    /// The mask of `thread`, or of the calling thread.
    #[cfg(target_os = "linux")]
    fn of(thread: Option<PlacedThread>) -> io::Result<Self> {
        let set = rustix::thread::sched_getaffinity(thread.map(|thread| thread.id))?;
        Ok(Self(
            (0..libc::CPU_SETSIZE as u32)
                .filter(|cpu| set.is_set(*cpu as usize))
                .collect(),
        ))
    }

    #[cfg(not(target_os = "linux"))]
    fn of(_thread: Option<PlacedThread>) -> io::Result<Self> {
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
        if let Err(error) = self.mask.apply()
            && !self.warned.swap(true, Ordering::Relaxed)
        {
            (self.report)(format!(
                "CPU affinity restoration: {error}; continuing with available CPUs"
            ));
        }
    }
}

/// The two disjoint masks on a sufficiently large, fully known hybrid host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiAffinity {
    pub ui: CpuMask,
    pub collector: CpuMask,
    pub inherited: CpuMask,
}

impl UiAffinity {
    fn plan(cpus: &[Cpu], inherited: &CpuMask) -> Option<Self> {
        if usable_cores(cpus, inherited).len() < MIN_PHYSICAL_CORES {
            return None;
        }
        let Classes::Split(fast) = classify(cpus)? else {
            return None;
        };
        let ui: Vec<_> = cpus
            .iter()
            .zip(&fast)
            .filter(|(cpu, fast)| **fast && inherited.0.contains(&cpu.cpu))
            .map(|(cpu, _)| cpu.cpu)
            .collect();
        let collector: Vec<_> = cpus
            .iter()
            .zip(&fast)
            .filter(|(cpu, fast)| !**fast && inherited.0.contains(&cpu.cpu))
            .map(|(cpu, _)| cpu.cpu)
            .collect();
        (!ui.is_empty() && !collector.is_empty() && ui != inherited.0).then_some(Self {
            ui: CpuMask(ui),
            collector: CpuMask(collector),
            inherited: inherited.clone(),
        })
    }

    /// Capture the setting and the calling UI thread. Reading the topology
    /// and narrowing the UI thread wait for [`UiPlacement::resolve`], which
    /// runs on another thread, so the UI's startup does neither.
    pub fn capture() -> Option<UiPlacement> {
        if !cfg!(target_os = "linux")
            || std::env::var_os("PERE_UI_AFFINITY").as_deref() == Some("off".as_ref())
        {
            return None;
        }
        Some(UiPlacement {
            thread: PlacedThread::current(),
        })
    }

    /// Narrow `thread`, the UI thread, to the UI mask.
    pub fn apply_ui(&self, thread: PlacedThread, report: fn(String)) -> io::Result<()> {
        // Pool-owned startup state retains the inherited placement before the
        // UI mask can affect newly started threads. Existing pool threads have
        // not inherited the narrowed mask and need no change.
        super::pool::preserve_startup_affinity(self.inherited.clone(), report);
        self.ui.apply_to_or_restore(Some(thread), &self.inherited)
    }

    pub fn applied_message(&self) -> String {
        format!(
            "CPU affinity applied: UI {}; collector {}",
            self.ui, self.collector
        )
    }
}

/// The UI thread's placement, captured on it and resolved off it.
#[derive(Debug)]
pub struct UiPlacement {
    thread: PlacedThread,
}

impl UiPlacement {
    /// Read the topology, plan the UI and collector masks and narrow the UI
    /// thread. `None` leaves placement to the kernel; an error is the
    /// warning to report, with the UI on its inherited placement.
    pub fn resolve(self, report: fn(String)) -> Result<Option<UiAffinity>, String> {
        let (cpus, inherited) = match POOL_PLAN.get() {
            Some(capture) => {
                let capture = capture
                    .as_ref()
                    .map_err(|error| format!("CPU affinity: {error}"))?;
                (capture.cpus.clone(), capture.inherited.clone())
            }
            None => (
                read_topology().map_err(|error| format!("CPU affinity: {error}"))?,
                CpuMask::of(Some(self.thread)).map_err(|error| format!("CPU affinity: {error}"))?,
            ),
        };
        let Some(plan) = UiAffinity::plan(&cpus, &inherited) else {
            return Ok(None);
        };
        plan.apply_ui(self.thread, report)
            .map_err(|error| format!("UI CPU affinity: {error}; using inherited placement"))?;
        Ok(Some(plan))
    }
}

#[cfg(target_os = "linux")]
fn pin(thread: Option<PlacedThread>, mask: &[u32]) -> io::Result<()> {
    const { assert!(rustix::thread::CpuSet::MAX_CPU == libc::CPU_SETSIZE as usize) };
    crate::startup_audit::check("CPU affinity change");
    if mask.iter().any(|cpu| *cpu >= libc::CPU_SETSIZE as u32) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let mut set = rustix::thread::CpuSet::new();
    for cpu in mask {
        set.set(*cpu as usize);
    }
    rustix::thread::sched_setaffinity(thread.map(|thread| thread.id), &set).map_err(Into::into)
}

#[cfg(not(target_os = "linux"))]
fn pin(_thread: Option<PlacedThread>, _mask: &[u32]) -> io::Result<()> {
    Ok(())
}

/// Collect a complete online topology in one pass over sysfs, rejecting
/// unreadable facts and per-CPU states that disagree with the online list.
fn read_topology() -> io::Result<Vec<Cpu>> {
    if !cfg!(target_os = "linux") {
        return Ok(Vec::new());
    }
    read_topology_at(std::path::Path::new("/sys/devices/system/cpu"))
}

fn read_topology_at(root: &std::path::Path) -> io::Result<Vec<Cpu>> {
    fn enumerate(root: &std::path::Path) -> io::Result<Vec<u32>> {
        let mut ids = Vec::new();
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(suffix) = name.strip_prefix("cpu")
                && suffix
                    .as_bytes()
                    .first()
                    .is_some_and(|byte| byte.is_ascii_digit() || *byte == b'-' || *byte == b'+')
            {
                ids.push(
                    suffix
                        .parse()
                        .map_err(|_| io::Error::other("invalid CPU id"))?,
                );
            }
        }
        ids.sort_unstable();
        if ids.windows(2).any(|w| w[0] == w[1]) {
            return Err(io::Error::other("duplicate CPU id"));
        }
        Ok(ids)
    }
    fn number(path: &std::path::Path) -> io::Result<u64> {
        std::fs::read_to_string(path)?
            .trim()
            .parse()
            .map_err(|_| io::Error::other(format!("invalid CPU fact: {}", path.display())))
    }
    fn optional(path: &std::path::Path) -> io::Result<Option<u64>> {
        match number(path) {
            Ok(value) if value > 0 => Ok(Some(value)),
            Ok(_) => Err(io::Error::other(format!(
                "invalid CPU fact: {}",
                path.display()
            ))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    fn online(root: &std::path::Path, id: u32) -> io::Result<bool> {
        let path = root.join(format!("cpu{id}/online"));
        match number(&path) {
            Ok(0) => Ok(false),
            Ok(1) => Ok(true),
            Err(error) if id == 0 && error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
            _ => Err(io::Error::other("invalid online CPU state")),
        }
    }
    fn online_list(root: &std::path::Path, limit: usize) -> io::Result<Vec<u32>> {
        let text = std::fs::read_to_string(root.join("online"))?;
        let mut ids = Vec::new();
        for part in text.trim().split(',') {
            let (first, last) = part.split_once('-').unwrap_or((part, part));
            let first: u32 = first
                .parse()
                .map_err(|_| io::Error::other("invalid online CPU list"))?;
            let last: u32 = last
                .parse()
                .map_err(|_| io::Error::other("invalid online CPU list"))?;
            let count = u64::from(last)
                .checked_sub(u64::from(first))
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| io::Error::other("invalid online CPU range"))?;
            if count > limit.saturating_sub(ids.len()) as u64 {
                return Err(io::Error::other("online CPU list exceeds enumeration"));
            }
            ids.extend(first..=last);
        }
        if ids.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(io::Error::other("invalid online CPU order"));
        }
        Ok(ids)
    }
    let ids = enumerate(root)?;
    let listed_online = online_list(root, ids.len())?;
    let mut cpus = Vec::new();
    for &id in &ids {
        if !online(root, id)? {
            continue;
        }
        let dir = root.join(format!("cpu{id}"));
        let topology = dir.join("topology");
        let package = u32::try_from(number(&topology.join("physical_package_id"))?)
            .map_err(|_| io::Error::other("invalid package id"))?;
        let core = u32::try_from(number(&topology.join("core_id"))?)
            .map_err(|_| io::Error::other("invalid core id"))?;
        cpus.push(Cpu {
            cpu: id,
            core: (package, core),
            max_khz: optional(&dir.join("cpufreq/cpuinfo_max_freq"))?.unwrap_or(0),
            capacity: optional(&dir.join("cpu_capacity"))?,
        });
    }
    // One pass: a second read could not make the snapshot atomic, since the
    // topology can change right after it. A CPU going on- or offline during
    // the pass still shows as disagreement with the global online list.
    if cpus
        .iter()
        .map(|cpu| cpu.cpu)
        .ne(listed_online.iter().copied())
    {
        return Err(io::Error::other(
            "CPU topology changed during capture: online lists disagree",
        ));
    }
    Ok(cpus)
}

#[cfg(test)]
mod tests;
