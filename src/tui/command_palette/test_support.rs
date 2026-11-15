use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub(in crate::tui) fn boundary_keymap() -> Keymap {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.bind_kbd("g s", ViewCommand::Help).unwrap();
    map.bind_kbd("g e", ViewCommand::Help).unwrap();
    map.bind_kbd("C-x s", ViewCommand::Start).unwrap();
    map.bind_kbd("C-x e", ViewCommand::End).unwrap();
    map
}

pub(in crate::tui) fn palette_key(
    palette: &mut CommandPalette,
    code: KeyCode,
    app: &mut App,
    view: &mut Option<SourceView>,
    layout: FrameLayout,
) -> Action {
    palette.handle(
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE)),
        app,
        view,
        30,
        layout,
    )
}

pub(in crate::tui) fn type_query(
    palette: &mut CommandPalette,
    query: &str,
    app: &mut App,
    view: &mut Option<SourceView>,
    layout: FrameLayout,
) {
    for ch in query.chars() {
        palette_key(palette, KeyCode::Char(ch), app, view, layout);
    }
}
