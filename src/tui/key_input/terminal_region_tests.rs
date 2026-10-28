use super::*;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

#[test]
fn mouse_input_uses_only_the_presented_terminal_region() {
    let at = |row| {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 7,
            row,
            modifiers: KeyModifiers::CONTROL,
        })
    };
    for row in [10, 12] {
        let Event::Mouse(mouse) = local_event(at(row), Some((10, 3))) else {
            panic!("inside contents")
        };
        assert_eq!(mouse.row, row - 10);
        assert_eq!(mouse.column, 7);
        assert_eq!(mouse.modifiers, KeyModifiers::CONTROL);
    }
    for (event, region) in [
        (at(9), Some((10, 3))),
        (at(13), Some((10, 3))),
        (at(10), None),
    ] {
        let Event::Key(key) = local_event(event, region) else {
            panic!("outside contents")
        };
        assert_eq!(key.kind, KeyEventKind::Release);
        assert_eq!(key.code, KeyCode::Null);
    }
    let key = Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert_eq!(local_event(key.clone(), None), key);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::hint::black_box(local_event(at(10), Some((10, 3))));
        }
    });
    assert_eq!(allocations, 0);
}
