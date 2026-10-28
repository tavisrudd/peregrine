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
