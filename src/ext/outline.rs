//! Worker-only outline adapter. Installation and guest execution retain their
//! existing host owners; decoded symbols use the ordinary outline pipeline.
use super::{
    call::Policy,
    host::{Extension, Host},
};
use crate::worker::WorkerPermit;
use pere_ext::wasmtime::component::{ComponentType, Lift, WasmList};
use pere_syntax::outline::{Outcome, Symbols};
use std::sync::Arc;

mod decode;
#[cfg(test)]
pub(crate) mod tests;

#[derive(ComponentType, Lift)]
#[component(record)]
#[component(wasmtime_crate = pere_ext::wasmtime)]
struct Packed {
    words: WasmList<u32>,
    heap: WasmList<u8>,
}

pub(crate) struct GuestOutline {
    pub(crate) host: Arc<Host>,
    pub(crate) installed: Arc<Extension>,
    #[cfg(test)]
    pub(crate) calls: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(crate) reserve_qualified: pere_syntax::outline::qualification::Reservation,
}
impl GuestOutline {
    pub(crate) fn new(host: Arc<Host>, extension: Arc<Extension>) -> Self {
        Self {
            host,
            installed: extension,
            #[cfg(test)]
            calls: Default::default(),
            #[cfg(test)]
            reserve_qualified: pere_syntax::outline::qualification::reserve,
        }
    }
}
impl Symbols for GuestOutline {
    fn requires_worker(&self) -> bool {
        true
    }
    fn symbols(&self, source: &[u8]) -> Outcome {
        let permit = WorkerPermit::current().ok_or("Guest outline requires a worker")?;
        self.host
            .call(
                &permit,
                &self.installed,
                "outline",
                Policy::Permit,
                |store, instance| {
                    let (_, index) = instance
                        .get_export(&mut *store, None, "peregrine:ext/outline@0.1.0")
                        .ok_or_else(|| {
                            pere_ext::wasmtime::Error::msg("Missing outline interface")
                        })?;
                    let (_, function) = instance
                        .get_export(&mut *store, Some(&index), "symbols")
                        .ok_or_else(|| {
                        pere_ext::wasmtime::Error::msg("Missing outline symbols")
                    })?;
                    let function =
                        instance.get_typed_func::<(&[u8],), (Packed,)>(&mut *store, function)?;
                    #[cfg(test)]
                    self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let (answer,) = function.call(&mut *store, (source,))?;
                    decode::decode(
                        answer.words.as_le_slice(&*store),
                        answer.heap.as_le_slice(&*store),
                        source,
                        &permit,
                        {
                            #[cfg(test)]
                            {
                                self.reserve_qualified
                            }
                            #[cfg(not(test))]
                            {
                                pere_syntax::outline::qualification::reserve
                            }
                        },
                    )
                    .map_err(pere_ext::wasmtime::Error::msg)
                },
            )
            .map_err(|error| error.to_string())
    }
}
