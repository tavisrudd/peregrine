use super::*;
use crate::compile::{Compile, InProcess};
use crate::fixture;
use crate::load::{Loaded, load_bytes};
use crate::settings::{Compiler, Mode};

const COMPONENT: Settings = Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Component);

fn loads(engine: &Engine) {
    let artifact = InProcess::default()
        .compile(&fixture::component(b"runtime", Some(1)), COMPONENT)
        .unwrap();
    std::assert_matches!(
        load_bytes(engine, Kind::Component, &artifact),
        Ok(Loaded::Component(_))
    );
}

#[test]
fn compiled_artifacts_load_into_the_pooled_runtime_engine() {
    let (engine, allocator) = runtime_engine(COMPONENT, Pool::DEFAULT).unwrap();
    assert_eq!(allocator, Allocator::Pooled);
    loads(&engine);
}

#[test]
fn a_pool_too_large_to_reserve_falls_back_to_on_demand_allocation() {
    // 65,536 slots of about 4 GiB each need far more than the 128 TiB a
    // 64-bit Linux process can map.
    let pool = Pool {
        slots: 1 << 16,
        ..Pool::DEFAULT
    };
    let (engine, allocator) = runtime_engine(COMPONENT, pool).unwrap();
    let Allocator::OnDemand { reason } = allocator else {
        panic!("the pool was reserved");
    };
    assert!(!reason.is_empty());
    loads(&engine);
}

#[test]
fn the_runtime_refuses_settings_it_cannot_interrupt() {
    for settings in [
        Settings::new(Mode::Free, Compiler::Cranelift, Kind::Component),
        Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Module),
    ] {
        let error = runtime_engine(settings, Pool::DEFAULT).err().unwrap();
        assert!(error.contains(settings.encode()), "{error}");
    }
}

#[test]
fn the_call_fixture_runs_on_the_runtime_engine() {
    let (engine, _) = runtime_engine(COMPONENT, Pool::DEFAULT).unwrap();
    let artifact = InProcess::default()
        .compile(&fixture::calls(), COMPONENT)
        .unwrap();
    let Ok(Loaded::Component(component)) = load_bytes(&engine, Kind::Component, &artifact) else {
        panic!("the fixture did not load");
    };
    let linker = wasmtime::component::Linker::<()>::new(&engine);
    let mut store = wasmtime::Store::new(&engine, ());
    store.set_epoch_deadline(u64::MAX / 2);
    let instance = linker.instantiate(&mut store, &component).unwrap();
    let noop = instance
        .get_typed_func::<(), (u32,)>(&mut store, "noop")
        .unwrap();
    assert_eq!(noop.call(&mut store, ()).unwrap(), (7,));
    for name in &fixture::CALLS[1..] {
        assert!(instance.get_func(&mut store, name).is_some(), "{name}");
    }
    let panic = instance
        .get_typed_func::<(), ()>(&mut store, "panic")
        .unwrap();
    let error = panic.call(&mut store, ()).unwrap_err();
    assert_eq!(
        error.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::UnreachableCodeReached)
    );
}
