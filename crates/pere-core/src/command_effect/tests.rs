use super::*;

#[test]
fn messages_index_their_arena_and_clear_keeps_capacity() {
    let mut effects = Effects::default();
    effects.message("first", 0);
    effects.move_point(7, true, false);
    effects.message("second", 2);
    let texts: Vec<_> = effects
        .effects
        .iter()
        .filter_map(|effect| match *effect {
            Effect::Message {
                first,
                count,
                level,
            } => Some((effects.message_text(first, count), level)),
            _ => None,
        })
        .collect();
    assert_eq!(texts, [("first", 0), ("second", 2)]);
    assert_eq!(
        effects.effects[1],
        Effect::MovePoint {
            byte: 7,
            after: true,
            push_mark: false
        }
    );
    let capacity = (effects.effects.capacity(), effects.messages.capacity());
    effects.clear();
    assert!(effects.effects.is_empty() && effects.messages.is_empty());
    assert_eq!(
        (effects.effects.capacity(), effects.messages.capacity()),
        capacity
    );
}

#[test]
fn file_edits_apply_in_order_and_refuse_bad_ranges() {
    let edit = |ranges: &[(std::ops::Range<usize>, &str)]| FileEdit {
        replacements: ranges
            .iter()
            .map(|(range, text)| Replacement {
                range: range.clone(),
                text: (*text).to_owned(),
            })
            .collect(),
        ..FileEdit::default()
    };
    let text = "- [ ] é one\n";
    assert_eq!(
        edit(&[(12..12, " → yes"), (2..5, "[X]")]).apply_valid(text),
        "- [X] é one → yes\n"
    );
    assert_eq!(edit(&[]).apply_valid(text), text);
    // An insertion where a replacement starts, listed after it.
    assert_eq!(
        edit(&[(2..5, "[X]"), (2..2, "!")]).apply_valid(text),
        "- ![X] é one\n"
    );
    // Out of bounds, inside a character, overlapping and reversed.
    for ranges in [
        &[(12..14, "x")][..],
        &[(7..8, "x")],
        &[(2..5, "a"), (4..6, "b")],
        &[(std::ops::Range { start: 5, end: 2 }, "x")],
    ] {
        assert!(!edit(ranges).valid(text), "{ranges:?}");
    }
}

#[test]
fn a_native_answer_clears_its_edit_and_prompt() {
    let mut answer = NativeAnswer::default();
    answer.message("kept capacity", 0);
    answer.edit_file(FileEdit::default());
    answer.prompt("Label:", "initial".to_owned(), 3);
    answer.clear();
    assert!(answer.effects.effects.is_empty());
    assert_eq!(answer.take_edit(), None);
    assert_eq!(answer.take_prompt(), None);
}
