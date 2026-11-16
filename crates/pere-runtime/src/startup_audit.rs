//! The test guard on non-interactive startup: an isolated CLI test child arms
//! it, and the runtime's terminal and hardware probes check it, so such a
//! startup that reaches them exits at once.

pub fn forbid() -> crate::wake::NotificationScope {
    crate::wake::NotificationContext::capture()
        .audit_startup_for_test()
        .install()
}
pub fn check(action: &str) {
    if crate::wake::NotificationContext::startup_audited() {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "non-TUI startup attempted {action}");
        // SAFETY: only the isolated CLI test child arms this guard. Exit
        // cannot be swallowed by a background job's panic containment.
        unsafe { libc::_exit(125) };
    }
}
