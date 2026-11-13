//! The compile interface and its in-process implementation.

#[cfg(feature = "cranelift")]
use crate::pool::CompilePool;
#[cfg(feature = "cranelift")]
use crate::settings::Kind;
use crate::settings::Settings;
#[cfg(feature = "cranelift")]
use std::collections::HashMap;
#[cfg(feature = "cranelift")]
use std::sync::Mutex;

/// The one compile interface: Wasm bytes and engine settings in, a
/// serialized artifact out. Nothing else in the host compiles. An
/// implementation may block for seconds; callers run it on a worker.
pub trait Compile: Send + Sync {
    fn compile(&self, wasm: &[u8], settings: Settings) -> Result<Vec<u8>, String>;

    /// Compile each item of `batch` and report each result to `done`, on
    /// the calling thread, under its index. `cancelled` is asked on the
    /// calling thread before each compile starts; a compile it stops is not
    /// reported. The default compiles one after another.
    fn compile_each(
        &self,
        batch: &[(&[u8], Settings)],
        cancelled: &dyn Fn() -> bool,
        done: &mut dyn FnMut(usize, Result<Vec<u8>, String>),
    ) {
        for (index, (wasm, settings)) in batch.iter().enumerate() {
            if cancelled() {
                return;
            }
            done(index, self.compile(wasm, *settings));
        }
    }
}

/// Compiles with Cranelift in this process, one engine per settings value,
/// every compile on its private [`CompilePool`]. The engines exist only to
/// compile; they never run guest code.
#[cfg(feature = "cranelift")]
pub struct InProcess {
    engines: Mutex<HashMap<Settings, wasmtime::Engine>>,
    pool: CompilePool,
}

#[cfg(feature = "cranelift")]
impl Default for InProcess {
    /// [`CompilePool::DEFAULT_THREADS`] threads at the caller's priority.
    fn default() -> Self {
        Self::new(CompilePool::new(CompilePool::DEFAULT_THREADS, None))
    }
}

#[cfg(feature = "cranelift")]
impl InProcess {
    /// A compiler that runs every compile on `pool`.
    pub fn new(pool: CompilePool) -> Self {
        Self {
            engines: Mutex::default(),
            pool,
        }
    }

    /// Whether the pool has started its threads.
    #[cfg(test)]
    pub(crate) fn pool_started(&self) -> bool {
        self.pool.started()
    }

    fn engine(&self, settings: Settings) -> Result<wasmtime::Engine, String> {
        let mut engines = self.engines.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(engine) = engines.get(&settings) {
            return Ok(engine.clone());
        }
        let engine = wasmtime::Engine::new(&settings.config()).map_err(|e| format!("{e:#}"))?;
        engines.insert(settings, engine.clone());
        Ok(engine)
    }

    /// One compile; call it only on the pool, where Wasmtime's parallel
    /// compilation finds this pool rather than rayon's global one.
    fn compile_here(&self, wasm: &[u8], settings: Settings) -> Result<Vec<u8>, String> {
        let engine = self.engine(settings)?;
        match settings.kind {
            Kind::Component => engine.precompile_component(wasm),
            Kind::Module => engine.precompile_module(wasm),
        }
        .map_err(|e| format!("{e:#}"))
    }
}

#[cfg(feature = "cranelift")]
impl Compile for InProcess {
    fn compile(&self, wasm: &[u8], settings: Settings) -> Result<Vec<u8>, String> {
        self.pool.install(|| self.compile_here(wasm, settings))?
    }

    /// Compiles side by side on the pool; see [`CompilePool::run_each`].
    fn compile_each(
        &self,
        batch: &[(&[u8], Settings)],
        cancelled: &dyn Fn() -> bool,
        done: &mut dyn FnMut(usize, Result<Vec<u8>, String>),
    ) {
        let compile = |index: usize| {
            let (wasm, settings) = batch[index];
            self.compile_here(wasm, settings)
        };
        self.pool.run_each(batch.len(), &compile, cancelled, done);
    }
}
