use super::{bare_url_len, bare_url_len_with_work};

#[test]
fn inline_url_scan_work_is_linear() {
    for n in [256, 4_096, 32_768] {
        for suffix in [")".repeat(n), format!("{}{}", "(".repeat(n), ")".repeat(n))] {
            let text = format!("https://x/{suffix}");
            let mut visited = 0;
            let end = bare_url_len_with_work(&text, |bytes| visited += bytes);
            let expected = if suffix.starts_with('(') {
                text.len()
            } else {
                10
            };
            assert_eq!(end, Some(expected));
            assert!(
                visited <= 3 * text.len() + 2,
                "{n}: {visited} bytes visited"
            );
        }
    }
}

#[test]
fn inline_url_trim_matches_original_for_mixed_delimiters() {
    fn reference(text: &str) -> Option<usize> {
        let scheme = if text.starts_with("https://") {
            8
        } else if text.starts_with("http://") {
            7
        } else {
            return None;
        };
        let mut end = text[scheme..]
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '|' | '`'))
            .map_or(text.len(), |at| scheme + at);
        loop {
            let url = &text[..end];
            let trimmed = if let Some(rest) = url.strip_suffix("*/") {
                rest
            } else if url.ends_with(['.', ',', ';', ':', '!', '?', '\'', '*']) {
                &url[..url.len() - 1]
            } else if let Some((close, open)) = [(')', '('), (']', '['), ('}', '{')]
                .into_iter()
                .find(|(close, _)| url.ends_with(*close))
            {
                if url.matches(close).count() > url.matches(open).count() {
                    &url[..url.len() - 1]
                } else {
                    url
                }
            } else {
                url
            };
            if trimmed.len() == end {
                break;
            }
            end = trimmed.len();
        }
        (end > scheme).then_some(end)
    }

    let alphabet = b"()[]{}*/.,";
    for length in 0..=5 {
        for mut value in 0..alphabet.len().pow(length) {
            let mut text = String::from("https://x/界");
            for _ in 0..length {
                text.push(alphabet[value % alphabet.len()] as char);
                value /= alphabet.len();
            }
            assert_eq!(bare_url_len(&text), reference(&text), "{text:?}");
        }
    }
}

#[test]
fn bare_url_len_stops_before_trailing_punctuation() {
    fn url(text: &str) -> Option<&str> {
        bare_url_len(text).map(|len| &text[..len])
    }
    assert_eq!(url("https://x.org/a). Next"), Some("https://x.org/a"));
    assert_eq!(url("http://x.org/a_(b)),"), Some("http://x.org/a_(b)"));
    assert_eq!(
        url("https://x.org/?q=1&r=2;"),
        Some("https://x.org/?q=1&r=2")
    );
    assert_eq!(url("https://x.org/a*/"), Some("https://x.org/a"));
    assert_eq!(url("https://x.org/a\">"), Some("https://x.org/a"));
    assert_eq!(url("https://é."), Some("https://é"));
    assert_eq!(url("https://"), None);
    assert_eq!(url("https://."), None);
    assert_eq!(url("ftp://x.org"), None);
}
