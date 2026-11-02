use super::*;

struct Event;
impl Grammar for Event {
    fn parse(_: &[u8], _: bool) -> io::Result<Option<Self>> {
        Ok(None)
    }
    fn escape() -> Self {
        Self
    }
    fn paste(_: String) -> Option<Self> {
        None
    }
}

#[test]
fn parser_constructors_apply_the_configured_bare_escape_window() {
    let at = Instant::now();
    let mut parser = Parser::<Event>::with_escape_window(Duration::from_millis(37));
    assert_eq!(parser.advance(b"\x1b", at, false).0, 1);
    assert_eq!(
        parser.bare_esc_deadline(),
        Some(at + Duration::from_millis(37))
    );

    let mut batch = BatchParser::<Event>::with_escape_window(Duration::ZERO);
    batch.advance_at(b"\x1b", false, at);
    assert_eq!(batch.deadline(), Some(at));
    batch.finalize(at);
    assert!(batch.next().is_some());
}

#[test]
fn boundary_waits_for_partial_sequences_and_paste() {
    let at = Instant::now();
    let mut parser = Parser::<Event>::with_escape_window(Duration::ZERO);
    assert!(parser.at_boundary());
    parser.advance(b"\x1b", at, false);
    assert!(!parser.at_boundary());
    parser.finalize_bare_esc(at);
    assert!(parser.at_boundary());
    parser.advance(b"\x1b[200~payload", at, false);
    assert!(!parser.at_boundary());
    parser.advance(b"\x1b[201~", at, false);
    assert!(parser.at_boundary());
}
