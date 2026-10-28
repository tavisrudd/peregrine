pub(crate) fn submit(task: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    super::submit(super::Lane::Normal, task)
}

pub(crate) fn capacity() -> usize {
    super::lane(super::Lane::Normal).resident_cap
}

pub(crate) fn snapshot() -> (usize, usize, usize) {
    let pool = super::lane(super::Lane::Normal);
    let state = pool
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (
        state.idle.len(),
        pool.started.load(std::sync::atomic::Ordering::Relaxed),
        state.resident,
    )
}

pub(crate) fn current_mask() -> std::io::Result<crate::worker::CpuMask> {
    crate::worker::CpuMask::current()
}

pub(crate) fn single_cpu(cpu: u32) -> crate::worker::CpuMask {
    crate::worker::CpuMask(vec![cpu])
}

pub(crate) fn preserve_startup_affinity(mask: crate::worker::CpuMask, report: fn(String)) {
    super::preserve_startup_affinity(mask, report);
}
