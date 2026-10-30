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
    {
        if let Ok(current) = CpuMask::current() {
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

    /// Capture the setting and topology once before narrowing UI affinity.
    pub(crate) fn capture() -> io::Result<Option<Self>> {
        if !cfg!(target_os = "linux")
            || std::env::var_os("PERE_UI_AFFINITY").as_deref() == Some("off".as_ref())
        {
            return Ok(None);
        }
        if let Some(capture) = POOL_PLAN.get() {
            let capture = capture
                .as_ref()
                .map_err(|error| io::Error::other(error.clone()))?;
            Ok(Self::plan(&capture.cpus, &capture.inherited))
        } else {
            let (cpus, inherited) = capture_facts()?;
            Ok(Self::plan(&cpus, &inherited))
        }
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

/// Collect a complete online topology, rejecting changing or unreadable facts.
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
            if let Some(suffix) = name.strip_prefix("cpu") {
                if suffix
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
    let mut states = Vec::new();
    let mut cpus = Vec::new();
    for &id in &ids {
        let is_online = online(root, id)?;
        states.push(is_online);
        if !is_online {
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
    if cpus
        .iter()
        .map(|cpu| cpu.cpu)
        .ne(listed_online.iter().copied())
        || listed_online != online_list(root, ids.len())?
        || ids != enumerate(root)?
        || ids
            .iter()
            .zip(states)
            .any(|(&id, state)| online(root, id).map_or(true, |now| now != state))
    {
        return Err(io::Error::other("CPU topology changed during capture"));
    }
    for cpu in &cpus {
        let dir = root.join(format!("cpu{}", cpu.cpu));
        let topology = dir.join("topology");
        if number(&topology.join("physical_package_id"))? != u64::from(cpu.core.0)
            || number(&topology.join("core_id"))? != u64::from(cpu.core.1)
            || optional(&dir.join("cpu_capacity"))? != cpu.capacity
            || optional(&dir.join("cpufreq/cpuinfo_max_freq"))?.unwrap_or(0) != cpu.max_khz
        {
            return Err(io::Error::other("CPU topology changed during capture"));
        }
    }
    Ok(cpus)
}

#[cfg(test)]
mod tests;
