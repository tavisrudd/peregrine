//! The test guard on non-interactive startup: an isolated CLI test child arms
//! it, and the runtime's terminal and hardware probes check it, so such a
//! startup that reaches them exits at once.

use std::sync::atomic::{AtomicBool, Ordering};
static FORBID: AtomicBool = AtomicBool::new(false);
pub fn forbid() {
    FORBID.store(true, Ordering::Relaxed);
}
pub fn check(action: &str) {
    if FORBID.load(Ordering::Relaxed) {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "non-TUI startup attempted {action}");
        // SAFETY: only the isolated CLI test child arms this guard. Exit
        // cannot be swallowed by a background job's panic containment.
        unsafe { libc::_exit(125) };
    }
}
