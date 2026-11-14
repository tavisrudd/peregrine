use super::*;
use crate::worker::WorkerJob;

fn colorize(command: Command, input: Arc<Vec<u8>>) -> io::Result<Option<Vec<String>>> {
    WorkerJob::spawn("Delta fixture", move |permit| {
        Ok(colorize_with_delta(permit, command, input))
    })
    .wait_result()
    .unwrap()
}

#[test]
fn missing_delta_falls_back_to_plain_rows() {
    use std::{process::Command, sync::Arc};
    let missing = Command::new("/nonexistent/pere-delta");
    let input = Arc::new(b"commit abc\n+added line\n".repeat(20_000));
    assert_eq!(colorize(missing, Arc::clone(&input)).unwrap(), None);
    let cat = Command::new("cat");
    let rows = colorize(cat, input).unwrap().unwrap();
    assert_eq!(rows.len(), 40_000);
    assert_eq!(rows[1], "+added line");
}

#[test]
fn git_failures_read_short_and_unknown_ones_keep_gits_words() {
    let missing = b"fatal: path 'a/b.org' does not exist in 'c18f656'\n";
    let error = git_failure(missing, Some("a/b.org"), "c18f656");
    assert_eq!(error.to_string(), "a/b.org not in c18f656");
    let unknown = b"fatal: invalid object name '0000000'.\n";
    let error = git_failure(unknown, Some("a.org"), "0000000");
    assert_eq!(error.to_string(), "unknown revision 0000000");
    let error = git_failure(unknown, None, "0000000");
    assert_eq!(error.to_string(), "unknown revision 0000000");
    let none = b"fatal: not a git repository (or any parent up to mount point /)\nStopping.\n";
    let error = git_failure(none, Some("a.org"), "HEAD");
    assert_eq!(error.to_string(), "not a git repository");
    let other = b"error: something odd\n";
    let error = git_failure(other, Some("a.org"), "HEAD");
    assert_eq!(error.to_string(), "git show failed: error: something odd");
}

#[test]
fn delta_ignores_user_features_from_the_environment() {
    let command = delta_command(80, Some([1, 2, 3]));
    let removed: Vec<_> = command
        .get_envs()
        .filter(|(_, value)| value.is_none())
        .map(|(name, _)| name.to_owned())
        .collect();
    for name in ["DELTA_FEATURES", "DELTA_NAVIGATE", "DELTA_PAGER"] {
        assert!(removed.iter().any(|removed| removed == name), "{name}");
    }
    assert!(command.get_args().any(|arg| arg == "--no-gitconfig"));
}

#[test]
fn delta_uses_the_supplied_header_color() {
    let args: Vec<_> = delta_command(80, Some([1, 2, 3]))
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let [r, g, b] = [1, 2, 3];
    let colour = format!("#{r:02x}{g:02x}{b:02x}");
    for option in [
        "--hunk-header-line-number-style",
        "--hunk-header-file-style",
        "--file-style",
    ] {
        let at = args.iter().position(|arg| arg == option).unwrap();
        assert_eq!(args[at + 1], colour, "{option}");
    }
    let at = args
        .iter()
        .position(|arg| arg == "--hunk-header-decoration-style")
        .unwrap();
    assert_eq!(args[at + 1], format!("{colour} box"));
}

#[test]
fn absent_header_color_keeps_delta_defaults_and_narrow_width_is_bounded() {
    let command = delta_command(0, None);
    let args: Vec<_> = command.get_args().collect();
    let width = args.iter().position(|arg| *arg == "--width").unwrap();
    assert_eq!(args[width + 1], "20");
    assert!(
        !args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("-style"))
    );
}

#[test]
fn present_delta_failure_is_an_error() {
    let mut command = Command::new("sh");
    command.args(["-c", "printf 'failed decoration' >&2; exit 7"]);
    let error = colorize(command, Arc::new(Vec::new())).unwrap_err();
    assert_eq!(error.to_string(), "failed decoration");
}

#[test]
fn delta_obeys_the_calling_worker_deadline() {
    let result = WorkerJob::spawn_with_deadline(
        "Delta deadline fixture",
        Duration::from_millis(100),
        |permit| {
            let mut command = Command::new("sh");
            command.args(["-c", "exec sleep 30"]);
            Ok(colorize_with_delta(permit, command, Arc::new(Vec::new())))
        },
    )
    .wait_result()
    .unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
}

#[test]
fn cancelling_the_worker_stops_delta_even_without_output() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("seed", b"")]);
    let ready = fixture.path().join("delta-started");
    let marker = ready.clone();
    let (send, receive) = std::sync::mpsc::channel();
    let job = WorkerJob::spawn("Delta cancellation fixture", move |permit| {
        let mut command = Command::new("sh");
        command
            .args(["-c", "printf ready > \"$1\"; exec sleep 30", "sh"])
            .arg(marker);
        let result = colorize_with_delta(permit, command, Arc::new(Vec::new()));
        send.send((result, permit.cancelled())).unwrap();
        Ok(())
    });
    let due = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(Instant::now() < due, "delta child did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(job);
    let (result, cancelled) = receive.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(cancelled);
    assert!(result.is_err());
}
