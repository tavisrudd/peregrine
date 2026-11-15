use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::cache::{Entry, content_hash};
use crate::compile::InProcess;
use crate::fixture;
use crate::settings::{Compiler, Mode};

const COMPONENT: Settings = Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Component);
const MODULE: Settings = Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Module);

/// Counts compiles, so tests can tell a hit from a recompile.
#[derive(Default)]
struct Counting {
    inner: InProcess,
    compiles: AtomicUsize,
}

impl Compile for Counting {
    fn compile(&self, wasm: &[u8], settings: Settings) -> Result<Vec<u8>, String> {
        self.compiles.fetch_add(1, Ordering::SeqCst);
        self.inner.compile(wasm, settings)
    }
}

fn engine(settings: Settings) -> Engine {
    Engine::new(&settings.config()).unwrap()
}

/// An engine with an instance pool whose memories hold one page, and whose
/// components may hold one memory each.
fn pooled_engine(settings: Settings) -> Engine {
    let mut pool = wasmtime::PoolingAllocationConfig::new();
    pool.total_component_instances(2)
        .total_core_instances(4)
        .total_memories(4)
        .total_tables(4)
        .max_memories_per_component(1)
        .max_memory_size(1 << 16);
    let mut config = settings.config();
    config.allocation_strategy(wasmtime::InstanceAllocationStrategy::Pooling(pool));
    Engine::new(&config).unwrap()
}

fn request(settings: Settings, wasm: Vec<u8>) -> Request {
    Request {
        settings,
        content: content_hash(&wasm),
        wasm: wasm.into(),
    }
}

fn ensure(
    cache: &ArtifactCache,
    compiler: &dyn Compile,
    engine: &Engine,
    request: &Request,
) -> Outcome {
    match cache
        .ensure_all(compiler, engine, std::slice::from_ref(request), &|| false)
        .pop()
        .unwrap()
    {
        Prepared::Ready { outcome, .. } => outcome,
        Prepared::Declined(reason) => panic!("declined: {reason}"),
        Prepared::Failed(reason) => panic!("failed: {reason}"),
        Prepared::Cancelled => panic!("cancelled"),
    }
}

fn compiled_after(outcome: Outcome) -> Miss {
    match outcome {
        Outcome::Compiled { miss, stored } => {
            stored.unwrap();
            miss
        }
        Outcome::Hit => panic!("expected a recompile, got a hit"),
    }
}

fn entry_of(cache: &ArtifactCache, request: &Request) -> Entry {
    cache.entry(request.settings, &request.content).unwrap()
}

#[test]
fn compiled_artifact_loads_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let compiler = Counting::default();
    for (settings, wasm) in [
        (COMPONENT, fixture::component(b"restart", None)),
        (MODULE, fixture::module(b"restart", None)),
    ] {
        let engine = engine(settings);
        let request = request(settings, wasm);
        let cache = ArtifactCache::new(dir.path().join("wasm"));
        assert_eq!(
            compiled_after(ensure(&cache, &compiler, &engine, &request)),
            Miss::Absent
        );
        // A new cache value over the same directory stands in for a restart.
        let reopened = ArtifactCache::new(dir.path().join("wasm"));
        assert_eq!(
            ensure(&reopened, &compiler, &engine, &request),
            Outcome::Hit
        );
    }
    assert_eq!(compiler.compiles.load(Ordering::SeqCst), 2);
}

#[test]
fn damaged_entries_are_refused_and_recompiled() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    let compiler = InProcess::default();
    let engine = engine(COMPONENT);
    let request = request(COMPONENT, fixture::component(b"damage", Some(1)));
    ensure(&cache, &compiler, &engine, &request);
    let entry = entry_of(&cache, &request);
    type Damage = fn(&Entry);
    let cases: [(&str, Damage); 4] = [
        ("byte flipped a third in", |entry| {
            let mut bytes = std::fs::read(&entry.artifact).unwrap();
            let third = bytes.len() / 3;
            bytes[third] ^= 0x40;
            std::fs::write(&entry.artifact, bytes).unwrap();
        }),
        ("truncated", |entry| {
            let bytes = std::fs::read(&entry.artifact).unwrap();
            std::fs::write(&entry.artifact, &bytes[..bytes.len() / 2]).unwrap();
        }),
        ("missing sum", |entry| {
            std::fs::remove_file(&entry.sum).unwrap()
        }),
        ("wrong sum", |entry| {
            std::fs::write(&entry.sum, "crc32:00000000").unwrap()
        }),
    ];
    for (name, damage) in cases {
        damage(&entry);
        match compiled_after(ensure(&cache, &compiler, &engine, &request)) {
            Miss::Damaged(_) => {}
            other => panic!("{name}: {other:?}"),
        }
        assert_eq!(
            ensure(&cache, &compiler, &engine, &request),
            Outcome::Hit,
            "{name}"
        );
    }
}

#[test]
fn artifact_for_another_execution_mode_is_refused_and_recompiled() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    let compiler = InProcess::default();
    let engine = engine(COMPONENT);
    let request = request(COMPONENT, fixture::component(b"mode", None));
    // The deadline entry holds a free-mode artifact with a valid checksum:
    // only Wasmtime's own check can see the difference.
    let free = Settings {
        mode: Mode::Free,
        ..COMPONENT
    };
    let other = compiler.compile(&request.wasm, free).unwrap();
    cache.store(&entry_of(&cache, &request), &other).unwrap();
    match compiled_after(ensure(&cache, &compiler, &engine, &request)) {
        Miss::Refused(reason) => assert!(reason.contains("epoch"), "{reason}"),
        other => panic!("other mode accepted or misread: {other:?}"),
    }
    assert_eq!(ensure(&cache, &compiler, &engine, &request), Outcome::Hit);
}

#[test]
fn module_pool_limits_decline_and_keep_the_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    let compiler = Counting::default();
    let engine = pooled_engine(MODULE);
    // Two pages of initial memory against a one-page pool.
    let oversized = request(MODULE, fixture::module(b"limits", Some(2)));
    for _ in 0..2 {
        match cache.ensure_all(
            &compiler,
            &engine,
            std::slice::from_ref(&oversized),
            &|| false,
        )[0]
        {
            Prepared::Declined(ref reason) => {
                assert!(reason.contains("exceeds the limit"), "{reason}")
            }
            _ => panic!("pool limits not declined"),
        }
        assert!(entry_of(&cache, &oversized).artifact.exists());
    }
    assert_eq!(
        compiler.compiles.load(Ordering::SeqCst),
        1,
        "declined entry recompiled"
    );
    // One page fits.
    let fits = request(MODULE, fixture::module(b"limits", Some(1)));
    assert_eq!(
        compiled_after(ensure(&cache, &compiler, &engine, &fits)),
        Miss::Absent
    );
}

#[test]
fn component_pool_limits_decline_and_keep_the_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    let compiler = Counting::default();
    let engine = pooled_engine(COMPONENT);
    // Two instances of a one-memory module: two memories in one component,
    // over the per-component cap of one.
    let twice = request(
        COMPONENT,
        fixture::component_instantiating_twice(b"twice", Some(1)),
    );
    for _ in 0..2 {
        match cache.ensure_all(&compiler, &engine, std::slice::from_ref(&twice), &|| false)[0] {
            Prepared::Declined(ref reason) => {
                assert!(reason.contains("in the pooling allocator"), "{reason}")
            }
            Prepared::Failed(ref reason) => panic!("failed, not declined: {reason}"),
            _ => panic!("component pool limits not declined"),
        }
        assert!(entry_of(&cache, &twice).artifact.exists());
    }
    assert_eq!(
        compiler.compiles.load(Ordering::SeqCst),
        1,
        "declined entry recompiled"
    );
    // One instance fits.
    let once = request(COMPONENT, fixture::component(b"twice", Some(1)));
    assert_eq!(
        compiled_after(ensure(&cache, &compiler, &engine, &once)),
        Miss::Absent
    );
}

#[test]
fn cancelled_before_the_lookups_reads_and_compiles_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    let compiler = Counting::default();
    let engine = engine(COMPONENT);
    let hit = request(COMPONENT, fixture::component(b"hit", None));
    ensure(&cache, &compiler, &engine, &hit);
    let miss = request(COMPONENT, fixture::component(b"miss", None));
    let prepared = cache.ensure_all(&compiler, &engine, &[hit, miss], &|| true);
    assert!(prepared.iter().all(|p| matches!(p, Prepared::Cancelled)));
    assert_eq!(prepared.len(), 2);
    assert_eq!(compiler.compiles.load(Ordering::SeqCst), 1);
}

#[test]
fn concurrent_compiles_of_one_entry_leave_one_loadable_entry() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(COMPONENT);
    let compiler = InProcess::default();
    for round in 0..4u8 {
        let request = request(COMPONENT, fixture::component(&[b'r', round], None));
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    // Separate cache values, as two viewer processes.
                    let cache = ArtifactCache::new(dir.path().join("wasm"));
                    barrier.wait();
                    ensure(&cache, &compiler, &engine, &request)
                });
            }
        });
        let cache = ArtifactCache::new(dir.path().join("wasm"));
        assert_eq!(ensure(&cache, &compiler, &engine, &request), Outcome::Hit);
        let entry = entry_of(&cache, &request);
        let names = dir_names(entry.artifact.parent().unwrap());
        assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
    }
}

fn dir_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn one_preparation_compiles_its_misses_and_stops_when_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    let compiler = Counting::default();
    let engine = engine(COMPONENT);
    let hit = request(COMPONENT, fixture::component(b"hit", None));
    ensure(&cache, &compiler, &engine, &hit);
    let misses = [
        request(COMPONENT, fixture::component(b"one", None)),
        request(COMPONENT, fixture::component(b"two", None)),
    ];
    let all = [misses[0].clone(), hit.clone(), misses[1].clone()];
    // Cancelled once this call's first compile has run (the hit's own
    // compile above is the first count).
    let prepared = cache.ensure_all(&compiler, &engine, &all, &|| {
        compiler.compiles.load(Ordering::SeqCst) >= 2
    });
    std::assert_matches!(
        prepared[0],
        Prepared::Ready {
            outcome: Outcome::Compiled { .. },
            ..
        }
    );
    std::assert_matches!(
        prepared[1],
        Prepared::Ready {
            outcome: Outcome::Hit,
            ..
        }
    );
    std::assert_matches!(prepared[2], Prepared::Cancelled);
    assert_eq!(compiler.compiles.load(Ordering::SeqCst), 2);
    assert!(!entry_of(&cache, &misses[1]).artifact.exists());
}

#[test]
fn failures_are_values() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(COMPONENT);
    let compiler = InProcess::default();
    // Not Wasm: a compile error.
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    let bad = request(COMPONENT, b"not wasm".to_vec());
    std::assert_matches!(
        cache.ensure_all(&compiler, &engine, &[bad], &|| false)[0],
        Prepared::Failed(_)
    );
    // A malformed content hash never names a file.
    let mut malformed = request(COMPONENT, fixture::component(b"x", None));
    malformed.content = "../x".into();
    std::assert_matches!(
        cache.ensure_all(&compiler, &engine, &[malformed], &|| false)[0],
        Prepared::Failed(_)
    );
    // An unwritable cache: the artifact still runs, uncached.
    let file = dir.path().join("file");
    std::fs::write(&file, b"").unwrap();
    let unwritable = ArtifactCache::new(file.join("wasm"));
    let good = request(COMPONENT, fixture::component(b"y", None));
    for _ in 0..2 {
        match ensure(&unwritable, &compiler, &engine, &good) {
            Outcome::Compiled {
                miss: Miss::Absent,
                stored: Err(_),
            } => {}
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn several_components_compile_in_parallel_with_the_bytes_of_one_thread() {
    let requests: Vec<Request> = (0..4u8)
        .map(|salt| request(COMPONENT, fixture::component(&[b'p', salt], Some(1))))
        .chain([request(MODULE, fixture::module(b"pm", None))])
        .collect();
    let artifacts = |threads: usize| -> Vec<Vec<u8>> {
        let dir = tempfile::tempdir().unwrap();
        let cache = ArtifactCache::new(dir.path().join("wasm"));
        let compiler = InProcess::new(crate::CompilePool::new(threads, None));
        let component = engine(COMPONENT);
        let module = engine(MODULE);
        let mut out = Vec::new();
        for (engine, kind) in [(&component, Kind::Component), (&module, Kind::Module)] {
            let batch: Vec<Request> = requests
                .iter()
                .filter(|r| r.settings.kind == kind)
                .cloned()
                .collect();
            for prepared in cache.ensure_all(&compiler, engine, &batch, &|| false) {
                std::assert_matches!(
                    prepared,
                    Prepared::Ready {
                        outcome: Outcome::Compiled { stored: Ok(()), .. },
                        ..
                    }
                );
            }
            out.extend(
                batch
                    .iter()
                    .map(|r| std::fs::read(entry_of(&cache, r).artifact).unwrap()),
            );
        }
        out
    };
    // Thread count is not part of the cache key: it must not change a byte.
    assert_eq!(artifacts(2), artifacts(1));
}

#[test]
fn a_preparation_of_cached_requests_starts_no_compile_threads() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    let engine = engine(COMPONENT);
    let requests = [
        request(COMPONENT, fixture::component(b"warm one", None)),
        request(COMPONENT, fixture::component(b"warm two", None)),
    ];
    cache.ensure_all(&InProcess::default(), &engine, &requests, &|| false);
    // A fresh session's compiler, every lookup a hit.
    let fresh = InProcess::default();
    for prepared in cache.ensure_all(&fresh, &engine, &requests, &|| false) {
        std::assert_matches!(
            prepared,
            Prepared::Ready {
                outcome: Outcome::Hit,
                ..
            }
        );
    }
    assert!(
        !fresh.pool_started(),
        "an all-hit preparation started the pool"
    );
}
