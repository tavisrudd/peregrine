//! Loading artifacts into an engine, and the cache lookup and
//! compile-and-store built on it.

use std::sync::Arc;

use wasmtime::component::Component;
use wasmtime::{Engine, Module};

use crate::cache::{ArtifactCache, Miss};
use crate::compile::Compile;
use crate::settings::{Kind, Settings};

/// A loaded artifact, ready for `instantiate_pre`.
#[derive(Clone)]
pub enum Loaded {
    Component(Component),
    Module(Module),
}

/// Why Wasmtime would not load an artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The artifact does not fit this engine's instance pool limits (its
    /// memories, tables or instance size). Recompiling cannot help: the
    /// extension is declined and its artifact kept.
    Limits(String),
    /// Anything else: header, version or engine settings.
    Artifact(String),
}

/// The texts of Wasmtime 50.0.1's pool-limit refusals at load: per-module
/// checks (memory, table and instance size) carry the first as context;
/// per-component counts (core instances, memories, tables) end with the
/// second. Each has a test, so an upgrade that rewords one fails it.
const POOL_LIMITS: [&str; 2] = [
    "does not fit in pooling allocator requirements",
    "in the pooling allocator",
];

/// Deserialize an artifact held in memory.
///
/// The bytes must come from [`Compile`], directly or through the cache's
/// verified read; anything else may crash the process.
pub fn load_bytes(engine: &Engine, kind: Kind, bytes: &[u8]) -> Result<Loaded, Refusal> {
    // SAFETY: the bytes are a `Compile` output, either just produced or read
    // back through `ArtifactCache::read_verified`, whose checksum covers
    // every byte written by `ArtifactCache::store`. Wasmtime checks the
    // header and engine compatibility itself. Deserializing from memory
    // copies the code, so later changes to the file cannot reach it.
    let loaded = unsafe {
        match kind {
            Kind::Component => Component::deserialize(engine, bytes).map(Loaded::Component),
            Kind::Module => Module::deserialize(engine, bytes).map(Loaded::Module),
        }
    };
    loaded.map_err(|e| {
        let reason = format!("{e:#}");
        if POOL_LIMITS.iter().any(|text| reason.contains(text)) {
            Refusal::Limits(reason)
        } else {
            Refusal::Artifact(reason)
        }
    })
}

/// What a lookup found.
pub enum Found {
    Hit(Loaded),
    Miss(Miss),
    /// An intact artifact this engine's limits refuse; the entry is kept.
    Declined(String),
}

/// One component or module a preparation needs.
#[derive(Clone)]
pub struct Request {
    pub settings: Settings,
    /// The [`crate::content_hash`] of `wasm`, computed at install time.
    pub content: String,
    pub wasm: Arc<[u8]>,
}

/// How a ready artifact was obtained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Hit,
    /// Compiled after `miss` and loaded from the compiled bytes. `stored` is
    /// the store's error, if any: the artifact runs but is not cached.
    Compiled {
        miss: Miss,
        stored: Result<(), String>,
    },
}

/// The result for one [`Request`].
pub enum Prepared {
    Ready {
        artifact: Loaded,
        outcome: Outcome,
    },
    /// The engine's limits refuse this extension.
    Declined(String),
    /// The request is malformed, or the compile or load failed.
    Failed(String),
    /// Cancelled before its compile started.
    Cancelled,
}

impl ArtifactCache {
    /// Read, verify and load a cached artifact. A damaged or refused entry
    /// is removed so that a compile replaces it.
    pub fn lookup(&self, engine: &Engine, settings: Settings, content: &str) -> Found {
        let entry = match self.entry(settings, content) {
            Ok(entry) => entry,
            Err(e) => return Found::Miss(Miss::Damaged(e)),
        };
        let verified = match self.read_verified(&entry) {
            Ok(verified) => verified,
            Err(miss) => return Found::Miss(miss),
        };
        match load_bytes(engine, settings.kind, &verified.bytes) {
            Ok(loaded) => Found::Hit(loaded),
            Err(Refusal::Limits(reason)) => Found::Declined(reason),
            Err(Refusal::Artifact(reason)) => Found::Miss(self.refuse(&entry, verified, reason)),
        }
    }

    /// Prepare every request of one preparation: look each up, then compile
    /// the misses one after another, store each and load it from the bytes
    /// just compiled. `cancelled` is checked before each lookup and each
    /// compile; Wasmtime cannot stop a compile already running.
    ///
    /// Blocks for as long as the compiles take; the viewer runs it as one
    /// low-priority worker job.
    pub fn ensure_all(
        &self,
        compiler: &dyn Compile,
        engine: &Engine,
        requests: &[Request],
        cancelled: &dyn Fn() -> bool,
    ) -> Vec<Prepared> {
        let mut prepared = Vec::with_capacity(requests.len());
        let mut misses = Vec::new();
        for (index, request) in requests.iter().enumerate() {
            if cancelled() {
                prepared.resize_with(requests.len(), || Prepared::Cancelled);
                return prepared;
            }
            match self.lookup(engine, request.settings, &request.content) {
                Found::Hit(artifact) => prepared.push(Prepared::Ready {
                    artifact,
                    outcome: Outcome::Hit,
                }),
                Found::Declined(reason) => prepared.push(Prepared::Declined(reason)),
                Found::Miss(miss) => {
                    misses.push((index, miss));
                    prepared.push(Prepared::Cancelled);
                }
            }
        }
        for (index, miss) in misses {
            if cancelled() {
                break;
            }
            prepared[index] = self.compile_and_store(compiler, engine, &requests[index], miss);
        }
        prepared
    }

    fn compile_and_store(
        &self,
        compiler: &dyn Compile,
        engine: &Engine,
        request: &Request,
        miss: Miss,
    ) -> Prepared {
        let entry = match self.entry(request.settings, &request.content) {
            Ok(entry) => entry,
            Err(e) => return Prepared::Failed(e),
        };
        let artifact = match compiler.compile(&request.wasm, request.settings) {
            Ok(artifact) => artifact,
            Err(e) => return Prepared::Failed(format!("compile: {e}")),
        };
        // Stored before loading, so an artifact the pool declines is kept
        // and the next lookup declines it without compiling again.
        let stored = self.store(&entry, &artifact);
        match load_bytes(engine, request.settings.kind, &artifact) {
            Ok(artifact) => Prepared::Ready {
                artifact,
                outcome: Outcome::Compiled { miss, stored },
            },
            Err(Refusal::Limits(reason)) => Prepared::Declined(reason),
            Err(Refusal::Artifact(reason)) => {
                Prepared::Failed(format!("fresh artifact refused: {reason}"))
            }
        }
    }
}

#[cfg(all(test, feature = "cranelift"))]
mod tests;
