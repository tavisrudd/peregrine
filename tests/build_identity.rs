//! The `pere` executable of a dev or test build reports the dev identity,
//! even when `PERE_BUILD_REV` and `PERE_BUILD_DIRTY` were set in the
//! environment it was compiled in (run the tests with both set to check
//! that); only release-based builds embed a revision.

use std::process::Command;

#[test]
fn a_test_build_reports_the_dev_identity() {
    let output = Command::new(env!("CARGO_BIN_EXE_pere"))
        .arg("--version")
        .env("PERE_BUILD_REV", "abc")
        .env("PERE_BUILD_DIRTY", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("pere {} (dev)\n", env!("CARGO_PKG_VERSION"))
    );
}
