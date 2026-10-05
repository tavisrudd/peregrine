//! Shared Unicode query editing and selected-word completion.

use super::Orderless;

pub(in crate::tui) fn char_to_byte(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

pub(in crate::tui) fn previous_char_boundary(text: &str, cursor: usize) -> usize {
    text[..cursor]
        .char_indices()
        .last()
        .map_or(0, |(index, _)| index)
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

pub(in crate::tui) fn previous_word_start(text: &str, cursor: usize) -> usize {
    let byte = previous_word_start_byte(text, char_to_byte(text, cursor));
    text[..byte].chars().count()
}

pub(in crate::tui) fn next_word_end(text: &str, cursor: usize) -> usize {
    let byte = next_word_end_byte(text, char_to_byte(text, cursor));
    text[..byte].chars().count()
}

pub(in crate::tui) fn previous_word_start_byte(text: &str, cursor: usize) -> usize {
    let mut chars = text[..cursor].char_indices().rev().peekable();
    let mut at = cursor;
    while chars.peek().is_some_and(|(_, ch)| !is_word_char(*ch)) {
        at = chars.next().unwrap().0;
    }
    while chars.peek().is_some_and(|(_, ch)| is_word_char(*ch)) {
        at = chars.next().unwrap().0;
    }
    at
}

pub(in crate::tui) fn next_word_end_byte(text: &str, cursor: usize) -> usize {
    let mut chars = text[cursor..].char_indices().peekable();
    let mut at = cursor;
    while chars.peek().is_some_and(|(_, ch)| !is_word_char(*ch)) {
        let (byte, ch) = chars.next().unwrap();
        at = cursor + byte + ch.len_utf8();
    }
    while chars.peek().is_some_and(|(_, ch)| is_word_char(*ch)) {
        let (byte, ch) = chars.next().unwrap();
        at = cursor + byte + ch.len_utf8();
    }
    at
}

#[derive(Clone, Copy)]
pub(crate) enum WordCase {
    Capitalize,
    Lower,
    Upper,
}

pub(crate) fn change_next_word_case(
    query: &mut String,
    cursor: usize,
    case: WordCase,
) -> Option<usize> {
    let chars: Vec<char> = query.chars().collect();
    let mut start = cursor.min(chars.len());
    while start < chars.len() && !is_word_char(chars[start]) {
        start += 1;
    }
    if start == chars.len() {
        return None;
    }
    let mut end = start;
    while end < chars.len() && is_word_char(chars[end]) {
        end += 1;
    }
    let mut replacement = String::new();
    for (index, ch) in chars[start..end].iter().enumerate() {
        match case {
            WordCase::Capitalize if index == 0 => replacement.extend(ch.to_uppercase()),
            WordCase::Capitalize | WordCase::Lower => replacement.extend(ch.to_lowercase()),
            WordCase::Upper => replacement.extend(ch.to_uppercase()),
        }
    }
    let from = char_to_byte(query, start);
    let to = char_to_byte(query, end);
    query.replace_range(from..to, &replacement);
    Some(start + replacement.chars().count())
}

pub(crate) fn complete_search_word(
    query: &mut String,
    cursor: usize,
    content: &str,
) -> Option<usize> {
    let chars: Vec<char> = query.chars().collect();
    let mut start = cursor.min(chars.len());
    while start > 0 && is_word_char(chars[start - 1]) {
        start -= 1;
    }
    let mut end = cursor.min(chars.len());
    while end < chars.len() && is_word_char(chars[end]) {
        end += 1;
    }
    if start == end {
        return None;
    }
    let token: String = chars[start..end].iter().collect();
    let (found, after) = *Orderless::new(&token).ranges(content).first()?;
    let content_chars: Vec<char> = content.chars().collect();
    let mut word_start = found;
    while word_start > 0 && is_word_char(content_chars[word_start - 1]) {
        word_start -= 1;
    }
    let mut word_end = after;
    while word_end < content_chars.len() && is_word_char(content_chars[word_end]) {
        word_end += 1;
    }
    let replacement: String = content_chars[word_start..word_end].iter().collect();
    let from = char_to_byte(query, start);
    let to = char_to_byte(query, end);
    query.replace_range(from..to, &replacement);
    Some(start + replacement.chars().count())
}

#[cfg(test)]
mod tests {
    use super::{change_next_word_case, WordCase};

    #[test]
    fn word_case_commands_change_the_word_after_point() {
        let mut query = "one tWo ÉTÉ".to_owned();
        let cursor = change_next_word_case(&mut query, 4, WordCase::Capitalize).unwrap();
        assert_eq!((query.as_str(), cursor), ("one Two ÉTÉ", 7));
        let cursor = change_next_word_case(&mut query, cursor, WordCase::Lower).unwrap();
        assert_eq!((query.as_str(), cursor), ("one Two été", 11));
        let cursor = change_next_word_case(&mut query, 4, WordCase::Upper).unwrap();
        assert_eq!((query.as_str(), cursor), ("one TWO été", 7));
    }
}
