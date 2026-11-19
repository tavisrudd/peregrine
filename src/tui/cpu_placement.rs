//! Startup CPU placement of the UI thread and the interaction collector,
//! resolved off the UI thread.
//!
//! Viewer startup captures only the setting and the UI thread's id
//! ([`crate::worker::UiPlacement::capture`]). A pool job reads the sysfs
//! topology, plans the masks and narrows the UI thread by its id; the
//! collector waits for that plan on its own thread before it aggregates.
//! Threads started before the plan lands keep the inherited mask, which is
//! the placement background work restores to anyway. The outcome reaches
//! `*log*` through [`take_reports`], drained with the background notices.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// The resolved plan: `None` when placement stays with the kernel (no plan,
/// a failure, or a job that never ran).
#[derive(Clone, Debug, Default)]
pub(super) struct Plan(Arc<OnceLock<Option<crate::worker::UiAffinity>>>);

impl Plan {
    /// Block until placement is resolved. Only the collector's own thread
    /// calls this, before it starts aggregating.
    pub(super) fn wait(&self) -> Option<&crate::worker::UiAffinity> {
        self.0.wait().as_ref()
    }
}

/// One outcome for `*log*`: an informational line or a warning.
pub(super) enum Report {
    Applied(String),
    Warning(String),
}

/// Start placement for the calling UI thread. `None` when placement is off.
pub(super) fn start() -> Option<Plan> {
    let placement = crate::worker::UiPlacement::capture()?;
    let plan = Plan::default();
    let job = Resolve {
        plan: plan.clone(),
        placement: Some(placement),
    };
    // On failure the closure is dropped unrun, and `Resolve::drop` settles
    // the plan so the collector does not wait.
    let _ = crate::worker::try_spawn_named("pere-cpu-placement", move || job.run());
    Some(plan)
}

/// Resolution work that always settles its plan, even when dropped unrun or
/// unwound by a panic.
struct Resolve {
    plan: Plan,
    placement: Option<crate::worker::UiPlacement>,
}

impl Resolve {
    fn run(mut self) {
        let Some(placement) = self.placement.take() else {
            return;
        };
        let resolved = match placement.resolve(super::external::push_notice) {
            Ok(plan) => plan,
            Err(warning) => {
                publish(Report::Warning(warning));
                None
            }
        };
        if let Some(plan) = &resolved {
            publish(Report::Applied(plan.applied_message()));
        }
        let _ = self.plan.0.set(resolved);
    }
}

impl Drop for Resolve {
    fn drop(&mut self) {
        let _ = self.plan.0.set(None);
    }
}

fn reports() -> &'static (
    crate::worker::UiSender<Report>,
    Mutex<crate::worker::UiReceiver<Report>>,
) {
    static REPORTS: OnceLock<(
        crate::worker::UiSender<Report>,
        Mutex<crate::worker::UiReceiver<Report>>,
    )> = OnceLock::new();
    REPORTS.get_or_init(|| {
        let (send, receive) = crate::worker::ui_channel(crate::wake::EXTERNAL_NOTICES);
        (send, Mutex::new(receive))
    })
}

/// Queue an outcome for `*log*`; the collector reports its own placement
/// failure here too.
pub(super) fn publish(report: Report) {
    let _ = reports().0.publish(report);
}

/// The queued placement outcomes.
pub(super) fn take_reports() -> Vec<Report> {
    if !reports().0.has_pending() {
        return Vec::new();
    }
    reports()
        .1
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .try_iter()
        .collect()
}

#[cfg(test)]
mod tests;
