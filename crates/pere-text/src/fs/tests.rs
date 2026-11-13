use super::*;
use std::ffi::OsString;

#[test]
fn replaces_and_leaves_no_temporary() {
    let dir = std::env::temp_dir().join(format!("pere-fs-{}-replace", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("file.toml");
    write_atomic(&path, b"one").unwrap();
    write_atomic(&path, b"two").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"two");
    let names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, [OsString::from("file.toml")]);
    assert!(write_atomic(Path::new("/"), b"x").is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn two_threads_writing_one_path_leave_one_whole_payload() {
    let dir = std::env::temp_dir().join(format!("pere-fs-{}-race", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("shared");
    let payloads = [vec![b'a'; 1 << 20], vec![b'b'; 1 << 20]];
    std::thread::scope(|scope| {
        for payload in &payloads {
            let path = &path;
            scope.spawn(move || {
                for _ in 0..50 {
                    write_atomic(path, payload).unwrap();
                }
            });
        }
        // A reader never sees a partial file either.
        scope.spawn(|| {
            for _ in 0..200 {
                if let Ok(seen) = std::fs::read(&path) {
                    assert!(
                        payloads.contains(&seen),
                        "partial payload of {}",
                        seen.len()
                    );
                }
            }
        });
    });
    assert!(payloads.contains(&std::fs::read(&path).unwrap()));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn xdg_dir_prefers_a_non_empty_xdg_value() {
    let home = Path::new("/home/u");
    assert_eq!(
        xdg_dir(Some(OsStr::new("/x")), Some(home), ".cache"),
        Some(PathBuf::from("/x"))
    );
    assert_eq!(
        xdg_dir(Some(OsStr::new("")), Some(home), ".cache"),
        Some(PathBuf::from("/home/u/.cache"))
    );
    assert_eq!(xdg_dir(None, None, ".cache"), None);
}
