use super::*;
use crate::settings::{Compiler, Kind, Mode};
use std::time::{Instant, SystemTime};

const SETTINGS: Settings = Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Component);

fn artifact() -> Vec<u8> {
    (0..4096u32).map(|i| (i * 31 % 251) as u8).collect()
}

fn stored(dir: &Path) -> (ArtifactCache, Entry, Vec<u8>) {
    let cache = ArtifactCache::new(dir.join("wasm"));
    let bytes = artifact();
    let entry = cache.entry(SETTINGS, &content_hash(b"wasm")).unwrap();
    cache.store(&entry, &bytes).unwrap();
    (cache, entry, bytes)
}

fn damaged(result: Result<Verified, Miss>) -> String {
    match result {
        Err(Miss::Damaged(reason)) => reason,
        Err(other) => panic!("expected damage, got {other:?}"),
        Ok(_) => panic!("damaged entry accepted"),
    }
}

#[test]
fn pinned_wasmtime_version_matches_the_lockfile() {
    let lock =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
    let mut packages = lock.split("[[package]]");
    let locked = packages
        .find_map(|package| {
            let mut lines = package.lines().map(str::trim);
            lines.find(|line| *line == "name = \"wasmtime\"")?;
            lines
                .find_map(|line| line.strip_prefix("version = \""))
                .map(|version| version.trim_end_matches('"').to_owned())
        })
        .expect("wasmtime in Cargo.lock");
    assert_eq!(
        locked, WASMTIME_VERSION,
        "upgrade WASMTIME_VERSION with Wasmtime"
    );
}

#[test]
fn layout_names_settings_engine_and_content() {
    let cache = ArtifactCache::new(PathBuf::from("/c/wasm"));
    let content = content_hash(b"wasm");
    let entry = cache.entry(SETTINGS, &content).unwrap();
    let dir = entry.artifact.parent().unwrap();
    let name = dir.file_name().unwrap().to_str().unwrap();
    let engine = name.strip_prefix("deadline-cranelift-component-").unwrap();
    assert_eq!(engine.len(), 12);
    assert!(engine.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(dir.parent().unwrap(), Path::new("/c/wasm"));
    assert_eq!(
        entry.artifact.file_name().unwrap(),
        &*format!("{content}.cwasm")
    );
    assert_eq!(entry.sum, dir.join(format!("{content}.sum")));
    let free = Settings {
        mode: Mode::Free,
        ..SETTINGS
    };
    let engine12 = |settings| {
        let name = ArtifactCache::engine_dir_name(settings);
        name[name.len() - 12..].to_owned()
    };
    assert_eq!(engine12(SETTINGS), engine);
    assert_ne!(engine12(free), engine, "settings feed the engine hash");
}

#[test]
fn content_hash_is_checked_before_it_names_a_file() {
    let cache = ArtifactCache::new(PathBuf::from("/c/wasm"));
    for bad in ["", "../../etc/passwd", &"A".repeat(64), &"a".repeat(63)] {
        assert!(cache.entry(SETTINGS, bad).is_err(), "{bad:?}");
    }
    assert!(valid_content_hash(&content_hash(b"")));
}

#[test]
fn default_root_prefers_xdg_cache_home() {
    let home = Path::new("/home/u");
    assert_eq!(
        ArtifactCache::default_root(Some(OsStr::new("/x")), Some(home)).unwrap(),
        Path::new("/x/peregrine/wasm")
    );
    assert_eq!(
        ArtifactCache::default_root(Some(OsStr::new("")), Some(home)).unwrap(),
        Path::new("/home/u/.cache/peregrine/wasm")
    );
    assert!(ArtifactCache::default_root(None, None).is_err());
}

#[test]
fn stored_entry_reads_back_through_a_new_cache_value() {
    let dir = tempfile::tempdir().unwrap();
    let (_, entry, bytes) = stored(dir.path());
    let reopened = ArtifactCache::new(dir.path().join("wasm"));
    assert_eq!(reopened.read_verified(&entry).unwrap().bytes, bytes);
    let left: Vec<_> = std::fs::read_dir(entry.artifact.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "temporary files left: {left:?}");
}

#[test]
fn absent_entry_is_a_miss_not_damage() {
    let dir = tempfile::tempdir().unwrap();
    let cache = ArtifactCache::new(dir.path().join("wasm"));
    let entry = cache.entry(SETTINGS, &content_hash(b"wasm")).unwrap();
    assert_eq!(cache.read_verified(&entry).unwrap_err(), Miss::Absent);
}

#[test]
fn damaged_entries_are_misses_left_for_the_recompile_to_replace() {
    let dir = tempfile::tempdir().unwrap();
    type Damage = fn(&Entry, &[u8]);
    let cases: [(&str, Damage); 4] = [
        ("flipped byte", |entry, bytes| {
            let mut bytes = bytes.to_vec();
            let third = bytes.len() / 3;
            bytes[third] ^= 0x40;
            std::fs::write(&entry.artifact, bytes).unwrap();
        }),
        ("truncated", |entry, bytes| {
            std::fs::write(&entry.artifact, &bytes[..bytes.len() / 2]).unwrap();
        }),
        ("missing sum", |entry, _| {
            std::fs::remove_file(&entry.sum).unwrap();
        }),
        ("wrong sum", |entry, _| {
            std::fs::write(&entry.sum, checksum(b"other")).unwrap();
        }),
    ];
    for (name, damage) in cases {
        let (cache, entry, bytes) = stored(dir.path());
        damage(&entry, &bytes);
        let reason = damaged(cache.read_verified(&entry));
        assert!(!reason.is_empty(), "{name}");
        assert!(
            entry.artifact.exists(),
            "{name}: a lookup removed the artifact"
        );
        // The recompile's store replaces both files.
        cache.store(&entry, &bytes).unwrap();
        assert_eq!(cache.read_verified(&entry).unwrap().bytes, bytes, "{name}");
    }
}

#[test]
fn entry_removed_between_open_and_checksum_read_is_absent() {
    let dir = tempfile::tempdir().unwrap();
    let (cache, entry, bytes) = stored(dir.path());
    // Another process removes the entry after this one opened the artifact.
    let file = File::open(&entry.artifact).unwrap();
    std::fs::remove_file(&entry.artifact).unwrap();
    std::fs::remove_file(&entry.sum).unwrap();
    assert_eq!(cache.verify_open(&entry, file).unwrap_err(), Miss::Absent);
    // Removed and stored again, and the new `.sum` not yet written: the name
    // now holds another file, so the read is a miss and removes nothing.
    cache.store(&entry, &bytes).unwrap();
    let file = File::open(&entry.artifact).unwrap();
    std::fs::remove_file(&entry.artifact).unwrap();
    std::fs::remove_file(&entry.sum).unwrap();
    std::fs::write(&entry.artifact, &bytes).unwrap();
    assert_eq!(cache.verify_open(&entry, file).unwrap_err(), Miss::Absent);
    assert!(entry.artifact.exists(), "removed the newer artifact");
}

fn modified(path: &Path) -> SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

fn set_modified(path: &Path, when: SystemTime) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

#[test]
fn a_hit_refreshes_only_a_stale_last_use_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let (cache, entry, _) = stored(dir.path());
    let recent = SystemTime::now() - STAMP_INTERVAL / 2;
    set_modified(&entry.artifact, recent);
    cache.read_verified(&entry).unwrap();
    assert_eq!(
        modified(&entry.artifact),
        recent,
        "a fresh stamp was rewritten"
    );

    let old = SystemTime::now() - 3 * STAMP_INTERVAL;
    set_modified(&entry.artifact, old);
    cache.read_verified(&entry).unwrap();
    assert!(modified(&entry.artifact) > recent, "a stale stamp was kept");
}

#[test]
fn no_stamp_while_an_eviction_pass_holds_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let (cache, entry, bytes) = stored(dir.path());
    let old = SystemTime::now() - 3 * STAMP_INTERVAL;
    set_modified(&entry.artifact, old);
    let pass = cache.open_lock().unwrap();
    pass.try_lock().unwrap();
    // The read still succeeds; only the stamp waits for a later hit.
    assert_eq!(cache.read_verified(&entry).unwrap().bytes, bytes);
    assert_eq!(modified(&entry.artifact), old);
    drop(pass);
    cache.read_verified(&entry).unwrap();
    assert!(modified(&entry.artifact) > old);
}

#[test]
fn a_store_waits_for_an_eviction_pass_to_finish() {
    let dir = tempfile::tempdir().unwrap();
    let (cache, entry, bytes) = stored(dir.path());
    std::fs::remove_file(&entry.artifact).unwrap();
    std::fs::remove_file(&entry.sum).unwrap();
    let pass = cache.open_lock().unwrap();
    pass.try_lock().unwrap();
    let (started, began) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let store = scope.spawn(|| {
            started.send(()).unwrap();
            cache.store(&entry, &bytes).unwrap();
        });
        began.recv().unwrap();
        // Whatever the store has reached, it has written nothing yet.
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!entry.sum.exists() && !entry.artifact.exists());
        drop(pass);
        store.join().unwrap();
    });
    assert_eq!(cache.read_verified(&entry).unwrap().bytes, bytes);
}

#[test]
fn concurrent_stores_leave_one_readable_entry() {
    let dir = tempfile::tempdir().unwrap();
    let (cache, entry, bytes) = stored(dir.path());
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                barrier.wait();
                for _ in 0..200 {
                    cache.store(&entry, &bytes).unwrap();
                }
            });
        }
        // Reads during the stores never see a partial or unmatched entry.
        for _ in 0..200 {
            assert_eq!(cache.read_verified(&entry).unwrap().bytes, bytes);
        }
    });
    assert_eq!(cache.read_verified(&entry).unwrap().bytes, bytes);
}

#[test]
fn unwritable_root_is_an_error_value() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, b"").unwrap();
    let cache = ArtifactCache::new(file.join("wasm"));
    let entry = cache.entry(SETTINGS, &content_hash(b"wasm")).unwrap();
    assert!(cache.store(&entry, b"artifact").is_err());
}

/// The cost of verifying a hit on an artifact the size of the Steel
/// interpreter guest (11.6 MB). Run with `--ignored --nocapture` in a
/// release build.
#[test]
#[ignore = "measurement"]
fn checksum_cost() {
    let bytes: Vec<u8> = (0..11_600_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    let time = |f: &dyn Fn() -> String| {
        let mut runs: Vec<f64> = (0..21)
            .map(|_| {
                let start = Instant::now();
                std::hint::black_box(f());
                start.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        runs.sort_by(f64::total_cmp);
        runs[runs.len() / 2]
    };
    let sha = time(&|| content_hash(std::hint::black_box(&bytes)));
    let crc = time(&|| checksum(std::hint::black_box(&bytes)));
    println!("11.6 MB: sha256 {sha:.2} ms, crc32 {crc:.2} ms (medians of 21)");
}
