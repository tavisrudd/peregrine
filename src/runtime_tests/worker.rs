//! The detached opener's launcher keeps its background child.

use std::process::Command;

#[test]
fn successful_detached_launcher_preserves_its_background_child() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[]);
    std::fs::create_dir_all(fixture.path()).unwrap();
    let pid_file = fixture.path().join("detached-pids");
    let child_file = pid_file.clone();
    let mut command = Command::new("sh");
    command.args([
        "-c",
        r#"sleep 30 & printf '%s %s' "$$" "$!" >"$1" || exit 7; exit 0"#,
        "sh",
    ]);
    command.arg(child_file);
    assert_eq!(crate::tui::detached_opener_fixture(command), Ok(()));
    let pids = std::fs::read_to_string(pid_file).unwrap();
    let mut pids = pids
        .split_whitespace()
        .map(|pid| pid.parse::<i32>().unwrap());
    let group = pids.next().unwrap();
    let child = pids.next().unwrap();
    // SAFETY: the fixture wrote these identifiers before its leader exited.
    // The still-live descendant reserves the group until the explicit kill.
    struct Cleanup(i32, i32);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let child = rustix::process::Pid::from_raw(self.1).unwrap();
            let group = rustix::process::Pid::from_raw(self.0).unwrap();
            if rustix::process::getpgid(Some(child)) == Ok(group) {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            }
        }
    }
    let cleanup = Cleanup(group, child);
    let live_group = rustix::process::getpgid(rustix::process::Pid::from_raw(child)).unwrap();
    assert_eq!(
        live_group.as_raw_pid(),
        group,
        "successful detached child must survive"
    );
    assert!(!crate::worker::owns_group(group));
    drop(cleanup);
}
