use std::sync::Mutex;
use std::thread::ThreadId;

use pere_ext::{content_hash, Compiler, InProcess, Kind, Mode, Outcome, Settings};

use super::*;

const SETTINGS: Settings = Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Module);

/// Records the thread each compile ran on.
#[derive(Default)]
struct Recording {
    inner: InProcess,
    threads: Mutex<Vec<ThreadId>>,
}

impl Compile for Recording {
    fn compile(&self, wasm: &[u8], settings: Settings) -> Result<Vec<u8>, String> {
        self.threads
            .lock()
            .unwrap()
            .push(std::thread::current().id());
        self.inner.compile(wasm, settings)
    }
}

fn outcomes(job: &WorkerJob<Vec<Prepared>>) -> Vec<Outcome> {
    job.wait_result()
        .unwrap()
        .into_iter()
        .map(|prepared| match prepared {
            Prepared::Ready { outcome, .. } => outcome,
            Prepared::Declined(reason) | Prepared::Failed(reason) => panic!("{reason}"),
            Prepared::Cancelled => panic!("cancelled"),
        })
        .collect()
}

#[test]
fn prepare_compiles_misses_off_the_calling_thread() {
    let dir = tempfile::tempdir().unwrap();
    let cache = Arc::new(ArtifactCache::new(dir.path().join("wasm")));
    let recording = Arc::new(Recording::default());
    let compiler: Arc<dyn Compile> = recording.clone();
    let engine = Engine::new(&SETTINGS.config()).unwrap();
    // The empty core module.
    let wasm = b"\0asm\x01\0\0\0";
    let requests = vec![Request {
        settings: SETTINGS,
        content: content_hash(wasm),
        wasm: wasm.as_slice().into(),
    }];
    let prepare = || {
        prepare(
            cache.clone(),
            compiler.clone(),
            engine.clone(),
            requests.clone(),
        )
    };
    assert!(matches!(
        outcomes(&prepare())[..],
        [Outcome::Compiled { .. }]
    ));
    assert_eq!(outcomes(&prepare()), [Outcome::Hit]);
    let threads = recording.threads.lock().unwrap();
    assert_eq!(threads.len(), 1, "a hit compiled again");
    assert_ne!(
        threads[0],
        std::thread::current().id(),
        "compiled on the calling thread"
    );
}
