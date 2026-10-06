use std::process::Command;

fn run_source_zoom(path: &std::path::Path, line: usize) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_org-view"))
        .arg(path)
        .args(["--plain", "--jump", &format!("line:{line}"), "--zoom"])
        .env_remove("CLICOLOR_FORCE")
        .output()
        .unwrap()
}

#[test]
fn final_source_symbols_keep_their_last_physical_line() {
    let cases = [
        ("fn before() {}\nfn final_fn() {}", "fn final_fn() {}"),
        ("fn before() {}\nfn final_fn() {}\n", "fn final_fn() {}\n"),
        (
            "fn before() {}\nfn final_fn() {\n    let value = 1;\n    let _ = value;\n}",
            "fn final_fn() {\n    let value = 1;\n    let _ = value;\n}",
        ),
        (
            "fn before() {}\nfn final_fn() {\n    let value = 1;\n    let _ = value;\n}\n",
            "fn final_fn() {\n    let value = 1;\n    let _ = value;\n}\n",
        ),
    ];

    let dir = std::env::temp_dir().join(format!("org-view-source-zoom-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    for (index, (source, expected)) in cases.iter().copied().enumerate() {
        let path = dir.join(format!("case-{index}.rs"));
        std::fs::write(&path, source).unwrap();
        let output = run_source_zoom(&path, 2);
        assert!(
            output.status.success(),
            "case {index}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            expected,
            "case {index}"
        );
    }

    let path = dir.join("bounded.rs");
    std::fs::write(&path, cases[0].0).unwrap();
    let output = run_source_zoom(&path, 1);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "fn before() {}\n"
    );

    std::fs::remove_dir_all(dir).unwrap();
}
