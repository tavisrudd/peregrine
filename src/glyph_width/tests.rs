use super::{ascii_sgr_width, glyph_len, visible_width};
use crate::alloc_count::count_allocations;
use std::hint::black_box;
use unicode_width::UnicodeWidthStr;

#[test]
fn visible_width_fast_path_matches_string_width() {
    // Reference: unicode-width over the text between ASCII controls,
    // which count as zero columns and join nothing.
    let reference = |text: &str| {
        text.split(|ch: char| ch.is_ascii_control())
            .map(UnicodeWidthStr::width)
            .sum::<usize>()
    };
    assert_eq!(visible_width("1\u{fe0f}\u{20e3}"), 2);
    assert_eq!(visible_width("#\u{fe0f}"), reference("#\u{fe0f}"));
    let alphabet = [
        "a",
        "Z",
        " ",
        "#",
        "*",
        "1",
        "\u{7}",
        "\r",
        "\u{7f}",
        "\u{fe0f}",
        "\u{20e3}",
        "\u{200d}",
        "👨",
        "👍",
        "\u{1f3fd}",
        "界",
        "e\u{301}",
        "\u{a0}",
        "é",
        "☺",
    ];
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    for _ in 0..5000 {
        let mut text = String::new();
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        for _ in 0..(seed >> 60) as usize + 1 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            text.push_str(alphabet[(seed >> 33) as usize % alphabet.len()]);
        }
        assert_eq!(visible_width(&text), reference(&text), "{text:?}");
    }
}

#[test]
fn terminal_width_counts_wide_and_combining_characters() {
    assert_eq!(visible_width("A界e\u{301}"), 4);
    assert_eq!(visible_width("\x1b[1m界\x1b[0m"), 2);
    assert_eq!(visible_width("A⌚\u{fe0e}xZ"), 5);
    let (_, allocations) = count_allocations(|| {
        for _ in 0..100 {
            black_box(visible_width("A⌚\u{fe0e}xZ"));
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(visible_width("a\tb"), 5);
    assert_eq!(visible_width("a\r"), 1);
}

#[test]
fn the_ascii_pass_counts_columns_and_leaves_other_text_to_the_full_measure() {
    let colored = "\x1b[1;4mab\x1b[0m cd \x1b[38;2;1;2;3mef\x1b[0m";
    assert_eq!(ascii_sgr_width(colored.as_bytes()), Some(8));
    assert_eq!(visible_width(colored), 8);
    for other in ["a\tb", "日本", "\x1b]0;x\x07", "ab\x1b[1", "a\x1b"] {
        assert_eq!(ascii_sgr_width(other.as_bytes()), None, "{other:?}");
    }
    assert_eq!(visible_width("ab\x1b[1"), 2);
}

#[test]
fn glyph_len_keeps_joined_characters_together() {
    for (text, glyph) in [
        ("", ""),
        ("ab", "a"),
        ("e\u{301}x", "e\u{301}"),
        ("👨‍👩‍👧x", "👨‍👩‍👧"),
        ("👍🏽x", "👍🏽"),
        ("a\nx", "a"),
    ] {
        assert_eq!(glyph_len(text), glyph.len(), "{text:?}");
    }
}
