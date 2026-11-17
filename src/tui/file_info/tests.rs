use super::{Action, FileInfo};
use crate::test_fixtures::key;
use crossterm::event::{KeyCode, KeyModifiers};

#[test]
fn handle_cycles_the_skin_and_closes_on_escape_q_and_c_g() {
    let mut info = FileInfo::open(
        std::env::temp_dir(),
        None,
        crate::test_fixtures::CATALOG.fallback(),
    );
    std::assert_matches!(
        info.handle(&key(KeyCode::Char('s'), KeyModifiers::NONE)),
        Action::Skin(_)
    );
    assert_eq!(
        info.handle(&key(KeyCode::Char('x'), KeyModifiers::NONE)),
        Action::Keep
    );
    for close in [
        key(KeyCode::Esc, KeyModifiers::NONE),
        key(KeyCode::Char('q'), KeyModifiers::NONE),
        key(KeyCode::Char('g'), KeyModifiers::CONTROL),
    ] {
        assert_eq!(info.handle(&close), Action::Close);
    }
}
