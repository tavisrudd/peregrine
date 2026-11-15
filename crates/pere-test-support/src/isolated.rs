//! Run one test alone in a child process.

use crate::FixtureDir;

/// Execute a process-global fixture alone. The parent verifies that the
/// selected test actually ran; the child returns true and executes its body.
/// A crate whose child must also opt into process-wide behaviour (the
/// runtime's SIGWINCH delivery) wraps this and does so when it returns true.
pub fn run_isolated(test: &str, configure: impl FnOnce(&mut std::process::Command)) -> bool {
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    const CASE: &str = "PERE_ISOLATED_TEST_CASE";
    if std::env::var_os(CASE).as_deref() == Some(std::ffi::OsStr::new(test)) {
        return true;
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test, "--nocapture"])
        .env(CASE, test);
    #[cfg(unix)]
    command.process_group(0);
    configure(&mut command);
    // A child that did not choose its own state and config directories gets
    // fixture ones, never the user's.
    let homes = FixtureDir::new(&[("state/.keep", b""), ("config/.keep", b"")]);
    for (name, dir) in [("XDG_STATE_HOME", "state"), ("XDG_CONFIG_HOME", "config")] {
        if !command.get_envs().any(|(key, _)| key == name) {
            command.env(name, homes.path().join(dir));
        }
    }
    let output = command.output().expect("run isolated test");
    // A failing child's stderr is part of the parent's failure message below.
    // Set this to see it from passing children too (run with --nocapture).
    if std::env::var_os("PERE_ISOLATED_STDERR").is_some() {
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
    }
    assert!(
        isolated_test_passed(&output),
        "{}",
        isolated_report(test, &output)
    );
    false
}

/// The parent's failure message: the child's status, stdout and stderr.
fn isolated_report(test: &str, output: &std::process::Output) -> String {
    format!(
        "isolated {test}: {}\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn isolated_test_passed(output: &std::process::Output) -> bool {
    output.status.success()
        && String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed; 0 failed;")
}

#[cfg(test)]
mod tests;
