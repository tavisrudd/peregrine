//! One provisional provider preparation, owned by the session navigation state.
//! A foreground request never waits for speculative work or admits it directly.

use super::{Buffer, BufferKey, Retired, ScreenSize, WindowRef, WorkerJob, WorkerPermit};
use crate::tui::buffer_store::RuntimeId;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) struct Key {
    pub runtime: RuntimeId,
    pub provider: &'static pere_core::mode::MajorMode,
    pub window: WindowRef,
    pub size: ScreenSize,
    pub theme: u64,
}

/// A completed factory product retains worker retirement until foreground work
/// validates its facts. This value has never been admitted to the registry.
pub(in crate::tui) struct Prepared {
    value: Retired<(BufferKey, Buffer)>,
    context: Option<crate::event_trace::Context>,
}
impl Prepared {
    pub(in crate::tui) fn into_inner(self, _permit: &WorkerPermit) -> (BufferKey, Buffer) {
        if let (Some(context), Some(target)) = (crate::event_trace::current(), self.context) {
            crate::event_trace::emit(crate::event_trace::Record::Link { context, target });
        }
        self.value.into_inner()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::tui) struct DirectoryKey {
    pub origin: Key,
    pub parent: Option<std::path::PathBuf>,
    pub child: Option<std::path::PathBuf>,
    pub policy: super::EntryPolicy,
    pub root_policy: Option<super::super::root_policy::RootPolicy>,
    pub selection: (u64, u64, usize),
    pub invocation: super::EntryInvocation,
}

pub(in crate::tui) struct DirectoryRef<'a> {
    pub origin: Key,
    pub parent: Option<&'a std::path::Path>,
    pub child: Option<&'a std::path::Path>,
    pub policy: super::EntryPolicy,
    pub root_policy: Option<&'a super::super::root_policy::RootPolicy>,
    pub selection: (u64, u64, usize),
    pub invocation: super::EntryInvocation,
}
impl DirectoryRef<'_> {
    fn matches(&self, key: &DirectoryKey) -> bool {
        self.origin == key.origin
            && self.parent == key.parent.as_deref()
            && self.child == key.child.as_deref()
            && self.policy == key.policy
            && self.root_policy == key.root_policy.as_ref()
            && self.selection == key.selection
            && self.invocation == key.invocation
    }
    pub fn owned(&self) -> DirectoryKey {
        DirectoryKey {
            origin: self.origin,
            parent: self.parent.map(std::path::Path::to_owned),
            child: self.child.map(std::path::Path::to_owned),
            policy: self.policy,
            root_policy: self.root_policy.cloned(),
            selection: self.selection,
            invocation: self.invocation,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum RequestKey {
    Project(Key),
    Directory(DirectoryKey),
}

type Products = Vec<(Option<std::path::PathBuf>, Prepared)>;
pub(in crate::tui) type RawProducts = Vec<(Option<std::path::PathBuf>, (BufferKey, Buffer))>;
struct Ticket {
    key: RequestKey,
    job: WorkerJob<Products>,
}

pub(in crate::tui) struct SpeculativeOpen {
    enabled: bool,
    attempted: Option<RequestKey>,
    ticket: Option<Ticket>,
}

impl SpeculativeOpen {
    #[cfg(test)]
    pub(in crate::tui) fn has_ticket_for_test(&self) -> bool {
        self.ticket.is_some()
    }
    #[cfg(test)]
    pub(in crate::tui) fn wait_ready_for_test(&mut self) {
        self.ticket
            .as_mut()
            .expect("speculative ticket")
            .job
            .wait_ready();
    }
    #[cfg(test)]
    pub(in crate::tui) fn snapshot_for_test(
        &mut self,
        root: &std::path::Path,
    ) -> super::OwnedSnapshot {
        let ticket = self.ticket.as_mut().expect("speculative ticket");
        let mut products = ticket
            .job
            .poll()
            .expect("ready result")
            .expect("preparation");
        let (_, prepared) = products
            .iter_mut()
            .find(|(target, _)| target.as_deref() == Some(root))
            .expect("target product");
        let snapshot = prepared.value.1.entry_window().unwrap().snapshot.clone();
        let (job, sender) = WorkerJob::expired_for_test();
        assert!(sender.send(Ok(products)).is_ok());
        ticket.job = job;
        snapshot
    }
    pub(in crate::tui) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            attempted: None,
            ticket: None,
        }
    }

    pub(in crate::tui) fn enabled(&self) -> bool {
        self.enabled
    }

    fn reconcile_request(&mut self, current: Option<&RequestKey>) {
        if self.attempted.as_ref() != current {
            self.ticket = None;
            self.attempted = None;
        }
    }

    pub(in crate::tui) fn reconcile(&mut self, current: Option<Key>) {
        self.reconcile_request(current.map(RequestKey::Project).as_ref());
    }

    pub(in crate::tui) fn should_prepare(&self, key: Key) -> bool {
        self.enabled && self.attempted.as_ref() != Some(&RequestKey::Project(key))
    }

    fn start(
        &mut self,
        key: RequestKey,
        work: impl FnOnce(&WorkerPermit) -> Result<RawProducts, String> + Send + 'static,
    ) {
        self.attempted = Some(key.clone());
        self.ticket = Some(Ticket {
            key,
            job: WorkerJob::spawn("entry-prefetch", move |permit| {
                permit.check()?;
                let context = crate::event_trace::current();
                work(permit).map(|values| {
                    values
                        .into_iter()
                        .map(|(root, value)| {
                            (
                                root,
                                Prepared {
                                    value: Retired::new(value),
                                    context,
                                },
                            )
                        })
                        .collect()
                })
            }),
        });
    }

    pub(in crate::tui) fn prepare(
        &mut self,
        key: Key,
        work: impl FnOnce(&WorkerPermit) -> Result<Option<(BufferKey, Buffer)>, String> + Send + 'static,
    ) {
        if self.should_prepare(key) {
            self.start(RequestKey::Project(key), move |permit| {
                Ok(work(permit)?
                    .into_iter()
                    .map(|value| (None, value))
                    .collect())
            });
        }
    }

    fn take(&mut self, key: &RequestKey, root: Option<&std::path::Path>) -> Option<Prepared> {
        self.reconcile_request(Some(key));
        self.attempted = Some(key.clone());
        let ticket = self.ticket.take()?;
        if &ticket.key != key {
            return None;
        }
        let mut products = ticket.job.poll()?.ok()?;
        let index = products
            .iter()
            .position(|(candidate, _)| candidate.as_deref() == root)?;
        Some(products.swap_remove(index).1)
    }

    pub(in crate::tui) fn take_ready(&mut self, key: Key) -> Option<Prepared> {
        if !self.enabled {
            return None;
        }
        self.take(&RequestKey::Project(key), None)
    }

    pub(in crate::tui) fn directory_matches(&self, key: &DirectoryRef<'_>) -> bool {
        self.attempted.as_ref().is_some_and(
            |attempt| matches!(attempt, RequestKey::Directory(old) if key.matches(old)),
        )
    }

    pub(in crate::tui) fn prepare_directories(
        &mut self,
        key: DirectoryKey,
        work: impl FnOnce(&WorkerPermit) -> Result<RawProducts, String> + Send + 'static,
    ) {
        let request = RequestKey::Directory(key);
        self.reconcile_request(Some(&request));
        if self.attempted.is_none() {
            self.start(request, work);
        }
    }

    pub(in crate::tui) fn take_directory(
        &mut self,
        key: DirectoryKey,
        root: &std::path::Path,
    ) -> Option<Prepared> {
        self.take(&RequestKey::Directory(key), Some(root))
    }
}

#[cfg(test)]
mod tests;
