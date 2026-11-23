use super::*;
use crate::document::mode::ORG_MODE;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn many_choices() -> Keymap {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for letter in 'a'..='z' {
        if letter == 'a' {
            continue;
        }
        map.bind_kbd(&format!("x {letter}"), Command::ShowLog)
            .unwrap();
    }
    map.bind_kbd("x a q", Command::ShowLog).unwrap();
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        super::super::keymap::Resolution::Prefix
    );
    map
}

#[test]
fn phone_pages_and_help_keep_the_pending_prefix() {
    let mut map = many_choices();
    let mut menu = Menu::default();
    let size = super::super::ScreenSize {
        width: 54,
        height: 20,
    };
    let rect = menu
        .refresh(&map, WindowRef::PRIMARY, size, 19, true)
        .unwrap();
    assert!(rect.height > 1 && rect.height < 19);
    let mut canvas = Canvas::new(54, 20);
    menu.paint(&mut canvas);
    assert!((rect.y..rect.y + rect.height).any(|row| canvas.row_text(row).contains("core/")));
    assert!(menu.footer().unwrap().contains("1/"));
    assert!(menu.command(Command::WhichKeyNextPage));
    assert!(menu.footer().unwrap().contains("2/"));
    menu.paint(&mut canvas);
    assert!(canvas.row_text(rect.y).contains(':'));
    assert!(menu.command(Command::WhichKeyHelp));
    menu.paint(&mut canvas);
    assert!((rect.y..rect.y + rect.height).any(|row| canvas.row_text(row).contains("Show")));
    assert!(map.which_key_choices().is_some());
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
        super::super::keymap::Resolution::Prefix
    );
    menu.refresh(&map, WindowRef::PRIMARY, size, 19, true)
        .unwrap();
    assert!(menu.footer().unwrap().starts_with("x a →"));
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        super::super::keymap::Resolution::Command(Command::ShowLog)
    );
}

#[test]
fn warm_menu_paint_and_cache_lookup_allocate_nothing() {
    let map = many_choices();
    let mut menu = Menu::default();
    let size = super::super::ScreenSize {
        width: 100,
        height: 30,
    };
    menu.refresh(&map, WindowRef::PRIMARY, size, 29, true)
        .unwrap();
    let mut canvas = Canvas::new(100, 30);
    canvas.begin_frame(100, 30);
    menu.paint(&mut canvas);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..20 {
            canvas.begin_frame(100, 30);
            menu.refresh(&map, WindowRef::PRIMARY, size, 29, true);
            menu.paint(&mut canvas);
            let _ = map.which_key_control(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn owner_generation_and_size_changes_reset_paging_cache() {
    let mut map = many_choices();
    let mut menu = Menu::default();
    let size = super::super::ScreenSize {
        width: 54,
        height: 8,
    };
    menu.refresh(&map, WindowRef::PRIMARY, size, 7, true)
        .unwrap();
    menu.command(Command::WhichKeyNextPage);
    menu.command(Command::WhichKeyHelp);
    assert_eq!(menu.page, 1);
    assert!(menu.help);
    // A warm frame retains the page and its formatted footer verbatim.
    let footer = menu.footer().unwrap().as_ptr();
    menu.refresh(&map, WindowRef::PRIMARY, size, 7, true);
    assert_eq!(menu.page, 1);
    assert_eq!(menu.footer().unwrap().as_ptr(), footer);
    let other = WindowRef {
        frame: super::super::window::FrameId(1),
        window: WindowRef::PRIMARY.window,
    };
    menu.refresh(&map, other, size, 7, true);
    assert_eq!(menu.page, 0);
    assert!(!menu.help);
    menu.command(Command::WhichKeyNextPage);
    let wider = super::super::ScreenSize {
        width: 100,
        height: 8,
    };
    menu.refresh(&map, other, wider, 7, true);
    assert_eq!(menu.page, 0);
    menu.command(Command::WhichKeyNextPage);
    map.bind_kbd("x 9", Command::ShowLog).unwrap();
    menu.refresh(&map, other, wider, 7, true);
    assert_eq!(menu.page, 0);
}

#[test]
fn unicode_keys_keep_colons_aligned_within_narrow_cells() {
    let mut menu = Menu::default();
    menu.entries = vec![
        Choice {
            key: "界".to_owned(),
            command: "core/first".to_owned(),
            help: "First.",
            prefix: false,
            key_cells: 2,
            command_cells: 10,
        },
        Choice {
            key: "a".to_owned(),
            command: "core/second".to_owned(),
            help: "Second.",
            prefix: false,
            key_cells: 1,
            command_cells: 11,
        },
    ];
    menu.fit = ResponsivePolicy::prefix_menu_fit(
        24,
        8,
        menu.entries
            .iter()
            .map(|entry| (entry.key_cells, entry.command_cells)),
    );
    menu.rect = Some(Rect {
        x: 0,
        y: 0,
        width: 24,
        height: 2,
    });
    let mut canvas = Canvas::new(24, 2);
    menu.paint(&mut canvas);
    let first = canvas.row_text(0);
    let second = canvas.row_text(1);
    let colon_cell = |row: &str| UnicodeWidthStr::width(&row[..row.find(':').unwrap()]);
    assert_eq!(colon_cell(&first), colon_cell(&second));
    assert!(first.starts_with("界"));
    assert!(second.starts_with('a'));
    assert!(UnicodeWidthStr::width(first.as_str()) <= 24);
    assert!(UnicodeWidthStr::width(second.as_str()) <= 24);
}
