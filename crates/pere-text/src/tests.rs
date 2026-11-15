use super::*;

#[test]
fn strip_ansi_ends_every_escape_at_its_own_end() {
    assert_eq!(strip_ansi("\x1b[0Kabc m x"), "abc m x");
    assert_eq!(strip_ansi("\x1b[1;31mred\x1b[0m plain"), "red plain");
    assert_eq!(
        strip_ansi("a\x1b]8;;file:///x\x1b\\link\x1b]8;;\x07b"),
        "alinkb"
    );
    assert_eq!(strip_ansi("lone\x1b"), "lone");
    assert_eq!(strip_ansi("é\x1bé"), "éé");
}
#[test]
fn only_listed_bytes_can_start_an_unsafe_sequence() {
    for first in 0..=u8::MAX {
        if MAY_START_UNSAFE[usize::from(first)] {
            continue;
        }
        for second in 0..=u8::MAX {
            for third in [b'\n', b'a', 0x80, 0xA6, 0xA9, 0xAA, 0xAE] {
                assert_eq!(unsafe_control(&[first, second, third], 0), 0);
            }
        }
    }
    let sample = "safe \u{0085} text\u{202A}\x07 end";
    let mut found = Vec::new();
    let mut index = 0;
    while let Some((at, count)) = next_unsafe(sample.as_bytes(), index) {
        found.push((at, count));
        index = at + count;
    }
    let expected: Vec<_> = (0..sample.len())
        .filter_map(|at| {
            let count = unsafe_control(sample.as_bytes(), at);
            (count != 0).then_some((at, count))
        })
        .collect();
    assert_eq!(found, expected);
}

#[test]
fn controls_are_neutralized_without_changing_offsets() {
    let source = "one\x1b[31m\nheading\u{009b}2m\tend";
    let safe = sanitize_text(Cow::Borrowed(source));
    assert_eq!(safe.len(), source.len());
    assert_eq!(safe.find("heading"), source.find("heading"));
    assert!(!safe.contains('\x1b'));
    assert!(!safe.contains('\u{009b}'));
    assert!(safe.contains('\n'));
    assert!(safe.contains('\t'));
}

#[test]
fn bare_carriage_return_and_bidi_are_replaced_in_place() {
    let source = "rm -rf / is dangerous\rSAFE TEXT\r\nbidi \u{202E}reversed\u{2069} end\r";
    let safe = sanitize_text(Cow::Borrowed(source));
    assert_eq!(safe.len(), source.len());
    assert_eq!(safe.find("SAFE TEXT"), source.find("SAFE TEXT"));
    assert!(safe.contains("dangerous?SAFE TEXT\r\n"));
    assert!(safe.ends_with("end?"));
    assert!(!safe.contains('\u{202E}'));
    assert!(!safe.contains('\u{2069}'));
    assert!(safe.contains("\u{FFFD}reversed\u{FFFD}"));
}

#[test]
fn labels_replace_every_control() {
    let name = "evil\x1b]2;PWNED\x07\tname\r\n\u{009b}31m\u{202E}.txt";
    let label = sanitize_label(name);
    assert_eq!(label, "evil?]2;PWNED? name???31m?.txt");
    std::assert_matches!(sanitize_label("plain/name.org"), Cow::Borrowed(_));
    assert_eq!(sanitize_label_owned("a\x1bb".to_owned()), "a?b");
    assert_eq!(
        external_message(b"fatal: bad\x1b]2;x\x07\nhint: more\n"),
        "fatal: bad?]2;x? hint: more"
    );
}

#[test]
fn clean_text_stays_borrowed() {
    std::assert_matches!(
        sanitize_text(Cow::Borrowed("plain\ntext")),
        Cow::Borrowed(_)
    );
}

#[test]
fn binary_detection_rejects_bytecode_and_accepts_source() {
    assert!(looks_binary(b"\xa7\r\r\n\0\0\0\0python bytecode"));
    assert!(looks_binary(b"\xff\xfeinvalid utf8"));
    assert!(!looks_binary(b"fn main() { println!(\"hello\"); }\n"));
    assert!(!looks_binary("α = 1\n".as_bytes()));
}

#[test]
fn binary_detection_boundary() {
    // Text with a few terminal controls, CRLF line ends or stray Latin-1
    // bytes is text; it is shown sanitized.
    assert!(!looks_binary(b"a\x1bb\x1bc\x1bd\x1b plain text\n"));
    assert!(!looks_binary(b"ding\x07\x07\x07\x07 done\n"));
    assert!(!looks_binary(b"\x1b[31mred\x1b[0m \x1b[1mbold\x1b[0m\n"));
    assert!(!looks_binary(b"line one\r\nline two\r\n\r\n"));
    assert!(!looks_binary(
        b"caf\xe9 cr\xe8me br\xfbl\xe9e, then plain words for the rest of it\n"
    ));
    assert!(!looks_binary(b""));
    // A multibyte character cut off by the sample boundary is not invalid.
    let mut long = "é".repeat(TEXT_SAMPLE_BYTES);
    long.push('\n');
    assert!(!looks_binary(&long.as_bytes()[1..]));
    assert!(!looks_binary(long.as_bytes()));

    // UTF-16, images, compiled code and mostly-control data are binary.
    assert!(looks_binary(b"\xff\xfeh\0i\0\n\0"));
    assert!(looks_binary(b"\xfe\xff\0h\0i"));
    assert!(looks_binary(b"\xff\xfe\x2d\x4e\x87\x65")); // 中文 without NUL
    assert!(looks_binary(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
    assert!(looks_binary(b"\xff\xd8\xff\xe0\0\x10JFIF\0"));
    assert!(looks_binary(b"GIF89a\x01\0\x01\0\x80\0\0"));
    assert!(looks_binary(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0"));
    assert!(looks_binary(b"\xcf\xfa\xed\xfe\x07\0\0\x01"));
    assert!(looks_binary(b"\x1b\x1b\x1b\x07\x08 x\x01\x02"));
    let random: Vec<u8> = (0..4096_u32)
        .map(|index| (index.wrapping_mul(2_654_435_761) >> 13) as u8 | 0x80)
        .collect();
    assert!(looks_binary(&random));
}

#[test]
fn tab_stops_advance_to_the_next_multiple_of_four() {
    assert_eq!(
        (0..9).map(super::tab_width).collect::<Vec<_>>(),
        [4, 3, 2, 1, 4, 3, 2, 1, 4]
    );
}

#[test]
fn checked_substr_range_checks_containment_and_reports_the_borrow() {
    let text = String::from("aéz");
    assert_eq!(checked_substr_range(&text, &text[1..3], "borrow"), 1..3);
    assert_eq!(checked_substr_range(&text, &text[4..], "borrow"), 4..4);
    let other = String::from("é");
    let panic = std::panic::catch_unwind(|| checked_substr_range(&text, &other, "expected borrow"))
        .unwrap_err();
    assert_eq!(
        panic.downcast_ref::<String>().map(String::as_str),
        Some("expected borrow")
    );
}
