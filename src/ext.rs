//! The viewer's side of the WebAssembly extension host, built only with the
//! `ext` feature. The pieces that need only Wasmtime (settings, the compile
//! interface, artifact loading and the artifact cache) live in the
//! `pere-ext` crate; this module adapts them to viewer types such as
//! [`WorkerJob`].
// Nothing in the viewer calls the host until the outline capability (C1112).
#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the first caller is the outline capability (C1112)"
    )
)]

pub(crate) mod call;
pub(crate) mod host;
mod ticker;

use std::sync::Arc;

use pere_ext::{ArtifactCache, Compile, Prepared, Request};

use host::Host;

use crate::worker::{WorkerJob, WorkerPermit};

/// Prepare every artifact one preparation needs, in one low-priority worker
/// job, on the host's runtime engine (created by this job if it is the
/// first use): look each up in the cache, then compile the misses one after another
/// and store them. Nothing runs on the calling thread. Dropping or cancelling
/// the job skips the compiles not yet started; one already running finishes
/// and its result is dropped.
pub(crate) fn prepare(
    host: Arc<Host>,
    cache: Arc<ArtifactCache>,
    compiler: Arc<dyn Compile>,
    requests: Vec<Request>,
) -> WorkerJob<Vec<Prepared>> {
    WorkerJob::spawn_low_priority("Extension compile", move |permit: &WorkerPermit| {
        let engine = host.engine(permit)?;
        Ok(cache.ensure_all(compiler.as_ref(), engine, &requests, &|| permit.cancelled()))
    })
}

#[cfg(test)]
mod tests;
