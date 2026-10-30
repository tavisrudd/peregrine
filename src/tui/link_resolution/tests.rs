use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "pere-link-resolver-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn current_candidates_precede_historical_probes_and_keep_the_original_fallback() {
    let fixture = Fixture::new();
    let current = fixture.0.join("notes/review/index.org");
    std::fs::create_dir_all(current.parent().unwrap()).unwrap();
    std::fs::create_dir_all(fixture.0.join(".git")).unwrap();
    std::fs::write(fixture.0.join("target.org"), "* Current\n").unwrap();
    let permit = WorkerPermit::for_test();
    let found = resolve_path(&permit, &current, "target.org", Some("deadbeef"), None)
        .unwrap()
        .unwrap();
    assert_eq!(found, fixture.0.join("target.org"));
    let missing = resolve_path(&permit, &current, "missing.org", Some("deadbeef"), None)
        .unwrap()
        .unwrap();
    assert_eq!(missing, fixture.0.join("notes/review/missing.org"));
}

#[test]
fn oversized_or_nonregular_sidecar_cannot_change_resolution() {
    let fixture = Fixture::new();
    let review = fixture.0.join("review");
    std::fs::create_dir_all(&review).unwrap();
    let current = review.join("index.org");
    let map = review.join(".pere-related-map");
    let remote = fixture.0.join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::write(remote.join("target.org"), "* Remote\n").unwrap();
    let permit = WorkerPermit::for_test();

    std::fs::write(&map, format!("repo ../remote\n{}", "#".repeat(65_536))).unwrap();
    assert_eq!(
        resolve_path(&permit, &current, "target.org", None, None).unwrap(),
        Some(review.join("target.org"))
    );
    std::fs::remove_file(&map).unwrap();
    std::fs::create_dir(&map).unwrap();
    assert_eq!(
        resolve_path(&permit, &current, "target.org", None, None).unwrap(),
        Some(review.join("target.org"))
    );
    std::fs::remove_dir(&map).unwrap();
    std::fs::write(&map, "repo ../remote\n").unwrap();
    assert_eq!(
        resolve_path(&permit, &current, "target.org", None, None).unwrap(),
        Some(remote.join("target.org"))
    );
}
