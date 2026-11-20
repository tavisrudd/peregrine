use super::{LabelFit, compact_path_label, compact_path_label_into, label_width, push_elided};
use crate::glyph_width::visible_width;
use std::borrow::Cow;

/// The tail-keeping rule as it was written with a `Vec<char>`.
fn reference_compact(label: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    if visible_width(label) <= width {
        return label.to_owned();
    }
    let mut used = 1;
    let mut chars = Vec::new();
    for ch in label.chars().rev() {
        let size = ch.width().unwrap_or(0);
        if used + size > width {
            break;
        }
        chars.push(ch);
        used += size;
    }
    let tail: String = chars.into_iter().rev().collect();
    format!("…{tail}")
}

#[test]
fn compact_path_label_keeps_the_tail_and_borrows_when_it_fits() {
    let alphabet = ['a', '/', '界', '\u{301}', '🙂'];
    let mut out = String::from("stale");
    for first in alphabet {
        for second in alphabet {
            for third in alphabet {
                for fourth in alphabet {
                    let text: String = [first, second, third, fourth].into_iter().collect();
                    for width in 0..=10 {
                        let expected = reference_compact(&text, width);
                        let label = compact_path_label(&text, width);
                        assert_eq!(label, expected, "{text:?}, {width}");
                        assert_eq!(
                            matches!(label, Cow::Borrowed(_)),
                            visible_width(&text) <= width,
                            "{text:?}, {width}"
                        );
                        compact_path_label_into(&text, width, &mut out);
                        assert_eq!(out, expected, "{text:?}, {width}");
                    }
                }
            }
        }
    }
}

#[test]
fn unicode_fits_preserve_text_and_column_budgets() {
    let alphabet = ['a', '界', '\u{301}', '🙂', ' '];
    for first in alphabet {
        for second in alphabet {
            for third in alphabet {
                let text: String = [first, second, third].into_iter().collect();
                for budget in 0..=12 {
                    let fit = LabelFit::of(&text, budget);
                    let mut output = String::from("prefix:");
                    fit.push(&mut output, &text);
                    let fitted = output.strip_prefix("prefix:").unwrap();
                    assert_eq!(label_width(fitted), fit.width(), "{text:?}, {budget}");
                    assert!(fit.width() <= budget, "{text:?}, {budget}");
                    if label_width(&text) <= budget {
                        assert_eq!(fitted, text, "{budget}");
                    } else if budget > 0 {
                        let prefix = fitted.strip_suffix('…').unwrap();
                        assert!(text.starts_with(prefix), "{text:?}, {budget}");
                    } else {
                        assert!(fitted.is_empty());
                    }
                }
            }
        }
    }
}

#[test]
fn tiny_echo_elision_retains_leading_zero_width_characters() {
    // Echo elision and label fitting have distinct policies at tiny widths.
    // Retain the echo's leading combining characters before its ellipsis.
    for (budget, expected) in [(0, ""), (1, "\u{301}…")] {
        let mut output = String::new();
        push_elided(&mut output, "\u{301}ab", budget);
        assert_eq!(output, expected);
        assert_eq!(label_width(&output), budget);
    }
}
