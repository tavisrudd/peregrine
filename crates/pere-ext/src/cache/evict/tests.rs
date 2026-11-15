use super::*;
use crate::cache::{Entry, content_hash};
use crate::settings::{Compiler, Kind, Mode};

const SETTINGS: Settings = Settings::new(Mode::Deadline, Compiler::Cranelift, Kind::Component);

fn ago(days: u32) -> SystemTime {
    SystemTime::now() - DAY * days
}

fn set_modified(path: &Path, when: SystemTime) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn cache(dir: &tempfile::TempDir) -> ArtifactCache {
    ArtifactCache::new(dir.path().join("wasm"))
}

/// An entry of `name`'s Wasm stored in this build's directory, last used
/// `days` ago.
fn ours(cache: &ArtifactCache, name: &str, days: u32) -> Entry {
    let entry = cache
        .entry(SETTINGS, &content_hash(name.as_bytes()))
        .unwrap();
    cache.store(&entry, name.as_bytes()).unwrap();
    set_modified(&entry.artifact, ago(days));
    entry
}

/// The same entry in the directory of another engine (another Wasmtime
/// version, say).
fn theirs(cache: &ArtifactCache, name: &str, days: u32) -> Entry {
    let mine = ours(cache, name, days);
    let dir = cache
        .root()
        .join("deadline-cranelift-component-0123456789ab");
    fs::create_dir_all(&dir).unwrap();
    let entry = Entry {
        artifact: dir.join(mine.artifact.file_name().unwrap()),
        sum: dir.join(mine.sum.file_name().unwrap()),
    };
    fs::rename(&mine.artifact, &entry.artifact).unwrap();
    fs::rename(&mine.sum, &entry.sum).unwrap();
    entry
}

fn present(entry: &Entry) -> bool {
    entry.artifact.exists() && entry.sum.exists()
}

fn gone(entry: &Entry) -> bool {
    !entry.artifact.exists() && !entry.sum.exists()
}

fn evict(cache: &ArtifactCache) -> Eviction {
    cache
        .evict(&Policy::default(), SystemTime::now(), &|| false)
        .unwrap()
}

#[test]
fn another_engines_entries_go_after_a_week_unused_and_its_emptied_directory_with_them() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    let stale = theirs(&cache, "stale", 8);
    let dir_of = stale.artifact.parent().unwrap().to_owned();
    assert_eq!(
        evict(&cache),
        Eviction::Done {
            entries: 1,
            leftovers: 0,
            directories: 1,
            over_budget: false
        }
    );
    assert!(gone(&stale));
    assert!(!dir_of.exists());

    // A recently used entry of another engine stays, and so does its
    // directory: another installed viewer may still use it.
    let dir = tempfile::tempdir().unwrap();
    let cache = self::cache(&dir);
    let recent = theirs(&cache, "recent", 1);
    evict(&cache);
    assert!(present(&recent));
}

#[test]
fn this_builds_entries_go_after_thirty_days_unused() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    let old = ours(&cache, "old", 31);
    let used = ours(&cache, "used", 29);
    assert_eq!(
        evict(&cache),
        Eviction::Done {
            entries: 1,
            leftovers: 0,
            directories: 0,
            over_budget: false
        }
    );
    assert!(gone(&old));
    assert!(present(&used));
    // This build's directory stays even when emptied.
    assert!(used.artifact.parent().unwrap().exists());
}

#[test]
fn a_pass_never_overlaps_a_store() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    let old = ours(&cache, "old", 31);
    // A store in flight in another process holds the lock shared.
    let store = cache.open_lock().unwrap();
    store.lock_shared().unwrap();
    assert_eq!(evict(&cache), Eviction::Busy);
    assert!(present(&old));
    // Busy is not a completed pass: once the store ends, the pass runs.
    drop(store);
    std::assert_matches!(evict(&cache), Eviction::Done { entries: 1, .. });
}

#[test]
fn crash_leftovers_go_and_other_files_stay() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    let kept = ours(&cache, "kept", 0);
    let engine_dir = kept.artifact.parent().unwrap().to_owned();
    let orphan = engine_dir.join(format!("{}.sum", content_hash(b"orphan")));
    let temporary = engine_dir.join(format!(".{}.cwasm.4242.7.tmp", content_hash(b"t")));
    let foreign = engine_dir.join("notes.txt");
    for path in [&orphan, &temporary, &foreign] {
        fs::write(path, b"x").unwrap();
    }
    assert_eq!(
        evict(&cache),
        Eviction::Done {
            entries: 0,
            leftovers: 2,
            directories: 0,
            over_budget: false
        }
    );
    assert!(!orphan.exists() && !temporary.exists());
    assert!(
        foreign.exists(),
        "a file the cache did not write was removed"
    );
    assert!(present(&kept));
}

#[test]
fn a_pass_runs_at_most_once_a_day_and_first_on_a_new_cache() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    // Stores create the lock file; only a completed pass counts.
    let old = ours(&cache, "old", 31);
    std::assert_matches!(evict(&cache), Eviction::Done { entries: 1, .. });
    assert!(gone(&old));
    let again = ours(&cache, "again", 31);
    assert_eq!(evict(&cache), Eviction::NotDue);
    assert!(present(&again));
    let tomorrow = SystemTime::now() + DAY;
    let pass = cache.evict(&Policy::default(), tomorrow, &|| false);
    std::assert_matches!(pass, Ok(Eviction::Done { entries: 1, .. }));
}

#[test]
fn a_cancelled_pass_does_not_count_as_done() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    let old = ours(&cache, "old", 31);
    let pass = cache.evict(&Policy::default(), SystemTime::now(), &|| true);
    assert_eq!(pass, Ok(Eviction::Cancelled));
    assert!(present(&old));
    // No marker: the next pass runs.
    std::assert_matches!(evict(&cache), Eviction::Done { entries: 1, .. });
    assert!(gone(&old));
}

#[test]
fn an_empty_or_missing_cache_is_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    assert_eq!(evict(&cache), Eviction::NotDue);
    assert!(!cache.root().exists(), "a pass created the cache root");
}

#[test]
fn a_pass_completed_while_this_one_waited_for_the_lock_makes_it_not_due() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    ours(&cache, "first", 31);
    let later = std::cell::RefCell::new(None);
    // Another process completes a pass after this one found a pass due but
    // before it took the lock; an entry then ages past the limit.
    let other_process = || {
        let other = ArtifactCache::new(cache.root().to_owned());
        std::assert_matches!(evict(&other), Eviction::Done { entries: 1, .. });
        *later.borrow_mut() = Some(ours(&cache, "later", 31));
    };
    let pass = cache.evict_with(
        &Policy::default(),
        SystemTime::now(),
        &|| false,
        &other_process,
    );
    assert_eq!(pass, Ok(Eviction::NotDue));
    assert!(
        present(later.borrow().as_ref().unwrap()),
        "swept twice in one day"
    );
}

#[test]
fn budget_removes_oldest_pairs_and_keeps_recent_entries() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    let oldest = ours(&cache, "oldest", 5);
    let older_other = theirs(&cache, "older-other", 4);
    let newer = ours(&cache, "newer", 2);
    let recent = ours(&cache, "recent", 0);
    let size = |entry: &Entry| {
        fs::metadata(&entry.artifact).unwrap().len() + fs::metadata(&entry.sum).unwrap().len()
    };
    let policy = Policy {
        max_bytes: size(&newer) + size(&recent),
        ..Policy::default()
    };

    let store = cache.open_lock().unwrap();
    store.lock_shared().unwrap();
    assert_eq!(
        cache.evict(&policy, SystemTime::now(), &|| false),
        Ok(Eviction::Busy)
    );
    assert!(present(&oldest) && present(&older_other));
    drop(store);
    let result = cache.evict(&policy, SystemTime::now(), &|| false).unwrap();
    assert_eq!(
        result,
        Eviction::Done {
            entries: 2,
            leftovers: 0,
            directories: 1,
            over_budget: false
        }
    );
    assert!(gone(&oldest) && gone(&older_other));
    assert!(present(&newer) && present(&recent));
}

#[test]
fn recent_entries_can_leave_the_cache_over_budget() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    let old = ours(&cache, "old", 2);
    let recent = ours(&cache, "recent", 0);
    let now = SystemTime::now();
    set_modified(&recent.artifact, now - DAY + Duration::from_secs(60));
    let policy = Policy {
        max_bytes: 1,
        ..Policy::default()
    };
    let result = cache.evict(&policy, now, &|| false).unwrap();
    assert_eq!(
        result,
        Eviction::Done {
            entries: 1,
            leftovers: 0,
            directories: 0,
            over_budget: true
        }
    );
    assert!(gone(&old));
    assert!(present(&recent));
}

#[test]
fn default_budget_limits_a_sparse_large_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let cache = cache(&dir);
    let old = ours(&cache, "large", 2);
    let recent = ours(&cache, "recent", 0);
    File::options()
        .write(true)
        .open(&old.artifact)
        .unwrap()
        .set_len(256 * 1024 * 1024)
        .unwrap();
    set_modified(&old.artifact, ago(2));
    std::assert_matches!(
        evict(&cache),
        Eviction::Done {
            entries: 1,
            over_budget: false,
            ..
        }
    );
    assert!(gone(&old));
    assert!(present(&recent));
}
