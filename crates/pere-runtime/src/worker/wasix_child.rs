//! Single-process ownership for the browser's trusted, non-launching rg.
use super::live_groups;
use std::process::{Child, ExitStatus};

pub(super) struct OwnedChild(pub(super) Option<Child>, Option<ExitStatus>);

impl OwnedChild {
    pub(super) fn new(child: Child) -> Self {
        if let Ok(pid) = i32::try_from(child.id()) {
            live_groups().push(pid);
        }
        Self(Some(child), None)
    }

    pub(super) fn leader_exited(&mut self) -> bool {
        if self.1.is_some() {
            return true;
        }
        let Some(child) = &mut self.0 else {
            return true;
        };
        // WASIX has no WNOWAIT. Reaping and removing the PID must be atomic
        // with respect to emergency shutdown, so it never signals a reused ID.
        let mut children = live_groups();
        match child.try_wait() {
            Ok(Some(status)) => {
                children.retain(|pid| i64::from(*pid) != i64::from(child.id()));
                self.1 = Some(status);
                true
            }
            _ => false,
        }
    }

    pub(super) fn finish(&mut self) -> Option<ExitStatus> {
        let mut child = self.0.take()?;
        if let Some(status) = self.1.take() {
            return Some(status);
        }
        if let Ok(pid) = i32::try_from(child.id()) {
            let mut children = live_groups();
            children.retain(|child| *child != pid);
            // SAFETY: this child has not been reaped, so its positive PID is
            // reserved. The admitted rg cannot launch any descendant process.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        child.wait().ok()
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.finish();
    }
}
