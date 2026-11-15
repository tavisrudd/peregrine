use super::{isolated_report, isolated_test_passed};

#[cfg(unix)]
#[test]
fn isolated_test_rejects_successful_child_with_no_selected_test() {
    use std::os::unix::process::ExitStatusExt;

    let output = std::process::Output {
        status: std::process::ExitStatus::from_raw(0),
        stdout: b"running 0 tests\ntest result: ok. 0 passed; 0 failed;\n".to_vec(),
        stderr: Vec::new(),
    };
    assert!(!isolated_test_passed(&output));
}

#[cfg(unix)]
#[test]
fn isolated_failure_report_carries_child_stderr() {
    use std::os::unix::process::ExitStatusExt;

    let output = std::process::Output {
        status: std::process::ExitStatus::from_raw(101 << 8),
        stdout: b"test result: FAILED. 0 passed; 1 failed;\n".to_vec(),
        stderr: b"CHILD-STDERR-MARK\npanicked at child boom\n".to_vec(),
    };
    let report = isolated_report("a::b", &output);
    assert!(
        report.starts_with("isolated a::b: exit status: 101"),
        "{report}"
    );
    assert!(report.contains("CHILD-STDERR-MARK"), "{report}");
    assert!(report.contains("panicked at child boom"), "{report}");
}
