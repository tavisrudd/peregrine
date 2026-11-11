//! The compile interface and its in-process implementation.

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
}

/// Compiles with Cranelift in this process, one engine per settings value.
/// The engines exist only to compile; they never run guest code.
#[cfg(feature = "cranelift")]
#[derive(Default)]
pub struct InProcess {
    engines: Mutex<HashMap<Settings, wasmtime::Engine>>,
}

#[cfg(feature = "cranelift")]
impl InProcess {
    fn engine(&self, settings: Settings) -> Result<wasmtime::Engine, String> {
        let mut engines = self.engines.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(engine) = engines.get(&settings) {
            return Ok(engine.clone());
        }
        let engine = wasmtime::Engine::new(&settings.config()).map_err(|e| format!("{e:#}"))?;
        engines.insert(settings, engine.clone());
        Ok(engine)
    }
}

#[cfg(feature = "cranelift")]
impl Compile for InProcess {
    fn compile(&self, wasm: &[u8], settings: Settings) -> Result<Vec<u8>, String> {
        let engine = self.engine(settings)?;
        match settings.kind {
            Kind::Component => engine.precompile_component(wasm),
            Kind::Module => engine.precompile_module(wasm),
        }
        .map_err(|e| format!("{e:#}"))
    }
}
