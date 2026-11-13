//! Wasmtime's parallel compilation must never reach rayon's global pool
//! (one normal-priority thread per CPU). Its own process: the global pool
//! can be built only if nothing started it before.
#![cfg(feature = "cranelift")]

use std::sync::Arc;

use pere_ext::wasmtime::Engine;
use pere_ext::{content_hash, fixture, ArtifactCache, Compile, InProcess, Request};
use pere_ext::{Compiler, Kind, Mode, Settings};

#[test]
fn compiles_leave_rayons_global_pool_unstarted() {
    let component = Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Component);
    let module = Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Module);
    let compiler = InProcess::default();
    // The single entry point.
    compiler
        .compile(&fixture::component(b"one", Some(1)), component)
        .unwrap();
    compiler
        .compile(&fixture::module(b"one", None), module)
        .unwrap();
    // The batch entry point, through the cache.
    let dir = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    for (settings, wasm) in [
        (component, fixture::component(b"two", Some(1))),
        (module, fixture::module(b"two", None)),
    ] {
        let engine = Engine::new(&settings.config()).unwrap();
        let request = Request {
            settings,
            content: content_hash(&wasm),
            wasm: Arc::from(wasm),
        };
        let prepared = cache.ensure_all(&compiler, &engine, &[request.clone(), request], &|| false);
        assert_eq!(prepared.len(), 2);
    }
    rayon_global_pool_is_unstarted();
}

fn rayon_global_pool_is_unstarted() {
    // `build_global` fails once the global pool exists.
    assert!(
        pere_ext::rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build_global()
            .is_ok(),
        "a compile started rayon's global pool"
    );
}
