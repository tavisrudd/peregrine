//! The parts of peregrine's WebAssembly extension host that need only
//! Wasmtime, not the viewer: the engine settings an artifact depends on, the
//! compile interface, artifact loading and the cache of compiled artifacts.
//!
//! The runtime only ever loads serialized artifacts. [`Compile`] is the one
//! way to make them (Wasm bytes and [`Settings`] in, an artifact out), so a
//! separate compile helper can later replace the Cranelift compiler linked
//! in through the `cranelift` feature.
//!
//! Every function here is synchronous and does file I/O or compiles: call
//! it from a worker, never from the UI thread. The viewer's wrapper in
//! `src/ext.rs` runs [`ArtifactCache::ensure_all`] as a low-priority job.
//!
//! Without features the crate builds only the Wasmtime-free half: settings,
//! the cache layout, the checksum, the verified read, the atomic store and
//! eviction. The `cranelift` feature adds the compiler and its private
//! rayon pool ([`CompilePool`]).

mod cache;
mod compile;
#[cfg(feature = "wasmtime")]
mod load;
#[cfg(feature = "cranelift")]
mod pool;
#[cfg(feature = "wasmtime")]
mod runtime;
mod settings;

pub use cache::{
    content_hash, valid_content_hash, ArtifactCache, Entry, Eviction, Miss, Policy, Verified,
};
pub use compile::Compile;
#[cfg(feature = "cranelift")]
pub use compile::InProcess;
#[cfg(feature = "wasmtime")]
pub use load::{load_bytes, Found, Loaded, Outcome, Prepared, Refusal, Request};
#[cfg(feature = "cranelift")]
pub use pool::{CompilePool, ThreadStart};
#[cfg(feature = "cranelift")]
#[doc(hidden)]
pub use rayon;
#[cfg(feature = "wasmtime")]
pub use runtime::{runtime_engine, Allocator, Pool};
pub use settings::{Compiler, Kind, Mode, Settings};
#[cfg(feature = "wasmtime")]
pub use wasmtime;

/// The Wasmtime version this crate is built against, exactly as locked. An
/// artifact records only Wasmtime's major version, so the full version is
/// part of every cache key: an upgrade starts a new directory instead of
/// reusing artifacts from the old one. A test checks it against Cargo.lock.
pub const WASMTIME_VERSION: &str = "50.0.1";

#[cfg(feature = "cranelift")]
#[doc(hidden)]
pub mod fixture;
