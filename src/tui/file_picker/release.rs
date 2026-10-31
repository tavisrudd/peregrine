//! Retire picker storage before the final listing-owner ticket drops.

use crate::worker::{WorkerJob, WorkerPermit};
use std::sync::Arc;

pub(super) struct Ticket(Arc<Release>);

impl Clone for Ticket {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl Ticket {
    pub(super) fn new() -> Self {
        Self(Arc::new(Release {
            #[cfg(test)]
            observer: None,
        }))
    }

    #[cfg(test)]
    pub(super) fn with_observer(
        observer: impl FnOnce(Observation) + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Release {
            observer: Some(Box::new(observer)),
        }))
    }
}

struct Release {
    #[cfg(test)]
    observer: Option<Box<dyn FnOnce(Observation) + Send + Sync>>,
}

#[cfg(test)]
pub(super) struct Observation {
    pub(super) worker: bool,
}

impl Drop for Release {
    fn drop(&mut self) {
        #[cfg(test)]
        if let Some(observer) = self.observer.take() {
            observer(Observation {
                worker: WorkerPermit::current().is_some(),
            });
        }
    }
}

/// Destruction is mandatory even when the returned worker handle is cancelled.
/// If thread creation fails, the closure deallocates normally on its caller.
pub(super) fn retire<T: Send + 'static>(value: T, ticket: Ticket) {
    if WorkerPermit::current().is_some() {
        drop(value);
        drop(ticket);
        return;
    }
    drop(WorkerJob::spawn("file-picker-retire", move |_| {
        drop(value);
        drop(ticket);
        Ok(())
    }));
}

#[cfg(test)]
mod tests;
