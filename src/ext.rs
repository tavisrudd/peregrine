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
pub(crate) mod manifest;
pub(crate) mod outline;
mod ticker;

use std::sync::Arc;
use std::time::SystemTime;

use pere_ext::{ArtifactCache, Compile, CompilePool, InProcess, Policy, Prepared, Request};

use host::Host;

use crate::worker::{WorkerJob, WorkerPermit};

/// The session's compiler: Cranelift on [`compile_pool`].
pub(crate) fn compiler() -> Arc<dyn Compile> {
    Arc::new(InProcess::new(compile_pool()))
}

/// The compile pool: [`CompilePool::DEFAULT_THREADS`] threads at the worker
/// pool's low priority, started on the first compile.
fn compile_pool() -> CompilePool {
    CompilePool::new(
        CompilePool::DEFAULT_THREADS,
        Some(Arc::new(crate::worker::lower_priority)),
    )
}

/// Prepare every artifact one preparation needs, in one low-priority worker
/// job, on the host's runtime engine (created by this job if it is the
/// first use): look each up in the cache, then compile the misses side by
/// side on the compiler's pool and store them. Nothing runs on the calling
/// thread. Dropping or cancelling the job skips the compiles not yet
/// started; one already running finishes and is stored, and the job's
/// result is dropped. The job ends with an eviction pass over the cache
/// when one is due (at most daily).
pub(crate) fn prepare(
    host: Arc<Host>,
    cache: Arc<ArtifactCache>,
    compiler: Arc<dyn Compile>,
    requests: Vec<Request>,
) -> WorkerJob<Vec<Prepared>> {
    WorkerJob::spawn_low_priority("Extension compile", move |permit: &WorkerPermit| {
        let engine = host.engine(permit)?;
        let prepared =
            cache.ensure_all(compiler.as_ref(), engine, &requests, &|| permit.cancelled());
        // A failed or skipped pass changes nothing the preparation returns;
        // the next preparation tries again.
        let _ = cache.evict(&Policy::default(), SystemTime::now(), &|| {
            permit.cancelled()
        });
        Ok(prepared)
    })
}

#[cfg(test)]
mod tests;
