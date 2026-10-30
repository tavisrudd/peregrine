use super::*;
type Parser = pere_input::BatchParser<InternalEvent>;
use crossterm::event::{Event, KeyCode, KeyEvent, MouseButton, MouseEventKind};

#[test]
fn retains_split_unicode_and_terminal_sequences() {
    let mut parser = Parser::default();
    parser.advance(&[0xc3], true);
    assert_eq!(parser.next(), None);
    parser.advance(&[0xa9], false);
    assert_eq!(
        parser.next(),
        Some(InternalEvent::Event(Event::Key(KeyEvent::from(
            KeyCode::Char('é')
        ))))
    );
    parser.advance(b"\x1b[", true);
    assert_eq!(parser.next(), None);
    parser.advance(b"A", false);
    assert_eq!(
        parser.next(),
        Some(InternalEvent::Event(Event::Key(KeyCode::Up.into())))
    );
}

#[test]
fn shares_mouse_paste_and_control_decoding() {
    let mut parser = Parser::default();
    parser.advance(b"\x1b[<0;3;5M\x03", false);
    assert!(
        matches!(parser.next(), Some(InternalEvent::Event(Event::Mouse(event)))
        if event.kind == MouseEventKind::Down(MouseButton::Left) && event.column == 2 && event.row == 4)
    );
    assert!(
        matches!(parser.next(), Some(InternalEvent::Event(Event::Key(event)))
        if event.code == KeyCode::Char('c') && event.modifiers == crossterm::event::KeyModifiers::CONTROL)
    );
    {
        parser.advance(b"\x1b[200~hello", true);
        assert_eq!(parser.next(), None);
        parser.advance(b"\x1b[201~", false);
        assert_eq!(
            parser.next(),
            Some(InternalEvent::Event(Event::Paste("hello".into())))
        );
    }
}

#[test]
fn decodes_fragmented_in_band_resize_and_keeps_following_input() {
    let mut parser = Parser::default();
    parser.advance(b"\x1b[48;30;", true);
    assert_eq!(parser.next(), None);
    parser.advance(b"100;0;0tx", false);
    assert_eq!(
        parser.next(),
        Some(InternalEvent::Event(Event::Resize(100, 30)))
    );
    assert!(
        matches!(parser.next(), Some(InternalEvent::Event(Event::Key(event))) if event.code == KeyCode::Char('x'))
    );
    parser.advance(b"\x1b[48;0;100;0;0t", false);
    assert_eq!(parser.next(), None);
    parser.advance(b"\x1b[48;30;65536;0;0t", false);
    assert_eq!(parser.next(), None);
}

#[test]
fn warm_key_batches_retain_their_storage() {
    let mut parser = Parser::default();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            parser.advance(b"\x1b[A\x1b[B\x1b[C\x1b[D", false);
            assert_eq!(parser.by_ref().count(), 4);
        }
    });
    assert_eq!(allocations, 0);
}
