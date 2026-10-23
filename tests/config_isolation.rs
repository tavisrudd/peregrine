//! A broken user configuration in the parent environment never reaches a
//! viewer started through the shared test helper.

mod common;

use common::Sandbox;
use std::fs;
use std::process::{Command, Output};

/// Names a face that does not exist, which the viewer reports on stderr.
const BROKEN_FACES: &str = "[faces]\nno-such-face = { fg = \"#ffffff\" }\n";

/// Run the viewer as a user whose real home holds `BROKEN_FACES`. The home
/// and config variables are set only on the command built here, never on
/// this process. With a sandbox, that command is isolated afterwards.
fn run_as_user(sandbox: Option<&Sandbox>) -> Output {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".config").join("org-view");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("faces.toml"), BROKEN_FACES).unwrap();
    let doc = home.path().join("doc.org");
    fs::write(&doc, "* Heading\nbody\n").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_org-view"));
    command
        .args(["--print", "--plain"])
        .arg(&doc)
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env_remove("CLICOLOR_FORCE");
    if let Some(sandbox) = sandbox {
        sandbox.isolate(&mut command);
    }
    command.output().unwrap()
}

#[test]
fn a_broken_user_config_reaches_an_unisolated_viewer_but_not_an_isolated_one() {
    // Control: without isolation the broken file is read and warned about.
    let control = run_as_user(None);
    let control_stderr = String::from_utf8_lossy(&control.stderr);
    assert!(
        control_stderr.contains("no-such-face"),
        "control did not read the broken config: {control_stderr}"
    );

    let sandbox = Sandbox::new();
    let isolated = run_as_user(Some(&sandbox));
    let stderr = String::from_utf8_lossy(&isolated.stderr);
    assert!(isolated.status.success(), "{stderr}");
    assert!(
        stderr.is_empty(),
        "broken config reached the viewer: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&isolated.stdout);
    assert!(stdout.contains("Heading"), "{stdout}");
}
