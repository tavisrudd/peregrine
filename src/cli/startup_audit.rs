use std::sync::atomic::{AtomicBool, Ordering};
static FORBID: AtomicBool = AtomicBool::new(false);
pub(crate) fn forbid() {
    FORBID.store(true, Ordering::Relaxed);
}
pub(crate) fn check(action: &str) {
    if FORBID.load(Ordering::Relaxed) {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "non-TUI startup attempted {action}");
        // SAFETY: only the isolated CLI test child arms this guard. Exit
        // cannot be swallowed by a background job's panic containment.
        unsafe { libc::_exit(125) };
    }
}
