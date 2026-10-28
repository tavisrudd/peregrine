#[test]
fn line_starts_skip_a_final_newline_and_keep_empty_lines() {
    assert!(super::line_starts(b"").is_empty());
    assert_eq!(super::line_starts(b"a"), [0]);
    assert_eq!(super::line_starts(b"a\n"), [0]);
    assert_eq!(super::line_starts(b"a\nb"), [0, 2]);
    assert_eq!(super::line_starts(b"\n\nc\n"), [0, 1, 2]);
}
