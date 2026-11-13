//! The runtime engine: the engine that runs guest code. It starts from
//! [`Settings::config`], the one configuration that decides compiled code,
//! and adds only what leaves that code unchanged (the instance allocator and
//! its limits), so every artifact the compiler makes for the same settings
//! loads into it.

use wasmtime::{Engine, InstanceAllocationStrategy, PoolingAllocationConfig};

use crate::settings::{Kind, Settings};

/// The instance pool of a runtime engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pool {
    /// Instance slots: component instances, core instances, memories and
    /// tables each get this many. A fresh instance serves each guest call,
    /// so this bounds the calls running at once, not the extensions loaded.
    pub slots: u32,
    /// The largest linear memory of one instance, in bytes. The store's
    /// limiter enforces the same limit as a typed error.
    pub memory: usize,
}

impl Pool {
    /// A small pool: sixteen slots of up to 1 GiB each. Wasmtime keeps its
    /// default reservation and guard regions per slot (about 4 GiB each), so
    /// Cranelift elides bounds checks on 32-bit memories; the pool reserves
    /// about 68 GB of address space and commits none of it up front.
    pub const DEFAULT: Self = Self {
        slots: 16,
        memory: 1 << 30,
    };
}

/// Which instance allocator a runtime engine got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Allocator {
    Pooled,
    /// The pool could not be created, usually because its address-space
    /// reservation failed (a low `ulimit -v`); instances are allocated on
    /// demand instead. The compiled code is the same.
    OnDemand {
        reason: String,
    },
}

/// Create the engine that runs guest code compiled with `settings`.
///
/// Only interruptible component settings are accepted: the runtime stops a
/// runaway call through the epoch, which `Mode::Free` code never checks.
/// Creating a pooled engine maps its whole reservation; call this on a
/// worker.
pub fn runtime_engine(settings: Settings, pool: Pool) -> Result<(Engine, Allocator), String> {
    if !settings.interruptible() || settings.kind != Kind::Component {
        return Err(format!(
            "the runtime runs only interruptible components, not {}",
            settings.encode()
        ));
    }
    let mut pooling = PoolingAllocationConfig::new();
    pooling
        .total_component_instances(pool.slots)
        .total_core_instances(pool.slots)
        .total_memories(pool.slots)
        .total_tables(pool.slots)
        .max_memory_size(pool.memory);
    let mut config = runtime_config(settings);
    config.allocation_strategy(InstanceAllocationStrategy::Pooling(pooling));
    match Engine::new(&config) {
        Ok(engine) => Ok((engine, Allocator::Pooled)),
        Err(pooled) => {
            let reason = format!("{pooled:#}");
            Engine::new(&runtime_config(settings))
                .map(|engine| (engine, Allocator::OnDemand { reason }))
                .map_err(|e| format!("{e:#}"))
        }
    }
}

/// [`Settings::config`] for an engine that never compiles: with the
/// compiler linked, parallel compilation is off, so nothing done with this
/// engine (a validation, say) can start rayon's global pool. The setting
/// does not change compiled code.
fn runtime_config(settings: Settings) -> wasmtime::Config {
    #[cfg(feature = "cranelift")]
    {
        let mut config = settings.config();
        config.parallel_compilation(false);
        config
    }
    #[cfg(not(feature = "cranelift"))]
    settings.config()
}

#[cfg(all(test, feature = "cranelift"))]
mod tests;
