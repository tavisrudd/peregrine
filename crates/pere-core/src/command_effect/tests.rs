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
