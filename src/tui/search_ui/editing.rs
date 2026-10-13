//! Shared Unicode query editing and selected-word completion.

use super::Orderless;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum QueryEdit {
    Changed,
    Moved,
    Ignored,
}

/// The one Unicode-aware query editor used by isearch and its pickers.
pub(in crate::tui) fn edit_query(
    query: &mut String,
    cursor: &mut usize,
    key: KeyEvent,
) -> QueryEdit {
    let mut modifiers = key.modifiers;
    if modifiers.contains(KeyModifiers::META) {
        modifiers.remove(KeyModifiers::META);
        modifiers.insert(KeyModifiers::ALT);
    }
    let operation = match (modifiers, key.code) {
        (_, KeyCode::Backspace) => QueryEditCommand::Backspace,
        (KeyModifiers::NONE, KeyCode::Delete) | (KeyModifiers::CONTROL, KeyCode::Char('d')) => {
            QueryEditCommand::DeleteForward
        }
        (KeyModifiers::NONE, KeyCode::Left) => QueryEditCommand::BackwardChar,
        (KeyModifiers::NONE, KeyCode::Right) => QueryEditCommand::ForwardChar,
        (KeyModifiers::CONTROL, KeyCode::Char('a')) => QueryEditCommand::Start,
        (KeyModifiers::CONTROL, KeyCode::Char('e')) => QueryEditCommand::End,
        (KeyModifiers::CONTROL, KeyCode::Char('b')) => QueryEditCommand::BackwardChar,
        (KeyModifiers::CONTROL, KeyCode::Char('f')) => QueryEditCommand::ForwardChar,
        (KeyModifiers::CONTROL, KeyCode::Char('k')) => QueryEditCommand::KillLine,
        (KeyModifiers::CONTROL, KeyCode::Char('u')) => QueryEditCommand::KillAll,
        (KeyModifiers::CONTROL, KeyCode::Char('w')) => QueryEditCommand::KillBackwardWord,
        (KeyModifiers::ALT, KeyCode::Char('b')) => QueryEditCommand::BackwardWord,
        (KeyModifiers::ALT, KeyCode::Char('f')) => QueryEditCommand::ForwardWord,
        (KeyModifiers::ALT, KeyCode::Char('d')) => QueryEditCommand::DeleteWord,
        (KeyModifiers::ALT, KeyCode::Char('c')) => {
            QueryEditCommand::ChangeWordCase(WordCase::Capitalize)
        }
        (KeyModifiers::ALT, KeyCode::Char('l')) => {
            QueryEditCommand::ChangeWordCase(WordCase::Lower)
        }
        (KeyModifiers::ALT, KeyCode::Char('u')) => {
            QueryEditCommand::ChangeWordCase(WordCase::Upper)
        }
        (KeyModifiers::NONE | KeyModifiers::SHIFT, KeyCode::Char(_)) => {
            let Some(ch) = crate::tui::keymap::typed_char(key) else {
                return QueryEdit::Ignored;
            };
            QueryEditCommand::Insert(ch)
        }
        _ => return QueryEdit::Ignored,
    };
    apply_query_edit(query, cursor, operation)
}

#[derive(Clone, Copy)]
enum QueryEditCommand {
    Backspace,
    DeleteForward,
    BackwardChar,
    ForwardChar,
    Start,
    End,
    KillLine,
    KillAll,
    KillBackwardWord,
    BackwardWord,
    ForwardWord,
    DeleteWord,
    ChangeWordCase(WordCase),
    Insert(char),
}

/// Execute a named query-edit command without translating it to a key event.
pub(in crate::tui) fn edit_query_command(
    query: &mut String,
    cursor: &mut usize,
    command: crate::tui::keymap::Command,
) -> QueryEdit {
    use crate::tui::keymap::Command as C;
    let operation = match command {
        C::InputStart => QueryEditCommand::Start,
        C::InputEnd => QueryEditCommand::End,
        C::InputBackwardChar => QueryEditCommand::BackwardChar,
        C::InputForwardChar => QueryEditCommand::ForwardChar,
        C::InputBackwardWord => QueryEditCommand::BackwardWord,
        C::InputForwardWord => QueryEditCommand::ForwardWord,
        C::InputDeleteWord => QueryEditCommand::DeleteWord,
        C::InputCapitalizeWord => QueryEditCommand::ChangeWordCase(WordCase::Capitalize),
        C::InputLowercaseWord => QueryEditCommand::ChangeWordCase(WordCase::Lower),
        C::InputUppercaseWord => QueryEditCommand::ChangeWordCase(WordCase::Upper),
        C::InputKillLine => QueryEditCommand::KillLine,
        C::InputKillAll => QueryEditCommand::KillAll,
        C::InputKillBackwardWord => QueryEditCommand::KillBackwardWord,
        C::InputDeleteBackward => QueryEditCommand::Backspace,
        C::InputDeleteForward => QueryEditCommand::DeleteForward,
        _ => return QueryEdit::Ignored,
    };
    apply_query_edit(query, cursor, operation)
}

fn apply_query_edit(
    query: &mut String,
    cursor: &mut usize,
    operation: QueryEditCommand,
) -> QueryEdit {
    match operation {
        QueryEditCommand::Backspace => {
            let start = previous_char_boundary(query, *cursor);
            if start == *cursor {
                return QueryEdit::Ignored;
            }
            query.replace_range(start..*cursor, "");
            *cursor = start;
            QueryEdit::Changed
        }
        QueryEditCommand::DeleteForward => {
            if *cursor == query.len() {
                return QueryEdit::Ignored;
            }
            let end = query[*cursor..]
                .char_indices()
                .nth(1)
                .map_or(query.len(), |(index, _)| *cursor + index);
            query.replace_range(*cursor..end, "");
            QueryEdit::Changed
        }
        QueryEditCommand::BackwardChar => {
            *cursor = previous_char_boundary(query, *cursor);
            QueryEdit::Moved
        }
        QueryEditCommand::ForwardChar => {
            *cursor = query[*cursor..]
                .char_indices()
                .nth(1)
                .map_or(query.len(), |(index, _)| *cursor + index);
            QueryEdit::Moved
        }
        QueryEditCommand::Start => {
            *cursor = 0;
            QueryEdit::Moved
        }
        QueryEditCommand::End => {
            *cursor = query.len();
            QueryEdit::Moved
        }
        QueryEditCommand::KillLine => {
            if *cursor == query.len() {
                return QueryEdit::Ignored;
            }
            query.truncate(*cursor);
            QueryEdit::Changed
        }
        QueryEditCommand::KillAll => {
            if query.is_empty() {
                return QueryEdit::Ignored;
            }
            query.clear();
            *cursor = 0;
            QueryEdit::Changed
        }
        QueryEditCommand::KillBackwardWord => {
            let start = char_to_byte(
                query,
                previous_word_start(query, query[..*cursor].chars().count()),
            );
            if start == *cursor {
                return QueryEdit::Ignored;
            }
            query.replace_range(start..*cursor, "");
            *cursor = start;
            QueryEdit::Changed
        }
        QueryEditCommand::BackwardWord => {
            *cursor = char_to_byte(
                query,
                previous_word_start(query, query[..*cursor].chars().count()),
            );
            QueryEdit::Moved
        }
        QueryEditCommand::ForwardWord => {
            *cursor = char_to_byte(
                query,
                next_word_end(query, query[..*cursor].chars().count()),
            );
            QueryEdit::Moved
        }
        QueryEditCommand::DeleteWord => {
            let end = char_to_byte(
                query,
                next_word_end(query, query[..*cursor].chars().count()),
            );
            if end == *cursor {
                return QueryEdit::Ignored;
            }
            query.replace_range(*cursor..end, "");
            QueryEdit::Changed
        }
        QueryEditCommand::ChangeWordCase(case) => {
            let Some(chars) = change_next_word_case(query, query[..*cursor].chars().count(), case)
            else {
                return QueryEdit::Ignored;
            };
            *cursor = char_to_byte(query, chars);
            QueryEdit::Changed
        }
        QueryEditCommand::Insert(ch) => {
            query.insert(*cursor, ch);
            *cursor += ch.len_utf8();
            QueryEdit::Changed
        }
    }
}

/// Insert one terminal paste payload into a query through the shared Unicode
/// editor. Control characters are omitted, and the cursor remains a byte
/// boundary in the resulting UTF-8 string.
pub(in crate::tui) fn insert_paste(
    query: &mut String,
    cursor: &mut usize,
    text: &str,
) -> QueryEdit {
    let insertion: String = text
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    if insertion.is_empty() {
        return QueryEdit::Ignored;
    }
    query.insert_str(*cursor, &insertion);
    *cursor += insertion.len();
    QueryEdit::Changed
}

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

pub(crate) fn complete_search_word_at(
    query: &mut String,
    cursor: usize,
    content: &str,
    occurrence_start: Option<usize>,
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
    let ranges = Orderless::new(&token).ranges(content);
    let (found, after) = if let Some(start) = occurrence_start {
        *ranges.iter().find(|(from, _)| *from == start).or_else(|| {
            ranges
                .iter()
                .find(|(from, to)| *from <= start && start < *to)
        })?
    } else {
        *ranges.first()?
    };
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
    use super::{change_next_word_case, edit_query, insert_paste, QueryEdit, WordCase};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn paste_inserts_sanitized_unicode_at_the_shared_query_cursor() {
        let mut query = "a界z".to_owned();
        let mut cursor = "a界".len();
        assert_eq!(
            insert_paste(&mut query, &mut cursor, "🙂\n\u{1b}b"),
            QueryEdit::Changed
        );
        assert_eq!((query.as_str(), cursor), ("a界🙂bz", "a界🙂b".len()));
        assert_eq!(
            insert_paste(&mut query, &mut cursor, "\n\u{1b}"),
            QueryEdit::Ignored
        );
    }

    #[test]
    fn forward_delete_removes_one_unicode_character_and_stops_at_end() {
        let mut ascii = "abc".to_owned();
        let mut ascii_cursor = 0;
        let delete = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(
            edit_query(&mut ascii, &mut ascii_cursor, delete),
            QueryEdit::Changed
        );
        assert_eq!((ascii.as_str(), ascii_cursor), ("bc", 0));

        let mut query = "a界🙂z".to_owned();
        let mut cursor = 1;

        assert_eq!(
            edit_query(&mut query, &mut cursor, delete),
            QueryEdit::Changed
        );
        assert_eq!((query.as_str(), cursor), ("a🙂z", 1));

        assert_eq!(
            edit_query(
                &mut query,
                &mut cursor,
                KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE),
            ),
            QueryEdit::Changed
        );
        assert_eq!((query.as_str(), cursor), ("az", 1));

        cursor = query.len();
        assert_eq!(
            edit_query(&mut query, &mut cursor, delete),
            QueryEdit::Ignored
        );
        assert_eq!((query.as_str(), cursor), ("az", 2));

        let mut empty = String::new();
        let mut empty_cursor = 0;
        assert_eq!(
            edit_query(&mut empty, &mut empty_cursor, delete),
            QueryEdit::Ignored
        );
    }

    #[test]
    fn backspace_still_removes_one_unicode_character_before_point() {
        let mut query = "éx".to_owned();
        let mut cursor = "é".len();
        assert_eq!(
            edit_query(
                &mut query,
                &mut cursor,
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            ),
            QueryEdit::Changed
        );
        assert_eq!((query.as_str(), cursor), ("x", 0));
    }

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
