use super::*;

#[test]
fn the_echo_shows_control_characters_as_question_marks() {
    let text = "[[file:~/f\x1b[7mname\x1b]52;c;eA==\x07.txt]]";
    let echo = echo_text(CopyKind::Link, text, Ok(true));
    assert_eq!(echo, "Stored: [[file:~/f?[7mname?]52;c;eA==?.txt]]");
    assert!(!echo.chars().any(char::is_control));
    assert_eq!(
        echo_text(CopyKind::Link, "x", Ok(false)),
        "Not copied: 1 bytes is too long for the terminal clipboard"
    );
}
