//! Live buffer identity and physical-provider disposition.
//! The UI owns the registry; payloads retain their single existing owners.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU8, AtomicUsize, Ordering},
        Arc,
    },
};

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(super) struct ResourceKey(pub PathBuf, pub Option<String>);

impl From<(PathBuf, Option<String>)> for ResourceKey {
    fn from((path, revision): (PathBuf, Option<String>)) -> Self {
        Self(path, revision)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct BufferId {
    slot: u32,
    generation: u64,
}

impl BufferId {
    pub(super) fn wire(self) -> String {
        format!("b{}:{}", self.slot, self.generation)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct RuntimeId {
    pub buffer: BufferId,
    nonce: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Availability {
    Ui,
    CheckedOut,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IdentityError {
    Exhausted,
    InvalidBuffer,
    InvalidRuntime,
    StaleResource,
    Unavailable,
}

#[repr(u8)]
enum Phase {
    Ui,
    Worker,
    Revoked,
    Disposed,
}

struct RuntimeCell {
    phase: AtomicU8,
    windows: AtomicUsize,
}

/// An attached window owns a real interpretation view, not another provider.
/// Its independent disposition keeps that interpretation alive after eviction.
pub(super) struct WindowAttachment {
    incarnation: u64,
    runtime: RuntimeId,
    cell: Arc<RuntimeCell>,
}
impl WindowAttachment {
    pub(super) fn incarnation(&self) -> u64 {
        self.incarnation
    }
    pub(super) fn runtime(&self) -> RuntimeId {
        self.runtime
    }
}
impl Drop for WindowAttachment {
    fn drop(&mut self) {
        self.cell.windows.fetch_sub(1, Ordering::Release);
    }
}

pub(super) struct ProviderLease {
    runtime: RuntimeId,
    cell: Arc<RuntimeCell>,
}

impl ProviderLease {
    pub(super) fn runtime(&self) -> RuntimeId {
        self.runtime
    }
    fn begin_work(&self) -> Result<(), IdentityError> {
        self.cell
            .phase
            .compare_exchange(
                Phase::Ui as u8,
                Phase::Worker as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| IdentityError::Unavailable)
    }
}

impl Drop for ProviderLease {
    fn drop(&mut self) {
        self.cell
            .phase
            .store(Phase::Disposed as u8, Ordering::Release);
    }
}

pub(super) struct Provisional<T> {
    pub key: ResourceKey,
    pub payload: T,
}
pub(super) struct Registered<T> {
    pub lease: ProviderLease,
    pub payload: T,
}
pub(super) struct CheckedOut<T> {
    lease: ProviderLease,
    payload: T,
}

pub(super) enum Provider<T> {
    Returned(CheckedOut<T>),
    Registered(Registered<T>),
    Provisional(Provisional<T>),
}
pub(super) enum ProviderIdentity {
    Registered(ProviderLease),
    Provisional(ResourceKey, Arc<()>),
    Returned(ProviderLease),
}

impl ProviderIdentity {
    pub(super) fn provisional(key: ResourceKey) -> Self {
        Self::Provisional(key, Arc::new(()))
    }
    pub(super) fn witness(&self) -> IdentityWitness {
        match self {
            Self::Registered(lease) | Self::Returned(lease) => {
                IdentityWitness::Registered(lease.runtime())
            }
            Self::Provisional(key, token) => {
                IdentityWitness::Provisional(key.clone(), token.clone())
            }
        }
    }
    pub(super) fn runtime(&self) -> Option<RuntimeId> {
        match self {
            Self::Registered(lease) | Self::Returned(lease) => Some(lease.runtime()),
            Self::Provisional(..) => None,
        }
    }
}

#[derive(Clone)]
pub(super) enum IdentityWitness {
    Registered(RuntimeId),
    Provisional(ResourceKey, Arc<()>),
}
impl IdentityWitness {
    pub(super) fn matches(&self, identity: &ProviderIdentity) -> bool {
        match (self, identity) {
            (
                Self::Registered(a),
                ProviderIdentity::Registered(b) | ProviderIdentity::Returned(b),
            ) => *a == b.runtime(),
            (Self::Provisional(a, x), ProviderIdentity::Provisional(b, y)) => {
                a == b && Arc::ptr_eq(x, y)
            }
            _ => false,
        }
    }
}

impl<T> Provider<T> {
    pub(super) fn provisional(key: ResourceKey, payload: T) -> Self {
        Self::Provisional(Provisional { key, payload })
    }
    pub(super) fn split(self) -> (ProviderIdentity, T) {
        match self {
            Self::Returned(returned) => {
                let (lease, payload) = returned.into_install_parts();
                (ProviderIdentity::Returned(lease), payload)
            }
            Self::Registered(Registered { lease, payload }) => {
                (ProviderIdentity::Registered(lease), payload)
            }
            Self::Provisional(Provisional { key, payload }) => {
                (ProviderIdentity::provisional(key), payload)
            }
        }
    }
    pub(super) fn join(identity: ProviderIdentity, payload: T) -> Self {
        match identity {
            ProviderIdentity::Registered(lease) => Self::Registered(Registered { lease, payload }),
            ProviderIdentity::Provisional(key, _) => Self::provisional(key, payload),
            ProviderIdentity::Returned(lease) => Self::Returned(CheckedOut { lease, payload }),
        }
    }
    pub(super) fn payload(&self) -> &T {
        match self {
            Self::Registered(p) => &p.payload,
            Self::Returned(p) => &p.payload,
            Self::Provisional(p) => &p.payload,
        }
    }
    pub(super) fn payload_mut(&mut self) -> &mut T {
        match self {
            Self::Registered(p) => &mut p.payload,
            Self::Returned(p) => &mut p.payload,
            Self::Provisional(p) => &mut p.payload,
        }
    }
    pub(super) fn runtime(&self) -> Option<RuntimeId> {
        match self {
            Self::Registered(p) => Some(p.lease.runtime()),
            Self::Returned(p) => Some(p.lease.runtime()),
            Self::Provisional(_) => None,
        }
    }
    pub(super) fn returned_to_ui(self) -> Self {
        match self {
            Self::Returned(p) => {
                assert_eq!(p.lease.cell.phase.load(Ordering::Acquire), Phase::Ui as u8);
                Self::Registered(Registered {
                    lease: p.lease,
                    payload: p.payload,
                })
            }
            other => other,
        }
    }
    pub(super) fn begin_work(self) -> Result<Self, (IdentityError, Self)> {
        match self {
            Self::Registered(p) => p
                .begin_work()
                .map(Self::Returned)
                .map_err(|(e, p)| (e, Self::Registered(p))),
            other => Ok(other),
        }
    }
    pub(super) fn map<U>(self, f: impl FnOnce(T) -> U) -> Provider<U> {
        match self {
            Self::Returned(p) => Provider::Returned(p.map(f)),
            other => {
                let (identity, payload) = other.split();
                Provider::join(identity, f(payload))
            }
        }
    }
}

impl<T> Registered<T> {
    pub(super) fn begin_work(self) -> Result<CheckedOut<T>, (IdentityError, Self)> {
        if let Err(error) = self.lease.begin_work() {
            return Err((error, self));
        }
        Ok(CheckedOut {
            lease: self.lease,
            payload: self.payload,
        })
    }
}

impl<T> CheckedOut<T> {
    pub(super) fn lease(&self) -> &ProviderLease {
        &self.lease
    }
    pub(super) fn runtime(&self) -> RuntimeId {
        self.lease.runtime()
    }
    pub(super) fn map<U>(self, f: impl FnOnce(T) -> U) -> CheckedOut<U> {
        CheckedOut {
            lease: self.lease,
            payload: f(self.payload),
        }
    }
    pub(super) fn into_install_parts(self) -> (ProviderLease, T) {
        (self.lease, self.payload)
    }
}

struct Membership {
    nonce: u64,
    interpretation: &'static crate::mode::MajorMode,
    cell: Arc<RuntimeCell>,
    resource_epoch: Option<u64>,
}
impl Membership {
    /// Owned by the UI or a worker, or disposed while a window still shows it.
    fn live(&self) -> bool {
        let phase = self.cell.phase.load(Ordering::Acquire);
        phase == Phase::Ui as u8
            || phase == Phase::Worker as u8
            || (phase == Phase::Disposed as u8 && self.cell.windows.load(Ordering::Acquire) > 0)
    }
}

/// One live canonical buffer, read from the registry without reconciling it.
#[derive(Clone, Copy)]
pub(super) struct LiveBuffer<'a> {
    pub id: BufferId,
    pub key: &'a ResourceKey,
    /// The buffer's active interpretation, or its newest live one.
    pub interpretation: &'static crate::mode::MajorMode,
}

struct BufferRecord {
    key: ResourceKey,
    /// The worker-proved canonical address of the first admitted snapshot;
    /// other spellings of the same file find this buffer through it.
    identity: Option<crate::resource::LocalIdentity>,
    runtimes: Vec<Membership>,
    resource: Option<Arc<crate::resource::ResourceData>>,
    resource_epoch: u64,
    active_nonce: Option<u64>,
}
struct Slot {
    generation: u64,
    record: Option<BufferRecord>,
}

#[derive(Default)]
pub(super) struct BufferStore {
    slots: Vec<Slot>,
    free: Vec<u32>,
    canonical: HashMap<ResourceKey, BufferId>,
    /// Canonical live buffers by proved identity, maintained with `canonical`.
    identities: HashMap<crate::resource::LocalIdentity, BufferId>,
    associations: HashMap<ResourceKey, Vec<BufferId>>,
    next_nonce: u64,
}

impl BufferStore {
    fn nonce(&mut self) -> Result<u64, IdentityError> {
        self.next_nonce = self
            .next_nonce
            .checked_add(1)
            .ok_or(IdentityError::Exhausted)?;
        Ok(self.next_nonce)
    }
    fn record(&self, id: BufferId) -> Result<&BufferRecord, IdentityError> {
        let slot = self
            .slots
            .get(id.slot as usize)
            .ok_or(IdentityError::InvalidBuffer)?;
        if slot.generation != id.generation {
            return Err(IdentityError::InvalidBuffer);
        }
        slot.record.as_ref().ok_or(IdentityError::InvalidBuffer)
    }
    fn retire(&mut self, id: BufferId) -> Result<(), IdentityError> {
        let record = self.record(id)?;
        let key = record.key.clone();
        if let Some(identity) = record.identity.clone() {
            if self.identities.get(&identity) == Some(&id) {
                self.identities.remove(&identity);
            }
        }
        if self.canonical.get(&key) == Some(&id) {
            self.canonical.remove(&key);
        }
        if let Some(ids) = self.associations.get_mut(&key) {
            ids.retain(|candidate| *candidate != id);
        }
        if self.associations.get(&key).is_some_and(Vec::is_empty) {
            self.associations.remove(&key);
        }
        let slot = &mut self.slots[id.slot as usize];
        slot.record = None;
        slot.generation = slot
            .generation
            .checked_add(1)
            .ok_or(IdentityError::Exhausted)?;
        self.free.push(id.slot);
        Ok(())
    }
    fn reconcile(&mut self, id: BufferId) -> Result<(), IdentityError> {
        self.record(id)?;
        let record = self.slots[id.slot as usize].record.as_mut().unwrap();
        record.runtimes.retain(Membership::live);
        if record.runtimes.is_empty() {
            self.retire(id)?;
            return Err(IdentityError::InvalidBuffer);
        }
        Ok(())
    }
    pub(super) fn register<T>(
        &mut self,
        provisional: Provisional<T>,
        interpretation: &'static crate::mode::MajorMode,
    ) -> Result<Registered<T>, IdentityError> {
        // Dispose witnesses are reconciled without a worker callback or poll.
        let live: Vec<_> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| {
                slot.record.as_ref().map(|_| BufferId {
                    slot: index as u32,
                    generation: slot.generation,
                })
            })
            .collect();
        for id in live {
            let _ = self.reconcile(id);
        }
        let nonce = self.nonce()?;
        let slot = if let Some(index) = self.free.pop() {
            index
        } else {
            let index = u32::try_from(self.slots.len()).map_err(|_| IdentityError::Exhausted)?;
            self.slots.push(Slot {
                generation: 1,
                record: None,
            });
            index
        };
        let id = BufferId {
            slot,
            generation: self.slots[slot as usize].generation,
        };
        let cell = Arc::new(RuntimeCell {
            phase: AtomicU8::new(Phase::Ui as u8),
            windows: AtomicUsize::new(0),
        });
        self.associations
            .entry(provisional.key.clone())
            .or_default()
            .push(id);
        self.slots[slot as usize].record = Some(BufferRecord {
            key: provisional.key,
            identity: None,
            resource: None,
            resource_epoch: 0,
            active_nonce: None,
            runtimes: vec![Membership {
                nonce,
                interpretation,
                cell: cell.clone(),
                resource_epoch: None,
            }],
        });
        Ok(Registered {
            lease: ProviderLease {
                runtime: RuntimeId { buffer: id, nonce },
                cell,
            },
            payload: provisional.payload,
        })
    }
    pub(super) fn add_interpretation<T>(
        &mut self,
        id: BufferId,
        payload: T,
        interpretation: &'static crate::mode::MajorMode,
    ) -> Result<Registered<T>, IdentityError> {
        self.reconcile(id)?;
        let nonce = self.nonce()?;
        let cell = Arc::new(RuntimeCell {
            phase: AtomicU8::new(Phase::Ui as u8),
            windows: AtomicUsize::new(0),
        });
        self.slots[id.slot as usize]
            .record
            .as_mut()
            .unwrap()
            .runtimes
            .push(Membership {
                nonce,
                interpretation,
                cell: cell.clone(),
                resource_epoch: None,
            });
        Ok(Registered {
            lease: ProviderLease {
                runtime: RuntimeId { buffer: id, nonce },
                cell,
            },
            payload,
        })
    }
    pub(super) fn validate(&mut self, runtime: RuntimeId) -> Result<Availability, IdentityError> {
        self.reconcile(runtime.buffer)?;
        self.availability(runtime)
    }
    pub(super) fn availability(&self, runtime: RuntimeId) -> Result<Availability, IdentityError> {
        let membership = self
            .record(runtime.buffer)?
            .runtimes
            .iter()
            .find(|member| member.nonce == runtime.nonce)
            .ok_or(IdentityError::InvalidRuntime)?;
        match membership.cell.phase.load(Ordering::Acquire) {
            phase if phase == Phase::Ui as u8 => Ok(Availability::Ui),
            phase if phase == Phase::Worker as u8 => Ok(Availability::CheckedOut),
            _ => Err(IdentityError::InvalidRuntime),
        }
    }
    /// Admit an actual loaded snapshot after its provider reaches the UI.
    /// Older interpretations remain physically retained but cannot be displayed
    /// against a different canonical resource snapshot.
    pub(super) fn admit_resource(
        &mut self,
        runtime: RuntimeId,
        resource: Arc<crate::resource::ResourceData>,
    ) -> Result<(), IdentityError> {
        if self.validate(runtime)? != Availability::Ui {
            return Err(IdentityError::Unavailable);
        }
        if !self.resource_applicable(runtime) {
            return Err(IdentityError::StaleResource);
        }
        let record = self.slots[runtime.buffer.slot as usize]
            .record
            .as_mut()
            .unwrap();
        // A worker may validate/reuse the canonical Arc. UI admission never
        // compares or hashes whole loaded files to infer snapshot equivalence.
        let unchanged = record
            .resource
            .as_ref()
            .is_some_and(|previous| Arc::ptr_eq(previous, &resource));
        // The identity follows each admitted snapshot: a retargeted symlink
        // refreshed through its raw key names another file now.
        let retargeted =
            (!unchanged && record.key.1.is_none() && record.identity != resource.identity)
                .then(|| std::mem::replace(&mut record.identity, resource.identity.clone()));
        if !unchanged {
            record.resource_epoch = record
                .resource_epoch
                .checked_add(1)
                .ok_or(IdentityError::Exhausted)?;
            record.resource = Some(resource);
        }
        let member = record
            .runtimes
            .iter_mut()
            .find(|member| member.nonce == runtime.nonce)
            .ok_or(IdentityError::InvalidRuntime)?;
        member.resource_epoch = Some(record.resource_epoch);
        if let Some(previous) = retargeted {
            if let Some(previous) = previous {
                if self.identities.get(&previous) == Some(&runtime.buffer) {
                    self.identities.remove(&previous);
                }
            }
            if self.is_canonical(runtime.buffer) {
                self.index_identity(runtime.buffer);
            }
        }
        Ok(())
    }

    /// Index `id` under its record's identity unless another canonical live
    /// buffer already holds that entry; two live buffers are never merged.
    fn index_identity(&mut self, id: BufferId) {
        let Some(identity) = self
            .record(id)
            .ok()
            .and_then(|record| record.identity.clone())
        else {
            return;
        };
        let holder = self.identities.get(&identity).copied();
        if holder.is_none_or(|holder| holder == id || !self.is_canonical(holder)) {
            self.identities.insert(identity, id);
        }
    }

    pub(super) fn activate(&mut self, runtime: RuntimeId) -> Result<(), IdentityError> {
        if !self.resource_applicable(runtime) {
            return Err(IdentityError::StaleResource);
        }
        if self.validate(runtime)? != Availability::Ui {
            return Err(IdentityError::Unavailable);
        }
        self.slots[runtime.buffer.slot as usize]
            .record
            .as_mut()
            .unwrap()
            .active_nonce = Some(runtime.nonce);
        Ok(())
    }
    pub(super) fn resource_applicable(&self, runtime: RuntimeId) -> bool {
        self.record(runtime.buffer).is_ok_and(|record| {
            record
                .runtimes
                .iter()
                .find(|member| member.nonce == runtime.nonce)
                .is_some_and(|member| {
                    member
                        .resource_epoch
                        .is_none_or(|epoch| epoch == record.resource_epoch)
                })
        })
    }
    pub(super) fn is_active(&self, runtime: RuntimeId) -> bool {
        self.resource_applicable(runtime)
            && self.availability(runtime) == Ok(Availability::Ui)
            && self
                .record(runtime.buffer)
                .is_ok_and(|record| record.active_nonce == Some(runtime.nonce))
    }

    pub(super) fn active_runtime(&self, id: BufferId) -> Option<RuntimeId> {
        let record = self.record(id).ok()?;
        let nonce = record.active_nonce?;
        let runtime = RuntimeId { buffer: id, nonce };
        self.resource_applicable(runtime).then_some(runtime)
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (BufferId, &ResourceKey)> {
        self.slots.iter().enumerate().filter_map(|(slot, entry)| {
            let record = entry.record.as_ref()?;
            Some((
                BufferId {
                    slot: slot as u32,
                    generation: entry.generation,
                },
                &record.key,
            ))
        })
    }

    /// The canonical buffers that still have a live interpretation applicable
    /// to their resource, in stable slot order. A killed or retired identity is
    /// absent, and a disposed provider no window shows does not count, so the
    /// read never needs the reconciliation a mutation would run.
    pub(super) fn live_buffers(&self) -> impl Iterator<Item = LiveBuffer<'_>> {
        self.slots.iter().enumerate().filter_map(|(slot, entry)| {
            let record = entry.record.as_ref()?;
            let id = BufferId {
                slot: slot as u32,
                generation: entry.generation,
            };
            if self.canonical.get(&record.key) != Some(&id) {
                return None;
            }
            let applicable = |member: &&Membership| {
                member.live()
                    && member
                        .resource_epoch
                        .is_none_or(|epoch| epoch == record.resource_epoch)
            };
            let member = record
                .runtimes
                .iter()
                .filter(applicable)
                .find(|member| Some(member.nonce) == record.active_nonce)
                .or_else(|| record.runtimes.iter().rev().find(applicable))?;
            Some(LiveBuffer {
                id,
                key: &record.key,
                interpretation: member.interpretation,
            })
        })
    }

    pub(super) fn resource_data(&self, id: BufferId) -> Option<Arc<crate::resource::ResourceData>> {
        self.record(id).ok()?.resource.clone()
    }

    pub(super) fn attach_window(
        &mut self,
        runtime: RuntimeId,
    ) -> Result<WindowAttachment, IdentityError> {
        if !self.is_active(runtime) {
            return Err(IdentityError::Unavailable);
        }
        let incarnation = self.nonce()?;
        let member = self
            .record(runtime.buffer)?
            .runtimes
            .iter()
            .find(|m| m.nonce == runtime.nonce)
            .ok_or(IdentityError::InvalidRuntime)?;
        member.cell.windows.fetch_add(1, Ordering::AcqRel);
        Ok(WindowAttachment {
            incarnation,
            runtime,
            cell: member.cell.clone(),
        })
    }
    pub(super) fn window_applicable(&self, attachment: &WindowAttachment) -> bool {
        self.resource_applicable(attachment.runtime)
            && self
                .record(attachment.runtime.buffer)
                .is_ok_and(|record| record.active_nonce == Some(attachment.runtime.nonce))
            && attachment.cell.phase.load(Ordering::Acquire) != Phase::Revoked as u8
    }

    pub(super) fn with_registered<T, R>(
        &mut self,
        provider: &Registered<T>,
        f: impl FnOnce(&T) -> R,
    ) -> Result<R, IdentityError> {
        if self.validate(provider.lease.runtime())? != Availability::Ui {
            return Err(IdentityError::Unavailable);
        }
        Ok(f(&provider.payload))
    }
    pub(super) fn interpretation(
        &mut self,
        runtime: RuntimeId,
    ) -> Result<&'static crate::mode::MajorMode, IdentityError> {
        self.validate(runtime)?;
        Ok(self
            .record(runtime.buffer)?
            .runtimes
            .iter()
            .find(|m| m.nonce == runtime.nonce)
            .ok_or(IdentityError::InvalidRuntime)?
            .interpretation)
    }
    /// Borrow canonical identity without cloning its resource key or reconciling owners.
    pub(super) fn is_canonical(&self, id: BufferId) -> bool {
        self.record(id)
            .is_ok_and(|record| self.canonical.get(&record.key) == Some(&id))
    }
    pub(super) fn resource_snapshot(&self, id: BufferId) -> Option<&ResourceKey> {
        self.record(id).ok().map(|record| &record.key)
    }
    pub(super) fn resource(&mut self, id: BufferId) -> Result<&ResourceKey, IdentityError> {
        self.reconcile(id)?;
        Ok(&self.record(id)?.key)
    }
    pub(super) fn canonical(&mut self, key: &ResourceKey) -> Option<BufferId> {
        let id = *self.canonical.get(key)?;
        self.reconcile(id).ok()?;
        Some(id)
    }
    /// The canonical buffer for `key`, borrowed without reconciling owners.
    pub(super) fn canonical_snapshot(
        &self,
        path: &std::path::Path,
        revision: Option<&str>,
    ) -> Option<BufferId> {
        self.canonical
            .iter()
            .find(|(key, _)| key.0 == path && key.1.as_deref() == revision)
            .map(|(_, id)| *id)
    }
    pub(super) fn set_canonical(&mut self, id: BufferId) -> Result<(), IdentityError> {
        self.reconcile(id)?;
        let key = self.record(id)?.key.clone();
        self.canonical.insert(key, id);
        self.index_identity(id);
        Ok(())
    }
    /// The canonical live buffer another spelling of `identity` already
    /// opened (window plan, =decision-resource-alias-identity=).
    pub(super) fn aliased(
        &mut self,
        identity: &crate::resource::LocalIdentity,
    ) -> Option<BufferId> {
        let id = *self.identities.get(identity)?;
        self.reconcile(id).ok()?;
        (self.is_canonical(id) && self.has_identity(id, Some(identity))).then_some(id)
    }
    /// Whether `id`'s proved identity is `identity`, borrowed without I/O.
    pub(super) fn has_identity(
        &self,
        id: BufferId,
        identity: Option<&crate::resource::LocalIdentity>,
    ) -> bool {
        identity.is_some()
            && self
                .record(id)
                .is_ok_and(|record| record.identity.as_ref() == identity)
    }
    pub(super) fn validate_return<T>(
        &mut self,
        provider: &CheckedOut<T>,
    ) -> Result<(), IdentityError> {
        if !self.resource_applicable(provider.runtime()) {
            return Err(IdentityError::StaleResource);
        }
        if self.validate(provider.runtime())? != Availability::CheckedOut {
            return Err(IdentityError::Unavailable);
        }
        Ok(())
    }
    pub(super) fn commit_return(&mut self, lease: &ProviderLease) -> Result<(), IdentityError> {
        if !self.resource_applicable(lease.runtime()) {
            return Err(IdentityError::StaleResource);
        }
        if self.validate(lease.runtime())? != Availability::CheckedOut {
            return Err(IdentityError::Unavailable);
        }
        lease
            .cell
            .phase
            .compare_exchange(
                Phase::Worker as u8,
                Phase::Ui as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| IdentityError::Unavailable)
    }
    pub(super) fn kill(&mut self, id: BufferId) -> Result<(), IdentityError> {
        for runtime in &self.record(id)?.runtimes {
            runtime
                .cell
                .phase
                .store(Phase::Revoked as u8, Ordering::Release);
        }
        self.retire(id)
    }
}

impl<T> std::ops::Deref for Provider<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.payload()
    }
}
impl<T> std::ops::DerefMut for Provider<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.payload_mut()
    }
}

#[cfg(test)]
mod worker_tests;
