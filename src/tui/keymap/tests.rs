use super::registry::CommandStack;
use super::*;
use crate::alloc_count::count_allocations;
use crate::document::mode::{MARKDOWN_MODE, ORG_MODE};
use crate::mode::LOG_MODE;
use pere_lang::modes::RUST_MODE;
use pere_syntax::prog::FUNDAMENTAL_MODE;
#[cfg(target_pointer_width = "64")]
use std::mem::size_of;

#[test]
fn resolved_keyboard_sequence_preserves_prefix_and_explicit_truncation() {
    let mut map = Keymap::default();
    map.bind_kbd("C-x C-f", Command::Start).unwrap();
    map.bind_kbd("a b c d e f g h i j", Command::End).unwrap();
    let control = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL);
    assert_eq!(map.feed(control('x')), Resolution::Prefix);
    assert_eq!(map.last_key_sequence(), None);
    assert_eq!(map.feed(control('f')), Resolution::Command(Command::Start));
    let sequence = map.last_key_sequence().unwrap();
    assert_eq!((sequence.len, sequence.total), (2, 2));
    assert_eq!(sequence.keys[..sequence.len], [control('x'), control('f')]);
    let description = sequence.keys[..sequence.len]
        .iter()
        .map(|key| KeyChord::from(*key).label())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(description, "C-x C-f");
    for ch in "abcdefghij".chars() {
        map.feed(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let sequence = map.last_key_sequence().unwrap();
    assert_eq!((sequence.len, sequence.total), (8, 10));
    assert_eq!(
        sequence.keys.map(|key| key.code),
        ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'].map(KeyCode::Char)
    );
    map.cancel();
    assert_eq!(map.last_key_sequence(), None);
    map.feed(control('x'));
    assert_eq!(map.last_key_sequence(), None);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
        Resolution::Undefined
    );
    assert_eq!(map.last_key_sequence(), None);
}

#[test]
fn resolved_keyboard_sequence_does_not_invent_paste_or_pointer_keys() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[Mode::EntrySearch]);
    let key = KeyEvent::new(KeyCode::Char('~'), KeyModifiers::NONE);
    map.feed(key);
    let sequence = map.last_key_sequence().unwrap();
    assert_eq!(
        (sequence.len, sequence.total, sequence.keys[0]),
        (1, 1, key)
    );
    map.override_command(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::ALT));
    assert_eq!(map.last_key_sequence().unwrap().total, 1);
    assert_eq!(
        map.feed_paste(),
        Resolution::Command(Command::InputSelfInsert)
    );
    assert_eq!(map.last_key_sequence(), None);
    map.mouse_command(
        PointerArea::PreparedAction,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        },
    );
    assert_eq!(map.last_key_sequence(), None);
}

#[test]
fn resolution_evidence_records_winning_map_and_complete_prefix() {
    let mut map = Keymap::default();
    let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    map.bind_kbd("j", Command::LineDown).unwrap();
    map.bind_kbd_in(Scope::Major(ORG_MODE.name), "j", Command::LineUp)
        .unwrap();
    map.bind_kbd_in(Scope::Minor(Mode::Isearch), "j", Command::IsearchForward)
        .unwrap();
    map.bind_kbd_in(Scope::Major(ORG_MODE.name), "g j", Command::End)
        .unwrap();
    map.set_modes(&ORG_MODE, &[Mode::Isearch]);
    assert_eq!(
        map.feed(key('j')),
        Resolution::Command(Command::IsearchForward)
    );
    assert_eq!(
        map.last_resolution(),
        Some(ResolutionEvidence {
            map: ResolvedMap::Scope(Scope::Minor(Mode::Isearch)),
            sequence_len: 1,
            shift_translated: false,
        })
    );
    // A pure help/eligibility query cannot replace the admitted evidence.
    map.resolve_single(key('g'));
    assert_eq!(
        map.last_resolution().unwrap().map,
        ResolvedMap::Scope(Scope::Minor(Mode::Isearch))
    );
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(map.last_resolution(), None);
    assert_eq!(map.feed(key('j')), Resolution::Command(Command::LineUp));
    assert_eq!(
        map.last_resolution().unwrap().map,
        ResolvedMap::Scope(Scope::Major(ORG_MODE.name))
    );
    assert_eq!(map.feed(key('g')), Resolution::Prefix);
    assert_eq!(map.last_resolution(), None);
    assert_eq!(map.feed(key('j')), Resolution::Command(Command::End));
    assert_eq!(
        map.last_resolution(),
        Some(ResolutionEvidence {
            map: ResolvedMap::Scope(Scope::Major(ORG_MODE.name)),
            sequence_len: 2,
            shift_translated: false,
        })
    );
    map.cancel();
    assert_eq!(map.last_resolution(), None);
    map.set_modes(&FUNDAMENTAL_MODE, &[]);
    assert_eq!(map.feed(key('j')), Resolution::Command(Command::LineDown));
    assert_eq!(
        map.last_resolution().unwrap().map,
        ResolvedMap::Scope(Scope::Global)
    );
    assert_eq!(map.feed(key('z')), Resolution::Unbound);
    assert_eq!(map.last_resolution(), None);
    map.set_modes(&ORG_MODE, &[Mode::Confirm]);
    assert_eq!(map.feed(key('j')), Resolution::Unbound);
    assert_eq!(map.last_resolution(), None);
}

#[test]
fn fallback_override_and_failed_prefix_evidence_never_reuse_a_map() {
    let mut map = Keymap::default();
    map.set_typing_command(Mode::EntrySearch, Some(Command::InputSelfInsert));
    let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    map.bind_kbd("g j", Command::End).unwrap();
    map.bind_kbd_in(Scope::Override, "M--", Command::Quit)
        .unwrap();
    map.set_modes(&ORG_MODE, &[Mode::EntrySearch]);
    assert_eq!(
        map.feed(key('a')),
        Resolution::Command(Command::InputSelfInsert)
    );
    assert_eq!(
        map.resolve_single_with_evidence(key('b')),
        (
            Resolution::Command(Command::InputSelfInsert),
            Some(ResolutionEvidence {
                map: ResolvedMap::Fallback(Mode::EntrySearch),
                sequence_len: 1,
                shift_translated: false,
            })
        )
    );
    assert_eq!(
        map.last_resolution().unwrap().map,
        ResolvedMap::Fallback(Mode::EntrySearch)
    );
    assert_eq!(map.feed(key('g')), Resolution::Prefix);
    assert_eq!(map.last_resolution(), None);
    assert_eq!(map.feed(key('z')), Resolution::Undefined);
    assert_eq!(map.last_resolution(), None);
    assert_eq!(map.feed(key('g')), Resolution::Prefix);
    assert_eq!(
        map.override_command(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::ALT)),
        Some(Command::Quit)
    );
    assert_eq!(
        map.last_resolution(),
        Some(ResolutionEvidence {
            map: ResolvedMap::Scope(Scope::Override),
            sequence_len: 1,
            shift_translated: false,
        })
    );
    assert_eq!(map.override_command(key('x')), None);
    assert_eq!(map.last_resolution(), None);
}

#[test]
fn warmed_resolution_evidence_and_explicit_pointer_queries_allocate_nothing() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.bind_kbd_in(
        Scope::Major(ORG_MODE.name),
        "<prepared-action> <down-mouse-1>",
        Command::Start,
    )
    .unwrap();
    map.set_modes(&FUNDAMENTAL_MODE, &[]);
    let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    map.feed(key('g'));
    map.feed(key('s'));
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: 1,
        modifiers: KeyModifiers::NONE,
    };
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(map.feed(key('g')), Resolution::Prefix);
            assert_eq!(map.feed(key('s')), Resolution::Command(Command::Start));
            assert_eq!(map.last_resolution().unwrap().sequence_len, 2);
            assert_eq!(map.last_key_sequence().unwrap().total, 2);
            let (_, evidence) = map
                .mouse_resolution_for(&ORG_MODE, &[], PointerArea::PreparedAction, mouse)
                .unwrap();
            assert_eq!(
                evidence.map,
                ResolvedMap::Scope(Scope::Major(ORG_MODE.name))
            );
            assert_eq!(map.last_resolution().unwrap().sequence_len, 2);
            assert_eq!(
                map.mouse_command(PointerArea::PreparedAction, mouse),
                Some(Command::InspectAction)
            );
            assert_eq!(
                map.last_resolution().unwrap().map,
                ResolvedMap::Scope(Scope::Global)
            );
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn explicit_companion_close_map_yields_to_search_and_keeps_hot_modes_static() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let quit = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
    use super::super::input_orchestration::{ActiveFor, MinorModeFacts, active_minor_modes};
    let companion = MinorModeFacts {
        companion: true,
        ..Default::default()
    };
    let modes = active_minor_modes(&companion, ActiveFor::Keys);
    assert_eq!(modes.as_ref(), &[Mode::CompanionPreview]);
    map.set_modes(&ORG_MODE, modes.as_ref());
    assert_eq!(map.feed(quit), Resolution::Command(Command::ClosePreview));
    let searching = MinorModeFacts {
        window: Some(Mode::Isearch),
        ..companion
    };
    let modes = active_minor_modes(&searching, ActiveFor::Keys);
    assert_eq!(modes.as_ref(), &[Mode::Minibuffer, Mode::Isearch]);
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            std::hint::black_box(active_minor_modes(
                std::hint::black_box(&MinorModeFacts {
                    buffer: crate::tui::survey::tests::survey_on(),
                    card: true,
                    ..companion
                }),
                ActiveFor::Keys,
            ));
        }
    });
    assert_eq!(allocations, 0);
}
#[test]
fn prepared_action_uses_one_named_mode_and_pointer_command() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in [
        &crate::mode::INTERACTION_STATS_MODE,
        &crate::mode::INSPECTION_MODE,
    ] {
        map.set_modes(mode, &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Resolution::Command(Command::InspectAction)
        );
        assert!(Command::InspectAction.available(&CommandContext::for_mode(mode)));
    }
    assert!(!Command::InspectAction.available(&CommandContext::for_mode(&ORG_MODE)));
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(
        map.mouse_command(PointerArea::PreparedAction, mouse),
        Some(Command::InspectAction)
    );
}
#[test]
fn d_toggles_drawers_in_org_mode_only() {
    let d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE);
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(map.feed(d), Resolution::Command(Command::ToggleDrawers));
    map.set_modes(&crate::document::mode::MARKDOWN_MODE, &[]);
    assert_eq!(map.feed(d), Resolution::Unbound);
    // The statistics mode binds no `d` itself, so it inherits Org's.
    map.set_modes(&crate::mode::INTERACTION_STATS_MODE, &[]);
    assert_eq!(map.feed(d), Resolution::Command(Command::ToggleDrawers));
    assert!(
        map.where_is(
            Scope::Major(crate::mode::INTERACTION_STATS_MODE.name),
            Command::DumpInteractionStats,
        )
        .is_empty()
    );
    assert!(Command::all().any(|listed| listed == Command::DumpInteractionStats));
}

#[test]
fn interaction_statistics_uses_global_recenter_and_snapshot_binding() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let refresh = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
    map.set_modes(&crate::mode::INTERACTION_STATS_MODE, &[]);
    assert_eq!(
        map.feed(refresh),
        Resolution::Command(Command::RecenterOrReload)
    );
    assert!(
        map.where_is(
            Scope::Major(crate::mode::INTERACTION_STATS_MODE.name),
            Command::RefreshInteractionStats,
        )
        .is_empty()
    );
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        map.feed(refresh),
        Resolution::Command(Command::RecenterOrReload)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)),
        Resolution::Prefix
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE)),
        Resolution::Command(Command::InteractionStats)
    );
    assert_eq!(
        Command::InteractionStats
            .identity()
            .render(NameDisplay::Qualified),
        "core/interaction-stats"
    );
    assert_eq!(
        Command::RefreshInteractionStats
            .identity()
            .render(NameDisplay::Qualified),
        "core/interaction-stats-refresh-or-recenter"
    );
    assert!(
        Command::RefreshInteractionStats.available(&CommandContext::for_mode(
            &crate::mode::INTERACTION_STATS_MODE
        ))
    );
    assert!(!Command::RefreshInteractionStats.available(&CommandContext::for_mode(&ORG_MODE)));
    for mode in [
        &ORG_MODE,
        &RUST_MODE,
        &LOG_MODE,
        &crate::mode::INTERACTION_STATS_MODE,
    ] {
        assert!(Command::InteractionStats.available(&CommandContext::for_mode(mode)));
    }
}

/// The statistics buttons name these commands as data; the names must
/// resolve, and the mode's keys and `M-x` reach the same commands.
#[test]
fn memory_sampling_commands_are_named_bound_and_match_their_buttons() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&crate::mode::INTERACTION_STATS_MODE, &[]);
    for (command, name, key) in [
        (
            Command::StartMemorySampling,
            super::super::interaction_statistics::START_MEMORY_SAMPLING,
            'm',
        ),
        (
            Command::StopMemorySampling,
            super::super::interaction_statistics::STOP_MEMORY_SAMPLING,
            'M',
        ),
    ] {
        assert_eq!(command.identity().render(NameDisplay::Qualified), name);
        assert!(command.available(&CommandContext::for_mode(
            &crate::mode::INTERACTION_STATS_MODE
        )));
        assert!(!command.doc().is_empty());
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE)),
            Resolution::Command(command)
        );
    }
}

#[test]
fn interaction_dump_is_an_explicit_global_named_command() {
    let command = Command::DumpInteractionStats;
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    assert!(map.where_is(Scope::Global, command).is_empty());
    for mode in [
        &ORG_MODE,
        &RUST_MODE,
        &LOG_MODE,
        &crate::mode::INTERACTION_STATS_MODE,
    ] {
        assert!(command.available(&CommandContext::for_mode(mode)));
    }
}

#[test]
fn document_link_pointer_command_obeys_scope_and_binding_removal() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&crate::document::mode::ORG_MODE, &[]);
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(
        map.mouse_command(PointerArea::DocumentLink, click),
        Some(Command::MouseFollowLink)
    );
    assert_eq!(
        map.mouse_command(
            PointerArea::DocumentLink,
            MouseEvent {
                modifiers: KeyModifiers::ALT,
                ..click
            }
        ),
        Some(Command::EditInEditor)
    );
    for (modifiers, command) in [
        (KeyModifiers::SHIFT, Command::MouseExtendRegion),
        (
            KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT,
            Command::EditInEditor,
        ),
        (KeyModifiers::META, Command::EditInEditor),
        (
            KeyModifiers::SUPER | KeyModifiers::HYPER,
            Command::MouseFollowLink,
        ),
    ] {
        assert_eq!(
            map.mouse_command(PointerArea::DocumentLink, MouseEvent { modifiers, ..click }),
            Some(command)
        );
    }
    assert_eq!(
        map.mouse_command(
            PointerArea::DocumentLink,
            MouseEvent {
                modifiers: KeyModifiers::CONTROL,
                ..click
            }
        ),
        Some(Command::OpenLinkOtherWindow)
    );
    map.bind_kbd_in(
        Scope::Major(crate::document::mode::ORG_MODE.name),
        "<document-link> <down-mouse-1>",
        Command::Help,
    )
    .unwrap();
    assert_eq!(
        map.mouse_command(PointerArea::DocumentLink, click),
        Some(Command::Help)
    );
    let root = std::sync::Arc::get_mut(&mut map.bindings)
        .unwrap()
        .maps
        .get_mut(&Scope::Global)
        .unwrap();
    root.children
        .remove(&parse_chord("<document-link>").unwrap());
    map.set_modes(&crate::document::mode::MARKDOWN_MODE, &[]);
    assert_eq!(map.mouse_command(PointerArea::DocumentLink, click), None);
    map.set_modes(&crate::document::mode::ORG_MODE, &[Mode::Minibuffer]);
    assert_eq!(map.mouse_command(PointerArea::DocumentLink, click), None);
}

#[test]
fn anchor_pointer_binding_and_named_eligibility_share_the_command() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(
        map.mouse_command(PointerArea::DocumentAnchor, click),
        Some(Command::OrgAnchorBacklinks)
    );
    assert_eq!(
        map.mouse_command(
            PointerArea::DocumentAnchor,
            MouseEvent {
                modifiers: KeyModifiers::CONTROL,
                ..click
            }
        ),
        Some(Command::OpenLinkOtherWindow)
    );
    let context = CommandContext::for_mode(&ORG_MODE);
    assert!(!Command::OrgAnchorBacklinks.available(&context));
    assert!(Command::OrgAnchorBacklinks.available(&CommandContext {
        anchor_supported: true,
        ..context
    }));
    map.bind_kbd_in(
        Scope::Major(ORG_MODE.name),
        "<document-anchor> <down-mouse-1>",
        Command::Help,
    )
    .unwrap();
    assert_eq!(
        map.mouse_command(PointerArea::DocumentAnchor, click),
        Some(Command::Help)
    );
    let chord = parse_chord("<document-anchor>").unwrap();
    assert_eq!(parse_chord(&chord.label()).unwrap(), chord);
}

#[test]
fn a_press_on_the_vertical_line_runs_the_divider_drag() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let press = |button, modifiers| MouseEvent {
        kind: MouseEventKind::Down(button),
        column: 0,
        row: 0,
        modifiers,
    };
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[Mode::Tree]);
    assert_eq!(
        map.where_is(Scope::Global, Command::MouseDragVerticalLine),
        ["<vertical-line> <down-mouse-1>"]
    );
    assert_eq!(
        kbd("<vertical-line> <down-mouse-1>").unwrap()[1].label(),
        "<down-mouse-1>"
    );
    // A pending prefix ends with the press.
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        Resolution::Prefix
    );
    assert_eq!(
        map.mouse_command(
            PointerArea::VerticalLine,
            press(MouseButton::Left, KeyModifiers::NONE)
        ),
        Some(Command::MouseDragVerticalLine)
    );
    assert!(map.which_key_choices().is_none());
    for (button, modifiers) in [
        (MouseButton::Right, KeyModifiers::NONE),
        (MouseButton::Left, KeyModifiers::CONTROL),
    ] {
        assert_eq!(
            map.mouse_command(PointerArea::VerticalLine, press(button, modifiers)),
            None
        );
    }
    let release = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        ..press(MouseButton::Left, KeyModifiers::NONE)
    };
    assert_eq!(map.mouse_command(PointerArea::VerticalLine, release), None);
    // A minibuffer's map shadows the global one.
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer]);
    assert_eq!(
        map.mouse_command(
            PointerArea::VerticalLine,
            press(MouseButton::Left, KeyModifiers::NONE)
        ),
        None
    );
}

#[test]
fn windows_share_bindings_but_not_prefixes() {
    use crate::tui::window::WindowId;
    let (left, right) = (WindowId::at(0), WindowId::at(1));
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    map.set_modes(&crate::document::mode::ORG_MODE, &[Mode::Tree]);
    assert_eq!(map.feed(x), Resolution::Prefix);
    map.select_window(left, right);
    assert!(
        map.which_key_choices().is_none(),
        "the entered window starts fresh"
    );
    assert!(map.state.active.is_empty());
    map.set_modes(&crate::document::mode::ORG_MODE, &[]);
    assert_eq!(map.feed(x), Resolution::Prefix);
    map.select_window(right, left);
    assert!(
        map.which_key_choices().is_none(),
        "returning never revives a prefix"
    );
    assert_eq!(map.state.active.first(), Some(&Scope::Minor(Mode::Tree)));
    map.select_window(left, right);
    assert_eq!(
        map.state.active.first(),
        Some(&Scope::Major(crate::document::mode::ORG_MODE.name))
    );
    map.forget_window(left);
    assert!(map.parked.is_empty());
}

#[test]
fn shifted_csi_u_text_keeps_printed_characters() {
    for (base, printed) in [('-', '_'), ('a', 'A'), ('1', '!'), ('=', '+')] {
        assert_eq!(
            typed_char(KeyEvent::new(KeyCode::Char(base), KeyModifiers::SHIFT)),
            Some(printed)
        );
    }
    assert_eq!(
        typed_char(KeyEvent::new(KeyCode::Char('_'), KeyModifiers::NONE)),
        Some('_')
    );
    assert_eq!(
        typed_char(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::CONTROL)),
        None
    );
}

#[test]
fn directory_row_presses_resolve_through_the_mode_map() {
    let press = |button, modifiers| MouseEvent {
        kind: MouseEventKind::Down(button),
        column: 4,
        row: 5,
        modifiers,
    };
    for minors in [&[][..], &[Mode::Minibuffer, Mode::EntrySearch][..]] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(&crate::mode::DIRECTORY_MODE, minors);
        assert_eq!(
            map.mouse_command(
                PointerArea::DirectoryRow,
                press(MouseButton::Left, KeyModifiers::NONE)
            ),
            Some(Command::EntrySelectOrAcceptRow),
        );
        for (button, modifiers) in [
            (MouseButton::Right, KeyModifiers::NONE),
            (MouseButton::Middle, KeyModifiers::NONE),
            (MouseButton::Left, KeyModifiers::CONTROL),
        ] {
            assert_eq!(
                map.mouse_command(PointerArea::DirectoryRow, press(button, modifiers)),
                None
            );
        }
    }
    let mut normal = Keymap::document_defaults(crate::test_fixtures::catalog());
    normal.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        normal.mouse_command(
            PointerArea::DirectoryRow,
            press(MouseButton::Left, KeyModifiers::NONE)
        ),
        None
    );
    assert_eq!(
        kbd("<directory-row> <down-mouse-1>").unwrap()[0].label(),
        "<directory-row>"
    );
}

#[test]
fn preview_pointer_bindings_are_scoped_and_rebindable() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for (kind, command) in [
        (MouseEventKind::Moved, Command::PreviewHover),
        (MouseEventKind::ScrollUp, Command::PreviewScrollUp),
        (MouseEventKind::ScrollDown, Command::PreviewScrollDown),
        (
            MouseEventKind::Down(MouseButton::Left),
            Command::PreviewOpenPoint,
        ),
    ] {
        let event = MouseEvent {
            kind,
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            map.mouse_command_for(&ORG_MODE, &[], PointerArea::PreviewContent, event),
            None
        );
        assert_eq!(
            map.mouse_command_for(
                &ORG_MODE,
                &[Mode::Minibuffer],
                PointerArea::PreviewContent,
                event
            ),
            Some(command)
        );
    }
    let binding = "<picker-preview> <down-mouse-1>";
    assert_eq!(kbd(binding).unwrap()[0].label(), "<picker-preview>");
    map.bind_kbd_in(Scope::Minor(Mode::Minibuffer), binding, Command::InputStart)
        .unwrap();
    assert_eq!(
        map.mouse_command_for(
            &ORG_MODE,
            &[Mode::Minibuffer],
            PointerArea::PreviewContent,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 3,
                row: 4,
                modifiers: KeyModifiers::NONE
            }
        ),
        Some(Command::InputStart)
    );
}

#[test]
fn x_d_opens_the_named_directory_mode_command() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        Resolution::Prefix
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE)),
        Resolution::Command(Command::SetMajorMode(&crate::mode::DIRECTORY_MODE))
    );
}

#[test]
fn directory_search_types_global_letters_but_preserves_window_prefixes() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    for character in ['q', 'x', 'g', '?', '/', '界'] {
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE)),
            Resolution::Command(Command::InputSelfInsert),
            "{character} belongs to the search query"
        );
    }
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT)),
        Resolution::Command(Command::Execute)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL)),
        Resolution::Command(Command::Help)
    );
    for (suffix, command) in [
        ('2', Command::SplitWindowBelow),
        ('3', Command::SplitWindowRight),
        ('o', Command::OtherWindow),
        ('0', Command::DeleteWindow),
        ('1', Command::DeleteOtherWindows),
        ('b', Command::OpenMarkedBuffer),
    ] {
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Resolution::Prefix
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char(suffix), KeyModifiers::NONE)),
            Resolution::Command(command)
        );
    }
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        Resolution::Prefix
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
        Resolution::Undefined,
        "undefined prefixes must not insert their suffix"
    );
    map.set_modes(&crate::mode::DIRECTORY_MODE, &[]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE)),
        Resolution::Command(Command::Help)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
        Resolution::Command(Command::EntryNextMatch)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
        Resolution::Unbound,
        "directory mode does not inherit Org folding keys"
    );
}

#[test]
fn directory_search_resolves_terminal_paste_through_self_insert() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    assert_eq!(
        map.feed_paste(),
        Resolution::Command(Command::InputSelfInsert)
    );

    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL,)),
        Resolution::Prefix
    );
    assert_eq!(map.feed_paste(), Resolution::Undefined);

    map.set_modes(&crate::document::mode::ORG_MODE, &[]);
    assert_eq!(map.feed_paste(), Resolution::Unbound);

    map.bind_kbd_in(Scope::Override, "<paste>", Command::Quit)
        .unwrap();
    assert_eq!(map.feed_paste(), Resolution::Command(Command::Quit));
    let mut rebound = Keymap::document_defaults(crate::test_fixtures::catalog());
    rebound.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    rebound
        .bind_kbd_in(
            Scope::Minor(Mode::EntrySearch),
            "<paste>",
            Command::EntryRefresh,
        )
        .unwrap();
    assert_eq!(
        rebound.feed_paste(),
        Resolution::Command(Command::EntryRefresh)
    );
}

#[test]
fn find_file_and_native_isearch_resolve_terminal_paste_through_self_insert() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::document::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::FindFile],
    );
    assert_eq!(
        map.feed_paste(),
        Resolution::Command(Command::InputSelfInsert)
    );
    map.set_modes(
        &crate::document::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::BufferSearch],
    );
    assert_eq!(
        map.feed_paste(),
        Resolution::Command(Command::InputSelfInsert)
    );
    map.set_modes(
        &crate::document::mode::ORG_MODE,
        &[Mode::Minibuffer, Mode::Isearch],
    );
    assert_eq!(
        map.feed_paste(),
        Resolution::Command(Command::InputSelfInsert)
    );
}

#[test]
fn directory_wheel_resolves_named_row_commands_and_keeps_modifiers() {
    for minors in [&[][..], &[Mode::Minibuffer, Mode::EntrySearch][..]] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(&crate::mode::DIRECTORY_MODE, minors);
        for (kind, command, label) in [
            (
                MouseEventKind::ScrollUp,
                Command::MenuPrevious,
                "<wheel-up>",
            ),
            (
                MouseEventKind::ScrollDown,
                Command::MenuNext,
                "<wheel-down>",
            ),
        ] {
            let event = MouseEvent {
                kind,
                column: 4,
                row: 5,
                modifiers: KeyModifiers::NONE,
            };
            assert_eq!(
                map.mouse_command(PointerArea::DirectoryRow, event),
                Some(command)
            );
            assert_eq!(kbd(label).unwrap()[0].label(), label);
            assert_eq!(
                map.mouse_command(
                    PointerArea::DirectoryRow,
                    MouseEvent {
                        modifiers: KeyModifiers::CONTROL,
                        ..event
                    }
                ),
                None
            );
        }
    }
    let mut normal = Keymap::document_defaults(crate::test_fixtures::catalog());
    normal.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        normal.mouse_command(
            PointerArea::DirectoryRow,
            MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 4,
                row: 5,
                modifiers: KeyModifiers::NONE,
            }
        ),
        None
    );
}

#[test]
fn another_windows_wheel_map_does_not_replace_active_maps_or_allocate() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        Resolution::Prefix
    );
    let event = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 4,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(
                map.mouse_command_for(
                    &crate::mode::DIRECTORY_MODE,
                    &[Mode::Minibuffer, Mode::EntrySearch],
                    PointerArea::DirectoryRow,
                    event
                ),
                Some(Command::MenuNext)
            );
        }
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)),
        Resolution::Command(crate::tui::keymap::Command::SetMajorMode(
            &crate::mode::DIRECTORY_MODE
        ))
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
        Resolution::Command(Command::IsearchForward)
    );
}

#[test]
fn directory_cancel_returns_without_a_second_search_state() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for minor in [&[][..], &[Mode::Minibuffer, Mode::EntrySearch][..]] {
        map.set_modes(&crate::mode::DIRECTORY_MODE, minor);
        for key in [
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
        ] {
            assert_eq!(map.feed(key), Resolution::Command(Command::BuryBuffer));
        }
        for character in ['s', 'r'] {
            assert_eq!(
                map.feed(KeyEvent::new(
                    KeyCode::Char(character),
                    KeyModifiers::CONTROL
                )),
                Resolution::Command(if character == 's' {
                    Command::EntryNextMatch
                } else {
                    Command::EntryPreviousMatch
                })
            );
        }
    }
}

#[test]
fn bindings_can_replace_defaults_and_resolve_prefixes() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)),
        Resolution::Prefix
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE)),
        Resolution::Command(Command::End)
    );
    map.bind(&[plain('g'), plain('e')], Command::Start);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE)),
        Resolution::Prefix
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE)),
        Resolution::Command(Command::Start)
    );
}

#[test]
fn undefined_sequence_does_not_fire_its_second_key() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        Resolution::Prefix
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE)),
        Resolution::Undefined
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Resolution::Command(Command::KillBuffer)
    );
}

#[test]
fn emacs_key_notation_covers_modifiers_and_named_keys() {
    assert_eq!(kbd("C-x M-<left> S-RET s-H-a").unwrap().len(), 4);
    assert_eq!(
        kbd("C-M-f").unwrap()[0].modifiers,
        KeyModifiers::CONTROL | KeyModifiers::ALT
    );
    assert_eq!(kbd("g s").unwrap(), vec![plain('g'), plain('s')]);
    assert!(kbd("C-").is_err());
}

#[test]
fn brackets_step_buffers_and_j_k_keep_item_moves() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for major in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE] {
        map.set_modes(major, &[]);
        for (ch, command) in [('[', Command::PreviousBuffer), (']', Command::NextBuffer)] {
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
                Resolution::Command(command),
                "{ch} in {major:?}"
            );
        }
    }
    for major in [&ORG_MODE, &MARKDOWN_MODE] {
        let scope = Scope::Major(major.name);
        assert_eq!(map.where_is(scope, Command::NextItem), vec!["k"]);
        assert_eq!(map.where_is(scope, Command::PreviousItem), vec!["j"]);
    }
}

#[test]
fn major_and_minor_maps_override_global_bindings() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.bind_kbd_in(Scope::Major(RUST_MODE.name), "q", Command::Start)
        .unwrap();
    map.bind_kbd_in(Scope::Minor(Mode::Tree), "q", Command::End)
        .unwrap();
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Resolution::Command(Command::KillBuffer)
    );
    map.set_modes(&RUST_MODE, &[]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Resolution::Command(Command::Start)
    );
    map.set_modes(&RUST_MODE, &[Mode::Tree]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Resolution::Command(Command::End)
    );
    map.set_modes(&RUST_MODE, &[Mode::Minibuffer, Mode::Isearch]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Resolution::Command(Command::InputSelfInsert)
    );
}

#[test]
fn inner_minor_map_overrides_outer_and_text_input_hides_global_keys() {
    static INNER: MinorMode = MinorMode {
        name: Name::new(Namespace::new(&["test"]), "inner-mode"),
        ..MinorMode::BASE
    };
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.bind_kbd_in(Scope::Minor(Mode::Record(&INNER)), "q", Command::Start)
        .unwrap();
    map.set_modes(&ORG_MODE, &[Mode::Tree, Mode::Record(&INNER)]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Resolution::Command(Command::Start)
    );
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Resolution::Unbound
    );
}

/// `x q` and `M--` run `core/exit`; `C-M-g` runs `core/exit-quietly`.
#[test]
fn exit_keys_name_exit_and_exit_quietly() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        Command::Quit.identity().render(NameDisplay::Qualified),
        "core/exit"
    );
    assert_eq!(
        Command::QuitQuietly
            .identity()
            .render(NameDisplay::Qualified),
        "core/exit-quietly"
    );
    assert_eq!(
        map.feed(KeyEvent::new(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL | KeyModifiers::ALT
        )),
        Resolution::Command(Command::QuitQuietly)
    );
    assert_eq!(
        map.where_is(Scope::Global, Command::Quit),
        vec!["x q".to_owned()]
    );
    assert_eq!(
        map.where_is(Scope::Override, Command::QuitQuietly),
        vec!["C-M-g".to_owned()]
    );
}

/// `Q` and `M-q` run `core/session-exit-cd` in every buffer, and `M-q` in
/// the directory listing, where `Q` types into the query.
#[test]
fn session_exit_cd_keys_in_buffers_and_the_listing() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let meta_q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT);
    let shift_q = KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT);
    for mode in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE, &LOG_MODE] {
        map.set_modes(mode, &[]);
        assert_eq!(
            map.feed(meta_q),
            Resolution::Command(Command::SessionExitCd),
            "{:?}",
            mode.name
        );
        assert_eq!(
            map.feed(shift_q),
            Resolution::Command(Command::SessionExitCd),
            "{:?}",
            mode.name
        );
    }
    map.set_modes(&ORG_MODE, &[Mode::EntrySearch]);
    assert_eq!(
        map.feed(meta_q),
        Resolution::Command(Command::SessionExitCd)
    );
}

#[test]
fn override_scope_wins_over_text_input_and_pending_prefixes() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.bind_kbd_in(Scope::Minor(Mode::Minibuffer), "M--", Command::Start)
        .unwrap();
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Isearch]);
    let meta_minus = KeyEvent::new(KeyCode::Char('-'), KeyModifiers::ALT);
    assert_eq!(map.feed(meta_minus), Resolution::Command(Command::Quit));
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        Resolution::Prefix
    );
    assert_eq!(map.feed(meta_minus), Resolution::Command(Command::Quit));
    assert!(map.which_key_choices().is_none());
    assert_eq!(
        map.where_is(Scope::Override, Command::Quit),
        vec!["M--".to_owned()]
    );
}

#[test]
fn find_file_toggle_root_wins_over_the_global_xref_key() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let key = KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT);
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(map.feed(key), Resolution::Command(Command::FindDefinition));
    let references = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::ALT);
    assert_eq!(
        map.feed(references),
        Resolution::Command(Command::FindReferences)
    );
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile]);
    assert_eq!(
        map.feed(key),
        Resolution::Command(Command::FindFileToggleRoot)
    );
}

#[test]
fn directory_toggle_root_is_mode_only_named_and_shadows_global_xref() {
    let key = KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT);
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    assert_eq!(map.feed(key), Resolution::Command(Command::EntryToggleRoot));
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        Resolution::Prefix
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)),
        Resolution::Command(Command::EntryToggleRoot)
    );
    assert_eq!(
        Command::EntryToggleRoot.identity().mode,
        Some(Mode::EntrySearch)
    );
}

#[test]
fn default_file_navigation_and_modeline_use_the_named_directory_command() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 4,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    for mode in [
        &crate::document::mode::ORG_MODE,
        &crate::document::mode::MARKDOWN_MODE,
        &pere_lang::modes::RUST_MODE,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
    ] {
        map.set_modes(mode, &[]);
        for binding in ["x f", "C-x C-f"] {
            map.cancel();
            let chords = kbd(binding).unwrap();
            assert_eq!(map.feed_chord(chords[0]), Resolution::Prefix);
            assert_eq!(
                map.feed_chord(chords[1]),
                Resolution::Command(crate::tui::keymap::Command::SetMajorMode(
                    &crate::mode::DIRECTORY_MODE
                ))
            );
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            assert_eq!(
                map.mouse_command_for(mode, &[], PointerArea::ModelineFilename, click),
                Some(Command::ModelineOpenPath)
            );
        });
        assert_eq!(allocations, 0);
    }
    map.bind_kbd_in(
        Scope::Global,
        "<modeline-filename> <down-mouse-1>",
        Command::FileInfo,
    )
    .unwrap();
    assert_eq!(
        map.mouse_command_for(&ORG_MODE, &[], PointerArea::ModelineFilename, click),
        Some(Command::FileInfo)
    );
}

#[test]
fn every_minor_mode_has_a_kebab_case_mode_name() {
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in map.minor_modes() {
        let name = mode.name();
        assert_eq!(name.namespace, Namespace::CORE);
        assert!(name.local.ends_with("-mode"), "{name:?}");
        assert!(
            name.local
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-'),
            "{name:?}"
        );
        assert_eq!(format!("{}-mode", mode.stem()), name.local);
    }
    assert_eq!(
        Mode::FindFile.name().render(NameDisplay::Qualified),
        "core/find-file-mode"
    );
}

#[test]
fn zoxide_open_listing_is_bound_only_in_its_menu() {
    let context = CommandContext::for_mode(&ORG_MODE);
    assert!(!Command::ZoxideOpenListing.available(&context));
    assert_eq!(
        Command::ZoxideOpenListing
            .identity()
            .render(NameDisplay::Qualified),
        "core/zoxide-open-listing"
    );
    assert!(!Command::ZoxideOpenListing.doc().is_empty());
    let meta_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Zoxide]);
    assert_eq!(
        map.feed(meta_enter),
        Resolution::Command(Command::ZoxideOpenListing)
    );
    map.set_modes(&ORG_MODE, &[]);
    assert_ne!(
        map.feed(meta_enter),
        Resolution::Command(Command::ZoxideOpenListing)
    );
}

#[test]
fn zoxide_projects_command_is_scoped_to_its_menu() {
    let context = CommandContext::for_mode(&ORG_MODE);
    assert!(!Command::ZoxideProjects.available(&context));
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Zoxide]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT)),
        Resolution::Command(Command::ZoxideProjects)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
        Resolution::Command(Command::EntryParent)
    );
}

/// A command exclusive to one minor map is named after that mode. A
/// command named after a mode may also be bound elsewhere, but that mode
/// must bind it. Who registers it is the registry's (see its tests).
#[test]
fn commands_bound_only_in_one_minor_mode_are_named_after_it() {
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let mut elsewhere = Vec::new();
    let mut scopes = vec![Scope::Override, Scope::Global];
    scopes.extend(
        crate::mode::builtin_modes()
            .iter()
            .map(|mode| Scope::Major(mode.name)),
    );
    for scope in scopes {
        elsewhere.extend(map.bindings(scope).into_iter().map(|(_, command)| command));
    }
    for mode in map.minor_modes() {
        for (keys, command) in map.bindings(Scope::Minor(mode)) {
            let owners: Vec<_> = map
                .minor_modes()
                .into_iter()
                .filter(|other| {
                    map.typing_command(*other) == Some(command)
                        || map
                            .bindings(Scope::Minor(*other))
                            .iter()
                            .any(|(_, bound)| *bound == command)
                })
                .collect();
            // Generic buffer commands keep their global names when a minor
            // mode supplies their only default keys. Region mode owns the
            // activation of C-g/ESC, not the deactivate-mark operation.
            let id = command.identity();
            if command == Command::DeactivateMark {
                assert_eq!(mode, Mode::Region);
                assert_eq!(id.render(NameDisplay::Qualified), "core/deactivate-mark");
                assert!(registry::GLOBAL.contains(&command));
            }
            let only_here = owners == [mode]
                && !elsewhere.contains(&command)
                && !matches!(command, Command::ToggleFold | Command::DeactivateMark);
            if only_here {
                assert_eq!(id.mode, Some(mode), "{command:?}");
                assert!(
                    id.render(NameDisplay::DropCore)
                        .starts_with(&format!("{}-", mode.stem())),
                    "{command:?}"
                );
            } else if let Some(owner) = id.mode {
                assert!(
                    map.bindings(Scope::Minor(owner))
                        .iter()
                        .any(|(_, bound)| *bound == command)
                        // Shared payload commands can be declared as map
                        // fallback without inventing a key in their owner.
                        || map.minor_modes().iter().any(|mode|
                            map.typing_command(*mode) == Some(command)),
                    "{keys}: {command:?}"
                );
            }
        }
    }
    assert_eq!(
        Command::FindFileToggleRoot
            .identity()
            .render(NameDisplay::Qualified),
        "core/find-file-toggle-root"
    );
    assert_eq!(
        Command::FindFileParentDirectory
            .identity()
            .render(NameDisplay::Qualified),
        "core/find-file-parent-directory"
    );
}

/// Every command has a name and no two share one; every command the
/// default keymap binds, in any scope, is on the list of all commands.
#[test]
fn every_bound_command_has_a_unique_name() {
    let names: Vec<(String, Command)> = Command::all()
        .map(|command| (command.identity().render(NameDisplay::Qualified), command))
        .collect();
    for (name, command) in &names {
        assert!(!name.is_empty(), "{command:?}");
        assert_eq!(
            names.iter().filter(|(other, _)| other == name).count(),
            1,
            "{name} names two commands"
        );
    }
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let mut scopes = vec![Scope::Override, Scope::Global];
    scopes.extend(
        crate::mode::builtin_modes()
            .iter()
            .map(|mode| Scope::Major(mode.name)),
    );
    scopes.extend(map.minor_modes().into_iter().map(Scope::Minor));
    let mut bound = 0;
    for scope in scopes {
        // Every map is keyed by a qualified name too.
        if let Scope::Major(mode) = scope {
            assert!(mode.render(NameDisplay::Qualified).starts_with("core/"));
        }
        for (keys, command) in map.bindings(scope) {
            bound += 1;
            // A package's command is in the session's registry instead.
            assert!(
                Command::all().any(|listed| listed.is_same_command(command))
                    || map
                        .registry()
                        .lookup(&command.identity().render(NameDisplay::Qualified))
                        == Some(command),
                "{keys} runs {command:?}, which the list of all commands lacks"
            );
        }
    }
    assert!(bound > 0);
}

const EXT_SUB: Namespace = Namespace::new(&["ext", "sub"]);
const CORE_TEST: Namespace = Namespace::new(&["core", "test"]);

#[test]
fn a_namespace_is_a_path_and_display_drops_only_the_leading_core() {
    let name = |namespace, mode, short| CommandName {
        namespace,
        mode,
        short,
    };
    let core = name(Namespace::CORE, None, "next-line");
    assert_eq!(core.render(NameDisplay::Qualified), "core/next-line");
    assert_eq!(core.render(NameDisplay::DropCore), "next-line");
    let in_mode = name(Namespace::CORE, Some(Mode::FindFile), "toggle-root");
    assert_eq!(
        in_mode.render(NameDisplay::Qualified),
        "core/find-file-toggle-root"
    );
    assert_eq!(
        in_mode.render(NameDisplay::DropCore),
        "find-file-toggle-root"
    );
    // A nested namespace under core keeps its other segments.
    let nested = name(CORE_TEST, Some(Mode::Tree), "leave");
    assert_eq!(
        nested.render(NameDisplay::Qualified),
        "core/test/tree-leave"
    );
    assert_eq!(nested.render(NameDisplay::DropCore), "test/tree-leave");
    // An extension keeps its root in both displays, and a segment
    // named core below the root is not the built-in prefix.
    for namespace in [
        Namespace::new(&["ext"]),
        EXT_SUB,
        Namespace::new(&["ext", "core"]),
    ] {
        let shown = name(namespace, None, "next-line");
        assert_eq!(
            shown.render(NameDisplay::DropCore),
            shown.render(NameDisplay::Qualified)
        );
    }
    assert_eq!(
        name(EXT_SUB, Some(Mode::Xref), "find").render(NameDisplay::DropCore),
        "ext/sub/xref-find"
    );
    // A mode's name renders through the same function.
    assert_eq!(
        Name::new(EXT_SUB, "odd-mode").render(NameDisplay::Qualified),
        "ext/sub/odd-mode"
    );
    assert_eq!(
        Name::core("org-mode").render(NameDisplay::DropCore),
        "org-mode"
    );
}

#[test]
fn a_qualified_name_splits_at_its_last_slash() {
    assert_eq!(
        split_qualified("core/find-file-toggle-root"),
        Some((vec!["core"], "find-file-toggle-root"))
    );
    assert_eq!(
        split_qualified("ext/sub/xref-find"),
        Some((vec!["ext", "sub"], "xref-find"))
    );
    for bad in ["next-line", "core/", "/next-line", "core//x", ""] {
        assert_eq!(split_qualified(bad), None, "{bad}");
    }
    // Parsing agrees with rendering for every command.
    for command in Command::all() {
        let text = command.identity().render(NameDisplay::Qualified);
        let (path, local) = split_qualified(&text).unwrap();
        assert_eq!(path, ["core"], "{text}");
        assert!(!local.contains('/'), "{text}");
    }
}

#[test]
fn find_file_map_overrides_shared_minibuffer_bindings() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)),
        Resolution::Command(Command::FindFileParentDirectory)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT)),
        Resolution::Command(Command::InputBackwardWord)
    );
    map.bind_kbd_in(
        Scope::Minor(Mode::FindFile),
        "M-b",
        Command::FindFileAnchorDirectory,
    )
    .unwrap();
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT)),
        Resolution::Command(Command::FindFileAnchorDirectory)
    );
}

/// `M-o` and `M-1` to `M-4` run the one child-directory command with
/// their count.
#[test]
fn find_file_digit_keys_count_child_directory_levels() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile]);
    for (key, levels) in [('o', 1), ('1', 1), ('2', 2), ('3', 3), ('4', 4)] {
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT)),
            Resolution::Command(Command::FindFileChildDirectory(levels)),
            "M-{key}"
        );
    }
    assert!(Command::FindFileChildDirectory(1).is_same_command(Command::FindFileChildDirectory(4)));
}

#[test]
fn each_search_menu_inherits_the_same_editing_map_and_forward_delete() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in [
        Mode::EntrySearch,
        Mode::Isearch,
        Mode::HeadingSearch,
        Mode::TreeSearch,
        Mode::MarkSearch,
        Mode::FindFile,
        Mode::BufferSearch,
        Mode::CommandPalette,
        Mode::Xref,
        Mode::ChoiceList,
    ] {
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::InputStart)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::InputEnd)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
            Resolution::Command(Command::SelectionStart)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)),
            Resolution::Command(Command::SelectionEnd)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT)),
            Resolution::Command(Command::InputDeleteWord)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::InputDeleteForward)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Resolution::Command(Command::MenuNext)
        );
    }
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
        Resolution::Unbound
    );
}

#[test]
fn file_picker_can_override_shared_result_endpoints() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
        Resolution::Command(Command::SelectionStart)
    );
    map.bind_kbd_in(
        Scope::Minor(Mode::FindFile),
        "<home>",
        Command::FindFileToggleRoot,
    )
    .unwrap();
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
        Resolution::Command(Command::FindFileToggleRoot)
    );
}

#[test]
fn control_arrows_share_minibuffer_word_motion_and_respect_map_precedence() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let left = KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL);
    let right = KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL);
    let plain_left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
    let plain_right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);

    for (major, minor) in [
        (&ORG_MODE, Mode::Isearch),
        (&RUST_MODE, Mode::Isearch),
        (&ORG_MODE, Mode::HeadingSearch),
        (&ORG_MODE, Mode::TreeSearch),
        (&ORG_MODE, Mode::MarkSearch),
        (&ORG_MODE, Mode::FindFile),
        (&ORG_MODE, Mode::BufferSearch),
        (&ORG_MODE, Mode::CommandPalette),
        (&ORG_MODE, Mode::Xref),
        (&ORG_MODE, Mode::ChoiceList),
    ] {
        map.set_modes(major, &[Mode::Minibuffer, minor]);
        assert_eq!(
            map.feed(left),
            Resolution::Command(Command::InputBackwardWord)
        );
        assert_eq!(
            map.feed(right),
            Resolution::Command(Command::InputForwardWord)
        );
        assert_eq!(
            map.feed(plain_left),
            Resolution::Command(Command::InputBackwardChar)
        );
        assert_eq!(
            map.feed(plain_right),
            Resolution::Command(Command::InputForwardChar)
        );
    }

    map.bind_kbd_in(
        Scope::Minor(Mode::FindFile),
        "C-<left>",
        Command::FindFileParentDirectory,
    )
    .unwrap();
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile]);
    assert_eq!(
        map.feed(left),
        Resolution::Command(Command::FindFileParentDirectory)
    );

    map.bind_kbd_in(Scope::Override, "C-<right>", Command::Start)
        .unwrap();
    assert_eq!(map.feed(right), Resolution::Command(Command::Start));
}

#[test]
fn horizontal_source_keys_preserve_minibuffer_precedence() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let keys = [
        (
            KeyCode::Left,
            KeyModifiers::NONE,
            Command::BackwardChar,
            Command::InputBackwardChar,
        ),
        (
            KeyCode::Right,
            KeyModifiers::NONE,
            Command::ForwardChar,
            Command::InputForwardChar,
        ),
        (
            KeyCode::Left,
            KeyModifiers::CONTROL,
            Command::BackwardWord,
            Command::InputBackwardWord,
        ),
        (
            KeyCode::Right,
            KeyModifiers::CONTROL,
            Command::ForwardWord,
            Command::InputForwardWord,
        ),
        (
            KeyCode::Char('a'),
            KeyModifiers::CONTROL,
            Command::BeginningOfLine,
            Command::InputStart,
        ),
        (
            KeyCode::Char('e'),
            KeyModifiers::CONTROL,
            Command::EndOfLine,
            Command::InputEnd,
        ),
    ];
    for major in [
        &ORG_MODE,
        &MARKDOWN_MODE,
        &RUST_MODE,
        &FUNDAMENTAL_MODE,
        &LOG_MODE,
    ] {
        map.set_modes(major, &[]);
        for (code, modifiers, command, _) in keys {
            assert_eq!(
                map.feed(KeyEvent::new(code, modifiers)),
                Resolution::Command(command)
            );
            assert!(command.changes_visibility());
        }
        for minor in [Mode::Isearch, Mode::FindFile, Mode::CommandPalette] {
            map.set_modes(major, &[Mode::Minibuffer, minor]);
            for (code, modifiers, _, command) in keys {
                assert_eq!(
                    map.feed(KeyEvent::new(code, modifiers)),
                    Resolution::Command(command)
                );
            }
        }
    }
}

#[test]
fn paging_keys_keep_named_commands_without_emacs_alias_defaults() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let aliases = [
        KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT),
    ];
    for major in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE, &FUNDAMENTAL_MODE] {
        for minors in [
            vec![],
            vec![Mode::Minibuffer, Mode::FindFile],
            vec![Mode::Minibuffer, Mode::CommandPalette],
            vec![Mode::Minibuffer, Mode::Isearch],
        ] {
            map.set_modes(major, &minors);
            for key in aliases {
                assert_eq!(map.feed(key), Resolution::Unbound);
            }
            for (code, command) in [
                (KeyCode::PageDown, Command::HalfPageDown),
                (KeyCode::PageUp, Command::HalfPageUp),
            ] {
                assert_eq!(
                    map.feed(KeyEvent::new(code, KeyModifiers::NONE)),
                    Resolution::Command(command)
                );
            }
        }
    }
}

#[test]
fn alt_arrows_fold_children_in_document_modes_only() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE] {
        map.set_modes(mode, &[]);
        // Kitty reports Alt as Meta when it is mapped that way.
        for modifiers in [KeyModifiers::ALT, KeyModifiers::META] {
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Right, modifiers)),
                Resolution::Command(Command::FoldChildren)
            );
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Left, modifiers)),
                Resolution::Command(Command::UnfoldChildren)
            );
        }
        // A plain arrow is a window key, never the children command.
        assert_ne!(
            map.feed(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
            Resolution::Command(Command::FoldChildren)
        );
    }
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Isearch]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT)),
        Resolution::Unbound
    );
}

#[test]
fn resize_defaults_resolve_through_the_global_map_and_can_be_rebound() {
    for (binding, command, name) in [
        ("C-x ^", Command::EnlargeWindow, "core/enlarge-window"),
        (
            "C-x {",
            Command::ShrinkWindowHorizontally,
            "core/shrink-window-horizontally",
        ),
        (
            "C-x }",
            Command::EnlargeWindowHorizontally,
            "core/enlarge-window-horizontally",
        ),
        (
            "C-x -",
            Command::ShrinkWindowIfLargerThanBuffer,
            "core/shrink-window-if-larger-than-buffer",
        ),
    ] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        assert_eq!(map.where_is(Scope::Global, command), [binding]);
        assert_eq!(command.identity().render(NameDisplay::Qualified), name);
        for (major, minors) in [
            (&ORG_MODE, &[][..]),
            (&MARKDOWN_MODE, &[][..]),
            (&RUST_MODE, &[][..]),
            (&LOG_MODE, &[][..]),
            (&crate::mode::DIRECTORY_MODE, &[Mode::EntrySearch][..]),
            (&ORG_MODE, &[Mode::Tree][..]),
        ] {
            map.set_modes(major, minors);
            let keys = kbd(binding).unwrap();
            assert_eq!(map.feed(keys[0].key_event()), Resolution::Prefix);
            assert_eq!(map.feed(keys[1].key_event()), Resolution::Command(command));
        }
        map.bind_kbd_in(Scope::Global, binding, Command::BalanceWindows)
            .unwrap();
        map.set_modes(&crate::mode::DIRECTORY_MODE, &[Mode::EntrySearch]);
        let keys = kbd(binding).unwrap();
        assert_eq!(map.feed(keys[0].key_event()), Resolution::Prefix);
        assert_eq!(
            map.feed(keys[1].key_event()),
            Resolution::Command(Command::BalanceWindows)
        );
    }
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    assert!(
        map.where_is(Scope::Global, Command::ShrinkWindow)
            .is_empty()
    );
    assert_eq!(
        Command::ShrinkWindow
            .identity()
            .render(NameDisplay::Qualified),
        "core/shrink-window"
    );
}

#[test]
fn resize_command_availability_requires_multiple_windows_and_window_input() {
    for command in [
        Command::EnlargeWindow,
        Command::ShrinkWindow,
        Command::ShrinkWindowHorizontally,
        Command::EnlargeWindowHorizontally,
        Command::ShrinkWindowIfLargerThanBuffer,
    ] {
        let mut context = CommandContext::for_mode(&ORG_MODE);
        assert!(!command.available(&context));
        context.multiple_windows = true;
        assert!(command.available(&context));
        context.window_input = false;
        assert!(!command.available(&context));
    }
}

#[test]
fn modeline_drag_uses_a_rebindable_global_pointer_binding() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(
        map.where_is(Scope::Global, Command::MouseDragModeLine),
        ["<mode-line> <down-mouse-1>"]
    );
    assert_eq!(parse_chord("<mode-line>").unwrap().label(), "<mode-line>");
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        map.mouse_command(PointerArea::ModeLine, press),
        Some(Command::MouseDragModeLine)
    );
    assert_eq!(
        map.mouse_command(
            PointerArea::ModeLine,
            MouseEvent {
                modifiers: KeyModifiers::CONTROL,
                ..press
            }
        ),
        None
    );
    map.bind_kbd_in(
        Scope::Global,
        "<mode-line> <down-mouse-1>",
        Command::MouseDragVerticalLine,
    )
    .unwrap();
    assert_eq!(
        map.mouse_command(PointerArea::ModeLine, press),
        Some(Command::MouseDragVerticalLine)
    );
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer]);
    assert_eq!(map.mouse_command(PointerArea::ModeLine, press), None);
    assert!(!Command::MouseDragModeLine.available(&CommandContext::for_mode(&ORG_MODE)));
}

#[test]
fn balance_windows_is_bound_on_both_window_prefixes() {
    for binding in ["x +", "C-x +"] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(&ORG_MODE, &[]);
        let keys = kbd(binding).unwrap();
        for key in &keys[..keys.len() - 1] {
            assert_eq!(map.feed(key.key_event()), Resolution::Prefix);
        }
        assert_eq!(
            map.feed(keys.last().unwrap().key_event()),
            Resolution::Command(Command::BalanceWindows),
            "{binding}"
        );
    }
    assert_eq!(
        Command::BalanceWindows
            .identity()
            .render(NameDisplay::Qualified),
        "core/balance-windows"
    );
}

#[test]
fn buffer_picker_aliases_share_one_command() {
    for binding in ["x b", "C-x b", "<f7> m"] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(&ORG_MODE, &[]);
        let keys = kbd(binding).unwrap();
        for key in &keys[..keys.len() - 1] {
            assert_eq!(map.feed(key.key_event()), Resolution::Prefix);
        }
        let last = keys.last().unwrap();
        assert_eq!(
            map.feed(last.key_event()),
            Resolution::Command(Command::OpenMarkedBuffer)
        );
    }
}

#[test]
fn tree_mode_owns_fold_keys_without_a_contents_mode_binding() {
    for (binding, command) in [
        ("M-<right>", Command::FoldChildren),
        ("M-<left>", Command::UnfoldChildren),
        ("f 0", Command::FoldLevel(0)),
        ("f 5", Command::FoldLevel(5)),
        ("f <right>", Command::FoldMoreLevels),
        ("f <down>", Command::FoldFewerLevels),
    ] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(&pere_syntax::prog::FUNDAMENTAL_MODE, &[Mode::Tree]);
        let keys = kbd(binding).unwrap();
        for key in &keys[..keys.len() - 1] {
            assert_eq!(map.feed(key.key_event()), Resolution::Prefix);
        }
        let key = keys.last().unwrap();
        assert_eq!(map.feed(key.key_event()), Resolution::Command(command));
    }
}

#[test]
fn tree_focus_owns_toggle_and_isearch_bindings() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for (binding, command) in [
        ("t", Command::AcceptTree),
        ("q", Command::HideTree),
        ("-", Command::HideTree),
        ("C-s", Command::IsearchForward),
        ("C-r", Command::IsearchReverse),
        ("/", Command::IsearchForward),
    ] {
        // A contents-mode customization cannot take the tree's keys.
        map.bind_kbd_in(Scope::Major(ORG_MODE.name), binding, Command::KillBuffer)
            .unwrap();
        map.set_modes(&ORG_MODE, &[Mode::Tree]);
        let chord = kbd(binding).unwrap()[0];
        assert_eq!(map.feed(chord.key_event()), Resolution::Command(command));
        map.set_modes(&ORG_MODE, &[]);
        assert_eq!(
            map.feed(chord.key_event()),
            Resolution::Command(Command::KillBuffer)
        );
    }
}

#[test]
fn outline_tree_control_click_is_a_named_tree_command() {
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 0,
        modifiers: KeyModifiers::CONTROL,
    };
    assert_eq!(
        map.mouse_command_for(&ORG_MODE, &[Mode::Tree], PointerArea::OutlineTree, click,),
        Some(Command::SelectAndHideTree)
    );
    assert_eq!(
        Command::SelectAndHideTree
            .identity()
            .render(NameDisplay::Qualified),
        "core/tree-select-and-hide"
    );
    for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT, KeyModifiers::ALT] {
        assert_eq!(
            map.mouse_command_for(
                &ORG_MODE,
                &[Mode::Tree],
                PointerArea::OutlineTree,
                MouseEvent { modifiers, ..click },
            ),
            None
        );
    }
    assert_eq!(
        map.mouse_command_for(&ORG_MODE, &[], PointerArea::OutlineTree, click),
        None
    );
}

#[test]
fn shifted_t_hides_from_contents_and_input_maps_keep_it_typed() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for minors in [&[][..], &[Mode::Tree][..]] {
        map.set_modes(&ORG_MODE, minors);
        for key in [
            KeyEvent::new(KeyCode::Char('T'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::SHIFT),
        ] {
            assert_eq!(map.feed(key), Resolution::Command(Command::HideTree));
        }
    }

    for mode in [
        Mode::EntrySearch,
        Mode::Isearch,
        Mode::HeadingSearch,
        Mode::TreeSearch,
        Mode::MarkSearch,
        Mode::FindFile,
        Mode::BufferSearch,
        Mode::CommandPalette,
        Mode::Xref,
        Mode::ChoiceList,
    ] {
        map.set_modes(&crate::mode::DIRECTORY_MODE, &[Mode::Minibuffer, mode]);
        for key in [
            KeyEvent::new(KeyCode::Char('T'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::SHIFT),
        ] {
            assert_eq!(
                map.feed(key),
                Resolution::Command(Command::InputSelfInsert),
                "{mode:?}"
            );
        }
    }
}

#[test]
fn escape_and_c_g_close_the_log_only() {
    for key in [
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
    ] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(&LOG_MODE, &[]);
        assert_eq!(map.feed(key), Resolution::Command(Command::KillBuffer));
        // The tree leaves on them, as it does in any other buffer.
        map.set_modes(&LOG_MODE, &[Mode::Tree]);
        assert_eq!(map.feed(key), Resolution::Command(Command::CancelTree));
        map.set_modes(&ORG_MODE, &[]);
        assert_ne!(map.feed(key), Resolution::Command(Command::KillBuffer));
    }
}

#[test]
fn m_ret_and_g_never_reach_the_window_handlers() {
    // Why run_core no longer has an Alt-Enter link branch and the
    // windows no longer handle a bare g: the keymap takes both first.
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let m_ret = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
    let g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE);
    for (major, minors) in [
        (&ORG_MODE, &[][..]),
        (&MARKDOWN_MODE, &[][..]),
        (&ORG_MODE, &[Mode::Tree][..]),
        (&RUST_MODE, &[][..]),
    ] {
        map.set_modes(major, minors);
        assert_eq!(map.feed(m_ret), Resolution::Command(Command::EditInEditor));
        assert_eq!(map.feed(g), Resolution::Prefix);
        map.cancel();
    }
}

#[test]
fn g_m_is_the_file_mark_picker_and_r_the_global_one() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let plain = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    for (major, minors) in [
        (&RUST_MODE, &[][..]),
        (&ORG_MODE, &[][..]),
        (&MARKDOWN_MODE, &[][..]),
        (&ORG_MODE, &[Mode::Tree][..]),
    ] {
        map.set_modes(major, minors);
        for (second, command) in [
            ('m', Command::ShowFileMarks),
            ('s', Command::Start),
            ('e', Command::End),
        ] {
            assert_eq!(map.feed(plain('g')), Resolution::Prefix);
            assert_eq!(map.feed(plain(second)), Resolution::Command(command));
        }
        if minors.is_empty() {
            assert_eq!(
                map.feed(plain('r')),
                Resolution::Command(Command::ShowMarks)
            );
        }
    }
}

#[test]
fn frame_rate_command_is_global_and_unbound() {
    let command = Command::SetFrameRate;
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    assert!(map.where_is(Scope::Global, command).is_empty());
    for mode in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE, &FUNDAMENTAL_MODE] {
        assert!(command.available(&CommandContext::for_mode(mode)));
    }
}

#[test]
fn link_preview_mode_is_bound_only_in_the_org_major_mode_map() {
    let command = Command::OrgLinkPreviewMode;
    assert_eq!(
        command.identity().render(NameDisplay::Qualified),
        "core/org-link-preview-mode"
    );
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    assert!(map.where_is(Scope::Global, command).is_empty());
    assert_eq!(
        map.where_is(Scope::Major(ORG_MODE.name), command),
        vec!["x p".to_owned()]
    );
    for mode in [&MARKDOWN_MODE, &RUST_MODE, &FUNDAMENTAL_MODE] {
        assert!(map.where_is(Scope::Major(mode.name), command).is_empty());
    }
    for mode in crate::mode::builtin_modes() {
        let mut context = CommandContext::for_mode(mode);
        assert!(!command.available(&context));
        context.link_preview_supported = true;
        assert!(command.available(&context), "{mode:?}");
        context.window_input = false;
        assert!(!command.available(&context));
        context.window_input = true;
        context.pick_invocation = true;
        assert!(!command.available(&context));
    }
}

#[test]
fn org_enter_is_named_and_leaves_tree_and_fold_bindings_available() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in [&ORG_MODE, &MARKDOWN_MODE] {
        map.set_modes(mode, &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Resolution::Command(Command::OrgEnter)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE)),
            Resolution::Command(Command::BackwardChar)
        );
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)),
            Resolution::Command(Command::ForwardChar)
        );
        map.set_modes(mode, &[Mode::Tree]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Resolution::Command(Command::AcceptTree)
        );
    }
    assert_eq!(
        Command::OrgEnter.identity().render(NameDisplay::Qualified),
        "core/org-enter"
    );
    assert!(!Command::OrgEnter.changes_visibility());
}

#[test]
fn other_window_link_is_one_named_command_in_document_and_source_modes() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE] {
        map.set_modes(mode, &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            Resolution::Command(Command::OpenLinkOtherWindow)
        );
    }
    assert_eq!(
        Command::OpenLinkOtherWindow
            .identity()
            .render(NameDisplay::Qualified),
        "core/open-link-other-window"
    );
}

#[test]
fn every_document_window_key_resolves_to_a_named_command() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let press = |code, modifiers| KeyEvent::new(code, modifiers);
    let none = KeyModifiers::NONE;
    let keys = [
        press(KeyCode::Enter, none),
        press(KeyCode::Left, none),
        press(KeyCode::Right, none),
        press(KeyCode::Up, none),
        press(KeyCode::Down, none),
        press(KeyCode::PageUp, none),
        press(KeyCode::PageDown, none),
        press(KeyCode::Char(' '), none),
        press(KeyCode::Char('s'), KeyModifiers::CONTROL),
        press(KeyCode::Char('r'), KeyModifiers::CONTROL),
        press(KeyCode::Char('l'), KeyModifiers::CONTROL),
    ]
    .into_iter()
    .chain(
        "kjlnhputbr/"
            .chars()
            .map(|ch| press(KeyCode::Char(ch), none)),
    );
    let drawers = press(KeyCode::Char('d'), none);
    for mode in [&ORG_MODE, &MARKDOWN_MODE] {
        map.set_modes(mode, &[]);
        // `d` is Org mode's own key; Markdown mode binds none.
        for key in keys.clone().chain((mode == &ORG_MODE).then_some(drawers)) {
            let Resolution::Command(_) = map.feed(key) else {
                panic!("{key:?} is not bound in {mode:?}");
            };
        }
    }
    assert_eq!(
        map.where_is(Scope::Major(FUNDAMENTAL_MODE.name), Command::NextSibling),
        ["l", "n"]
    );
    assert_eq!(
        map.where_is(Scope::Major(FUNDAMENTAL_MODE.name), Command::LineDown),
        ["k", "<down>"]
    );
}

/// `z` toggles narrowing and `w` widens in every buffer and both
/// trees, as commands the loop runs rather than keys a view reads.
#[test]
fn z_toggles_narrowing_in_every_buffer_and_tree() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let press = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    for mode in crate::mode::builtin_modes() {
        for minors in [&[][..], &[Mode::Tree][..]] {
            map.set_modes(mode, minors);
            assert_eq!(
                map.feed(press('z')),
                Resolution::Command(Command::NarrowToSubtreeToggle),
                "{mode:?} {minors:?}"
            );
            assert_eq!(
                map.feed(press('w')),
                Resolution::Command(Command::Widen),
                "{mode:?} {minors:?}"
            );
        }
    }
    assert_eq!(
        Command::NarrowToSubtreeToggle
            .identity()
            .render(NameDisplay::Qualified),
        "core/outline-narrow-to-subtree-toggle"
    );
}

/// `?` is a global key: it opens `*help*` from every buffer, whatever
/// its mode, and whatever Shift the terminal reports with it.
#[test]
fn question_mark_opens_help_from_every_buffer() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    assert_eq!(map.where_is(Scope::Global, Command::Help), ["?"]);
    for mode in crate::mode::builtin_modes() {
        assert!(
            map.where_is(Scope::Major(mode.name), Command::Help)
                .is_empty()
        );
        map.set_modes(mode, &[]);
        for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char('?'), modifiers)),
                Resolution::Command(Command::Help),
                "{mode:?}"
            );
        }
        // Shift and `/` from a terminal that reports the base key.
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::SHIFT)),
            Resolution::Command(Command::Help),
            "{mode:?}"
        );
    }

    // A search's text takes `?` as a character.
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Isearch]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE)),
        Resolution::Command(Command::InputSelfInsert)
    );
}

/// Every label a map lists is Emacs key notation that reads back as
/// the same key.
#[test]
fn menu_control_aliases_are_bindings_that_can_be_removed() {
    for mode in [
        Mode::CommandPalette,
        Mode::FindFile,
        Mode::BufferSearch,
        Mode::MarkSearch,
        Mode::ChoiceList,
        Mode::Xref,
    ] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode]);
        for modifiers in [
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::ALT,
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ] {
            for (code, command) in [
                (KeyCode::Esc, Command::MenuCancel),
                (KeyCode::Enter, Command::MenuAccept),
                (KeyCode::Backspace, Command::InputDeleteBackward),
            ] {
                assert_eq!(
                    map.feed(KeyEvent::new(code, modifiers)),
                    Resolution::Command(command),
                    "{mode:?} {code:?} {modifiers:?}"
                );
            }
        }
        let bindings = Arc::get_mut(&mut map.bindings).unwrap();
        for scope in [
            Scope::Minor(mode),
            Scope::Minor(Mode::Minibuffer),
            Scope::Global,
        ] {
            if let Some(root) = bindings.maps.get_mut(&scope) {
                for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Backspace] {
                    root.children
                        .remove(&KeyChord::from(KeyEvent::new(code, KeyModifiers::NONE)));
                }
            }
        }
        for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Backspace] {
            assert_eq!(
                map.feed(KeyEvent::new(code, KeyModifiers::NONE)),
                Resolution::Unbound,
                "{mode:?} {code:?}"
            );
        }
    }
}

#[test]
fn binding_labels_read_back_as_the_same_keys() {
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let mut scopes = vec![Scope::Override, Scope::Global];
    scopes.extend(
        crate::mode::builtin_modes()
            .iter()
            .map(|mode| Scope::Major(mode.name)),
    );
    scopes.extend(map.minor_modes().into_iter().map(Scope::Minor));
    for scope in scopes {
        for (keys, command) in map.bindings(scope) {
            let chords = kbd(&keys).unwrap_or_else(|error| panic!("{keys}: {error}"));
            let label: Vec<_> = chords.into_iter().map(KeyChord::label).collect();
            assert_eq!(label.join(" "), keys, "{command:?}");
        }
    }
    assert_eq!(kbd("SPC").unwrap()[0].label(), "SPC");
    assert_eq!(kbd("<prior>").unwrap()[0].label(), "<prior>");
    assert_eq!(kbd("<f7>").unwrap()[0].label(), "<f7>");
}

#[test]
fn f_is_a_prefix_for_fold_depth_in_outline_modes() {
    let feed = |map: &mut Keymap, code| map.feed(KeyEvent::new(code, KeyModifiers::NONE));
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE, &FUNDAMENTAL_MODE] {
        map.set_modes(mode, &[]);
        for digit in 0..=5u8 {
            assert_eq!(
                feed(&mut map, KeyCode::Char('f')),
                Resolution::Prefix,
                "{}: f {digit}",
                mode.label
            );
            assert_eq!(
                feed(&mut map, KeyCode::Char(char::from(b'0' + digit))),
                Resolution::Command(Command::FoldLevel(digit)),
                "{}: f {digit}",
                mode.label
            );
        }
    }
    map.set_modes(&ORG_MODE, &[]);
    for (code, command) in [
        (KeyCode::Right, Command::FoldMoreLevels),
        (KeyCode::Up, Command::FoldMoreLevels),
        (KeyCode::Left, Command::FoldFewerLevels),
        (KeyCode::Down, Command::FoldFewerLevels),
    ] {
        assert_eq!(feed(&mut map, KeyCode::Char('f')), Resolution::Prefix);
        assert_eq!(feed(&mut map, code), Resolution::Command(command));
    }
    // Digits stop at 5: the arrows cover deeper levels.
    for digit in ['6', '7', '8', '9'] {
        feed(&mut map, KeyCode::Char('f'));
        assert!(
            !matches!(feed(&mut map, KeyCode::Char(digit)), Resolution::Command(_)),
            "f {digit}"
        );
    }
    // The prefix exposes each bound continuation through the resolver.
    feed(&mut map, KeyCode::Char('f'));
    let choices = map.which_key_choices().unwrap();
    assert!(
        choices
            .entries
            .iter()
            .any(|choice| choice.key == "0" && choice.command == Some(Command::FoldLevel(0)))
    );
    assert!(
        choices.entries.iter().any(
            |choice| choice.key == "<right>" && choice.command == Some(Command::FoldMoreLevels)
        )
    );
    assert!(
        choices.entries.iter().any(
            |choice| choice.key == "<left>" && choice.command == Some(Command::FoldFewerLevels)
        )
    );
    // Every digit shares one name and one doc.
    assert!(Command::FoldLevel(2).is_same_command(Command::FoldLevel(5)));
    assert!(!Command::FoldLevel(2).is_same_command(Command::FoldMoreLevels));
}

#[test]
fn tab_is_org_cycle_and_shift_tab_org_shifttab_in_outline_modes() {
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    let backtabs = [
        KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
    ];
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in [&ORG_MODE, &MARKDOWN_MODE] {
        map.set_modes(mode, &[]);
        assert_eq!(map.feed(tab), Resolution::Command(Command::OrgCycle));
        for backtab in backtabs {
            assert_eq!(map.feed(backtab), Resolution::Command(Command::OrgShifttab));
        }
    }
    assert_eq!(
        Command::OrgCycle.identity(),
        CommandName::global("org-cycle")
    );
    assert_eq!(
        Command::OrgShifttab.identity(),
        CommandName::global("org-shifttab")
    );
    // Source modes leave TAB to the source view.
    map.set_modes(&RUST_MODE, &[]);
    assert_eq!(map.feed(tab), Resolution::Unbound);
}

#[test]
fn native_keys_and_search_completion_are_resolved_commands() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    for mode in [&ORG_MODE, &MARKDOWN_MODE] {
        map.set_modes(mode, &[]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::ALT)),
            Resolution::Command(Command::KillBuffer)
        );
        map.set_modes(mode, &[Mode::Minibuffer, Mode::HeadingSearch]);
        assert_eq!(map.feed(tab), Resolution::Command(Command::MenuNext));
        map.set_modes(mode, &[Mode::Minibuffer, Mode::Isearch]);
        assert_eq!(
            map.feed(tab),
            Resolution::Command(Command::IsearchCompleteWord)
        );
        for ch in ['g', 's'] {
            assert_eq!(
                map.feed(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
                Resolution::Command(Command::InputSelfInsert)
            );
            assert!(map.which_key_choices().is_none());
        }
    }
    map.set_modes(&ORG_MODE, &[Mode::Tree]);
    map.bind_kbd_in(Scope::Minor(Mode::Tree), "a", Command::IsearchForward)
        .unwrap();
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
        Resolution::Command(Command::IsearchForward)
    );
    map.bind_kbd_in(Scope::Override, "<next>", Command::HalfPageUp)
        .unwrap();
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)),
        Resolution::Command(Command::HalfPageUp)
    );
    assert!(!Command::IsearchCompleteWord.available(&CommandContext::for_mode(&ORG_MODE)));
    let mut context = CommandContext::for_mode(&ORG_MODE);
    context.minor.window = Some(Mode::Isearch);
    assert!(Command::IsearchCompleteWord.available(&context));
}

#[test]
fn key_labels_use_emacs_names() {
    let label = |code| KeyChord::from(KeyEvent::new(code, KeyModifiers::NONE)).label();
    assert_eq!(label(KeyCode::F(7)), "<f7>");
    assert_eq!(label(KeyCode::Insert), "<insert>");
    assert_eq!(label(KeyCode::Delete), "<delete>");
    assert_eq!(label(KeyCode::Menu), "<menu>");
    assert_eq!(label(KeyCode::Pause), "<pause>");
}

#[test]
fn which_key_lists_only_effective_continuations_and_keeps_prefix() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.bind_kbd_in(Scope::Minor(Mode::Tree), "x z", Command::Quit)
        .unwrap();
    map.set_modes(&ORG_MODE, &[Mode::Tree]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        Resolution::Prefix
    );
    let choices = map.which_key_choices().unwrap();
    assert_eq!(choices.prefix, "x");
    assert!(
        choices
            .entries
            .iter()
            .any(|choice| choice.key == "z" && choice.command == Some(Command::Quit))
    );
    assert!(choices.entries.iter().any(|choice| choice.key == "f"
        && choice.command
            == Some(crate::tui::keymap::Command::SetMajorMode(
                &crate::mode::DIRECTORY_MODE
            ))));
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE)),
        Resolution::Command(crate::tui::keymap::Command::SetMajorMode(
            &crate::mode::DIRECTORY_MODE
        ))
    );
}

#[test]
fn which_key_controls_defer_to_pending_binding_and_override() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    let next = KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(map.feed(x), Resolution::Prefix);
    assert_eq!(map.which_key_control(next), Some(Command::WhichKeyNextPage));
    assert!(map.which_key_choices().is_some());
    map.bind_kbd_in(Scope::Global, "x <next>", Command::ShowLog)
        .unwrap();
    assert_eq!(map.which_key_control(next), None);
    map.bind_kbd_in(Scope::Override, "<next>", Command::Quit)
        .unwrap();
    assert!(
        !map.which_key_choices()
            .unwrap()
            .entries
            .iter()
            .any(|choice| choice.key == "<next>")
    );
}
#[test]
fn control_l_reloads_tree_and_keeps_local_menu_bindings() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let key = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
    for mode in [None, Some(Mode::Tree)] {
        map.set_modes(&ORG_MODE, &mode.into_iter().collect::<Vec<_>>());
        assert_eq!(
            map.feed(key),
            Resolution::Command(Command::RecenterOrReload)
        );
    }
    for mode in [
        Mode::Isearch,
        Mode::HeadingSearch,
        Mode::TreeSearch,
        Mode::MarkSearch,
        Mode::BufferSearch,
        Mode::CommandPalette,
        Mode::Xref,
        Mode::ChoiceList,
    ] {
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode]);
        assert_eq!(map.feed(key), Resolution::Command(Command::Recenter));
    }
    for (mode, command) in [
        (Mode::EntrySearch, Command::EntryParent),
        (Mode::FindFile, Command::FindFileParentDirectory),
    ] {
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode]);
        assert_eq!(map.feed(key), Resolution::Command(command));
    }
}
#[test]
fn picker_commands_require_live_selection_owner_capabilities() {
    let registry = registry::Registry::default();
    let commands: Vec<_> = registry
        .minor_rows(Mode::Picker)
        .iter()
        .copied()
        .filter(|command| {
            !matches!(
                command,
                Command::PickerAccept | Command::PickerCancel | Command::PickerBrowse
            )
        })
        .collect();
    assert_eq!(commands.len(), 3);
    for mode in [&ORG_MODE, &crate::mode::DIRECTORY_MODE] {
        let mut context = CommandContext::for_mode(mode);
        for command in &commands {
            assert!(!command.available(&context));
        }
        context.minor.picker = true;
        for command in &commands {
            assert!(!command.available(&context));
        }
        context.minor.window = Some(Mode::EntrySearch);
        for command in &commands {
            assert!(command.available(&context));
        }
        context.window_input = false;
        for command in &commands {
            assert!(!command.available(&context));
        }
    }
    for (command, name) in [
        (Command::SelectionDwim, "core/selection-dwim"),
        (Command::PickerCollectFile, "core/picker-collect-file"),
        (Command::PickerClearSelection, "core/picker-clear-selection"),
        (
            Command::PickerReviewSelection,
            "core/picker-review-selection",
        ),
    ] {
        assert_eq!(command.identity().render(NameDisplay::Qualified), name);
    }
    assert_eq!(
        Mode::Picker.name().render(NameDisplay::Qualified),
        "core/picker-mode"
    );
}

#[test]
fn standalone_picker_admission_keeps_the_entry_owner_and_named_outcomes() {
    let mut context = CommandContext::for_mode(&crate::mode::DIRECTORY_MODE);
    context.minor.window = Some(Mode::EntrySearch);
    context.minor.picker = true;
    assert!(Command::OpenProjectFile.available(&context));
    assert!(Command::Help.available(&context));
    assert!(!Command::PickerAccept.available(&context));
    assert!(!Command::PickerCancel.available(&context));
    context.pick_invocation = true;
    for command in [
        Command::OpenProjectFile,
        Command::OpenMarkedBuffer,
        Command::ShowLog,
        Command::Help,
        Command::PickerMode,
        Command::SetMajorMode(&crate::document::mode::ORG_MODE),
        Command::PreviousBuffer,
        Command::NextBuffer,
        Command::SplitWindowBelow,
        Command::SplitWindowRight,
        Command::OtherWindow,
        Command::PreviewOpenPoint,
        Command::EditInEditor,
    ] {
        assert!(!command.standalone_pick_allowed(), "{command:?}");
        assert!(!command.available(&context), "{command:?}");
    }
    for command in [
        Command::PickerAccept,
        Command::PickerCancel,
        Command::SelectionDwim,
        Command::PickerCollectFile,
        Command::PickerReviewSelection,
        Command::MenuAccept,
        Command::Execute,
        Command::ZoxideJump,
        Command::EntryParent,
        Command::Suspend,
        Command::Quit,
    ] {
        assert!(command.standalone_pick_allowed(), "{command:?}");
        assert!(command.available(&context), "{command:?}");
    }
    for command in [
        Command::InputDeleteBackward,
        Command::InputSelfInsert,
        Command::EntrySelectRow,
        Command::PreviewScrollDown,
        Command::MenuCancel,
    ] {
        assert!(command.standalone_pick_allowed(), "{command:?}");
        assert!(
            !command.available(&context),
            "payload command must stay out of M-x"
        );
    }
    for (command, name) in [
        (Command::PickerAccept, "core/picker-accept"),
        (Command::PickerCancel, "core/picker-cancel"),
    ] {
        assert_eq!(command.identity().render(NameDisplay::Qualified), name);
    }
}

#[test]
fn picker_map_layers_collection_over_directory_query_editing() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    assert_ne!(map.feed(tab), Resolution::Command(Command::SelectionDwim));
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch, Mode::Picker],
    );
    assert_eq!(map.feed(tab), Resolution::Command(Command::SelectionDwim));
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
        Resolution::Command(Command::PickerCollectFile)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
        Resolution::Command(Command::InputStart)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
        Resolution::Command(Command::InputSelfInsert)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        Resolution::Command(Command::MenuNext)
    );
    // `S` types into the listing's query; in a file buffer it selects.
    let capital_s = KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT);
    assert_eq!(
        map.feed(capital_s),
        Resolution::Command(Command::InputSelfInsert)
    );
    for mode in [&ORG_MODE, &pere_lang::modes::RUST_MODE] {
        map.set_modes(mode, &[]);
        assert_eq!(
            map.feed(capital_s),
            Resolution::Command(Command::SelectionDwim)
        );
    }
}
#[test]
fn picker_mode_activation_uses_entry_window_capability() {
    assert_eq!(
        Command::PickerMode
            .identity()
            .render(NameDisplay::Qualified),
        "core/picker-mode"
    );

    for mode in [&ORG_MODE, &crate::mode::DIRECTORY_MODE] {
        let mut context = CommandContext::for_mode(mode);
        assert!(!Command::PickerMode.available(&context));
        context.minor.window = Some(Mode::EntrySearch);
        assert!(Command::PickerMode.available(&context));
        context.minor.picker = true;
        assert!(Command::PickerMode.available(&context));
        context.window_input = false;
        assert!(!Command::PickerMode.available(&context));
    }
}
#[test]
fn zoxide_jump_is_named_and_bound_in_each_invoking_interface() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let key = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT);
    for minors in [
        &[][..],
        &[Mode::Minibuffer, Mode::EntrySearch][..],
        &[Mode::Minibuffer, Mode::FindFile][..],
        &[Mode::Minibuffer, Mode::Zoxide][..],
    ] {
        map.set_modes(&ORG_MODE, minors);
        assert_eq!(map.feed(key), Resolution::Command(Command::ZoxideJump));
    }
    assert_eq!(
        Command::ZoxideJump
            .identity()
            .render(NameDisplay::Qualified),
        "core/zoxide-jump"
    );
    assert_eq!(
        Mode::Zoxide.name().render(NameDisplay::Qualified),
        "core/zoxide-mode"
    );

    for mode in [&ORG_MODE, &crate::mode::DIRECTORY_MODE] {
        let mut context = CommandContext::for_mode(mode);
        assert!(Command::ZoxideJump.available(&context));
        context.window_input = false;
        assert!(!Command::ZoxideJump.available(&context));
        context.window_input = true;
        context.pick_invocation = true;
        assert!(Command::ZoxideJump.available(&context));
    }
}

#[test]
fn printable_fallback_is_optional_map_data_with_ordinary_precedence() {
    let mut map = Keymap::default();
    static LOWER: MinorMode = MinorMode {
        name: Name::new(Namespace::new(&["test"]), "lower-mode"),
        ..MinorMode::BASE
    };
    static UPPER: MinorMode = MinorMode {
        name: Name::new(Namespace::new(&["test"]), "upper-mode"),
        ..MinorMode::BASE
    };
    let lower = Mode::Record(&LOWER);
    let upper = Mode::Record(&UPPER);
    let key = KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE);
    map.set_modes(&ORG_MODE, &[lower, upper]);
    assert_eq!(map.feed(key), Resolution::Unbound);
    map.set_typing_command(lower, Some(Command::InputSelfInsert));
    assert_eq!(map.feed(key), Resolution::Command(Command::InputSelfInsert));
    map.set_typing_command(upper, Some(Command::InputEnd));
    assert_eq!(
        map.resolve_single_with_evidence(key),
        (
            Resolution::Command(Command::InputEnd),
            Some(ResolutionEvidence {
                map: ResolvedMap::Fallback(upper),
                sequence_len: 1,
                shift_translated: false,
            })
        )
    );
    assert_eq!(map.feed(key), Resolution::Command(Command::InputEnd));
    map.set_typing_command(upper, None);
    assert_eq!(map.feed(key), Resolution::Command(Command::InputSelfInsert));
    map.set_modes(&ORG_MODE, &[upper]);
    assert_eq!(map.feed(key), Resolution::Unbound);
    map.set_modes(&ORG_MODE, &[lower, Mode::Confirm]);
    assert_eq!(map.feed(key), Resolution::Unbound);
    map.set_modes(&ORG_MODE, &[lower]);
    for modifiers in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::SUPER,
    ] {
        assert_eq!(
            map.feed(KeyEvent::new(key.code, modifiers)),
            Resolution::Unbound
        );
    }
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)),
        Resolution::Unbound
    );
    map.bind_kbd_in(Scope::Minor(lower), "界", Command::MenuNext)
        .unwrap();
    assert_eq!(map.feed(key), Resolution::Command(Command::MenuNext));
    assert_eq!(
        map.last_resolution().unwrap().map,
        ResolvedMap::Scope(Scope::Minor(lower))
    );
    map.bind_kbd_in(Scope::Minor(lower), "a b", Command::MenuPrevious)
        .unwrap();
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)),
        Resolution::Prefix
    );
    assert_eq!(map.feed(key), Resolution::Undefined);
    assert_eq!(map.last_resolution(), None);
}

#[test]
fn warm_printable_fallback_and_shared_query_edits_allocate_nothing() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let key = KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE);
    let mut query = String::with_capacity(64);
    let mut cursor = 0;
    for mode in [
        Mode::EntrySearch,
        Mode::Isearch,
        Mode::TreeSearch,
        Mode::Zoxide,
        Mode::FindFile,
        Mode::BufferSearch,
        Mode::MarkSearch,
        Mode::CommandPalette,
        Mode::Xref,
        Mode::ChoiceList,
    ] {
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode]);
        map.feed(key);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                let Resolution::Command(command) = map.feed(key) else {
                    panic!("typing command");
                };
                assert_eq!(command, Command::InputSelfInsert);
                assert_eq!(
                    super::super::search_ui::edit_search_query(
                        &mut query,
                        &mut cursor,
                        Some(command),
                        Some(key)
                    ),
                    super::super::search_ui::QueryEdit::Changed
                );
                assert_eq!(
                    super::super::search_ui::edit_search_query(
                        &mut query,
                        &mut cursor,
                        Some(Command::InputDeleteBackward),
                        None
                    ),
                    super::super::search_ui::QueryEdit::Changed
                );
            }
        });
        assert_eq!(allocations, 0, "{mode:?}");
        assert!(query.is_empty());
        assert_eq!(cursor, 0);
    }
}

#[test]
fn overlay_typing_uses_shared_fallback_with_binding_and_owner_precedence() {
    let key = KeyEvent::new(KeyCode::Char('界'), KeyModifiers::NONE);
    for mode in [
        Mode::FindFile,
        Mode::BufferSearch,
        Mode::MarkSearch,
        Mode::CommandPalette,
        Mode::Xref,
        Mode::ChoiceList,
        Mode::EntrySearch,
        Mode::Zoxide,
        Mode::Isearch,
        Mode::HeadingSearch,
        Mode::TreeSearch,
    ] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode]);
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            Resolution::Command(Command::InputStart),
            "{mode:?}"
        );
        let expected = (
            Resolution::Command(Command::InputSelfInsert),
            Some(ResolutionEvidence {
                map: ResolvedMap::Fallback(mode),
                sequence_len: 1,
                shift_translated: false,
            }),
        );
        assert_eq!(map.resolve_single_with_evidence(key), expected, "{mode:?}");
        assert_eq!(map.feed(key), expected.0, "{mode:?}");
        assert_eq!(map.last_resolution(), expected.1);
        assert_eq!(
            map.feed(KeyEvent::new(key.code, KeyModifiers::SHIFT)),
            expected.0
        );
        assert_eq!(
            map.feed(KeyEvent::new(key.code, KeyModifiers::ALT)),
            Resolution::Unbound
        );
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer]);
        assert_eq!(map.feed(key), Resolution::Unbound, "inactive {mode:?}");
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode]);
        map.bind_kbd_in(Scope::Minor(mode), "界", Command::MenuNext)
            .unwrap();
        assert_eq!(map.feed(key), Resolution::Command(Command::MenuNext));
        assert_eq!(
            map.last_resolution().unwrap().map,
            ResolvedMap::Scope(Scope::Minor(mode))
        );
        map.bind_kbd_in(Scope::Minor(mode), "z z", Command::MenuPrevious)
            .unwrap();
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE)),
            Resolution::Prefix
        );
        assert_eq!(map.feed(key), Resolution::Undefined);
    }
    // A paste types into the entry searches too.
    for mode in [Mode::EntrySearch, Mode::Zoxide] {
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        map.set_modes(&ORG_MODE, &[Mode::Minibuffer, mode]);
        assert_eq!(
            map.feed_paste(),
            Resolution::Command(Command::InputSelfInsert)
        );
    }
}

#[test]
fn zoxide_menu_reuses_query_and_selection_commands() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Zoxide]);
    for (key, command) in [
        (
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            Command::MenuNext,
        ),
        (
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            Command::MenuPrevious,
        ),
        (
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            Command::EntryNextMatch,
        ),
        (
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            Command::EntryPreviousMatch,
        ),
        (
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            Command::MenuAccept,
        ),
        (
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            Command::MenuCancel,
        ),
        (
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
            Command::MenuCancel,
        ),
        (
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            Command::InputStart,
        ),
        (
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            Command::InputSelfInsert,
        ),
    ] {
        assert_eq!(map.feed(key), Resolution::Command(command));
    }
    assert_eq!(
        map.feed_paste(),
        Resolution::Command(Command::InputSelfInsert)
    );
}
#[test]
fn pointer_labels_share_binding_modifiers_and_cover_all_gestures() {
    for (kind, expected) in [
        (MouseEventKind::Down(MouseButton::Left), "<down-mouse-1>"),
        (MouseEventKind::Up(MouseButton::Middle), "<mouse-2>"),
        (MouseEventKind::Drag(MouseButton::Right), "<drag-mouse-3>"),
        (MouseEventKind::Moved, "<mouse-motion>"),
        (MouseEventKind::ScrollUp, "<wheel-up>"),
        (MouseEventKind::ScrollDown, "<wheel-down>"),
        (MouseEventKind::ScrollLeft, "<wheel-left>"),
        (MouseEventKind::ScrollRight, "<wheel-right>"),
    ] {
        let mouse = MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::CONTROL | KeyModifiers::META | KeyModifiers::SHIFT,
        };
        assert_eq!(mouse_label(mouse), format!("C-M-S-{expected}"));
    }
}

#[test]
fn page_keys_mark_their_binding_as_the_page_burst() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let page = |code, modifiers| KeyEvent::new(code, modifiers);
    for mode in [&ORG_MODE, &RUST_MODE] {
        map.set_modes(mode, &[]);
        assert_eq!(
            map.scroll_burst_command(page(KeyCode::PageDown, KeyModifiers::NONE)),
            Some(Command::HalfPageDown)
        );
        assert_eq!(
            map.scroll_burst_command(page(KeyCode::PageUp, KeyModifiers::NONE)),
            Some(Command::HalfPageUp)
        );
        // Another key bound to a scroll command runs it by name.
        assert_eq!(
            map.scroll_burst_command(page(KeyCode::Char(' '), KeyModifiers::NONE)),
            None
        );
        assert_eq!(
            map.scroll_burst_command(page(KeyCode::PageDown, KeyModifiers::CONTROL)),
            None
        );
    }
    // The minibuffer's own page binding shadows the burst binding.
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer]);
    assert_eq!(
        map.scroll_burst_command(page(KeyCode::PageDown, KeyModifiers::NONE)),
        None
    );
    map.set_modes(&ORG_MODE, &[Mode::WhichKey]);
    assert_eq!(
        map.scroll_burst_command(page(KeyCode::PageDown, KeyModifiers::NONE)),
        None
    );
}

/// The paragraph keys, `C-<down>`/`C-<up>` and Emacs's `M-}`/`M-{`. A terminal
/// sends Alt with a shifted punctuation key as the printed character.
#[test]
fn paragraph_keys_reach_the_paragraph_commands() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    for (code, modifiers, command) in [
        (
            KeyCode::Down,
            KeyModifiers::CONTROL,
            Command::ForwardParagraph,
        ),
        (
            KeyCode::Up,
            KeyModifiers::CONTROL,
            Command::BackwardParagraph,
        ),
        (
            KeyCode::Char('}'),
            KeyModifiers::ALT,
            Command::ForwardParagraph,
        ),
        (
            KeyCode::Char('{'),
            KeyModifiers::ALT,
            Command::BackwardParagraph,
        ),
    ] {
        assert_eq!(
            map.feed(KeyEvent::new(code, modifiers)),
            Resolution::Command(command),
            "{code:?} {modifiers:?}"
        );
    }
}

/// Kitty-protocol terminals report Alt with a shifted punctuation key as
/// Shift plus either the base key or the shifted character.
#[test]
fn shifted_punctuation_chords_ignore_the_reported_shift() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    let alt_shift = KeyModifiers::ALT | KeyModifiers::SHIFT;
    for (code, modifiers, command) in [
        (KeyCode::Char('{'), alt_shift, Command::BackwardParagraph),
        (KeyCode::Char('['), alt_shift, Command::BackwardParagraph),
        (KeyCode::Char('}'), alt_shift, Command::ForwardParagraph),
        (KeyCode::Char(']'), alt_shift, Command::ForwardParagraph),
    ] {
        assert_eq!(
            map.feed(KeyEvent::new(code, modifiers)),
            Resolution::Command(command),
            "{code:?} {modifiers:?}"
        );
    }
    // Every spelling of M-< is the one chord, and so is a bare `?`.
    let chord = |code, modifiers| KeyChord::from(KeyEvent::new(code, modifiers));
    let meta_less = chord(KeyCode::Char('<'), KeyModifiers::ALT);
    assert_eq!(meta_less, chord(KeyCode::Char('<'), alt_shift));
    assert_eq!(meta_less, chord(KeyCode::Char(','), alt_shift));
    assert_eq!(meta_less, kbd("M-<").unwrap()[0]);
    assert_eq!(
        chord(KeyCode::Char('?'), KeyModifiers::SHIFT),
        chord(KeyCode::Char('/'), KeyModifiers::SHIFT)
    );
    // Letters keep their Shift under Alt.
    assert_ne!(
        chord(KeyCode::Char('a'), alt_shift),
        chord(KeyCode::Char('a'), KeyModifiers::ALT)
    );
}

/// The find-file picker's own `C-<up>` and `C-<down>` win over the global
/// paragraph bindings.
#[test]
fn find_file_keeps_its_root_keys_over_the_paragraph_keys() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::FindFile]);
    for (code, command) in [
        (KeyCode::Up, Command::FindFilePreviousRoot),
        (KeyCode::Down, Command::FindFileNextRoot),
    ] {
        assert_eq!(
            map.feed(KeyEvent::new(code, KeyModifiers::CONTROL)),
            Resolution::Command(command)
        );
    }
}

#[test]
fn directory_follow_link_is_local_and_distinct_from_enter() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let follow = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
    map.set_modes(
        &crate::mode::DIRECTORY_MODE,
        &[Mode::Minibuffer, Mode::EntrySearch],
    );
    assert_eq!(
        map.feed(follow),
        Resolution::Command(Command::EntryFollowLink)
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Resolution::Command(Command::MenuAccept)
    );
    for (major, minors) in [
        (&ORG_MODE, vec![]),
        (&ORG_MODE, vec![Mode::Minibuffer, Mode::Zoxide]),
        (&ORG_MODE, vec![Mode::Minibuffer, Mode::FindFile]),
    ] {
        map.set_modes(major, &minors);
        assert_ne!(
            map.feed(follow),
            Resolution::Command(Command::EntryFollowLink)
        );
    }
}

#[test]
fn region_keys_yield_to_minibuffer_and_dispatch_without_allocations() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for active in [false, true] {
        let facts = MinorModeFacts {
            region: active,
            ..Default::default()
        };
        let modes = active_minor_modes(&facts, ActiveFor::Keys);
        map.set_modes(&ORG_MODE, modes.as_ref());
        let quit = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
        let expected = if active {
            Some(Command::DeactivateMark)
        } else {
            Some(Command::MenuCancel)
        };
        assert_eq!(
            match map.resolve_single(quit) {
                Resolution::Command(command) => Some(command),
                _ => None,
            },
            expected
        );
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..100 {
                map.set_modes(
                    &ORG_MODE,
                    active_minor_modes(&facts, ActiveFor::Keys).as_ref(),
                );
                std::hint::black_box(map.resolve_single(quit));
            }
        });
        assert_eq!(allocations, 0);
    }
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::Isearch]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
        Resolution::Command(Command::InputKillAll)
    );
    map.set_modes(&ORG_MODE, &[]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
        Resolution::Prefix
    );
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL)),
        Resolution::Command(Command::PopMark)
    );
}

#[test]
fn region_global_keys_are_consistent_across_major_maps() {
    let catalog = crate::test_fixtures::catalog();
    let mut map = Keymap::document_defaults(catalog.clone());
    for mode in catalog.modes() {
        map.set_modes(mode, &[]);
        for (keys, command) in [
            ("v", Command::SetMark),
            ("C-SPC", Command::SetMark),
            ("x x", Command::ExchangePointAndMark),
            ("C-x C-x", Command::ExchangePointAndMark),
            ("x h", Command::MarkWholeBuffer),
            ("C-x h", Command::MarkWholeBuffer),
            ("C-u C-SPC", Command::PopMark),
            ("C-x C-SPC", Command::PopGlobalMark),
            ("x SPC", Command::PopGlobalMark),
        ] {
            let sequence = kbd(keys).unwrap();
            let mut result = Resolution::Unbound;
            for chord in sequence {
                result = map.feed_chord(chord);
            }
            assert_eq!(
                result,
                Resolution::Command(command),
                "{keys} in {}",
                mode.name.render(NameDisplay::Qualified)
            );
        }
    }
}

#[test]
fn shift_selection_unbound_down_runs_the_motion() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    let key = KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT);
    assert_eq!(
        map.resolve_single(key),
        Resolution::Command(Command::LineDown)
    );
    assert_eq!(map.feed(key), Resolution::Command(Command::LineDown));
}

#[test]
fn shift_selection_resolution_preserves_overrides_prefixes_and_exclusive_maps() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    let shifted = |code| KeyEvent::new(code, KeyModifiers::SHIFT);
    for (code, command) in [
        (KeyCode::Down, Command::LineDown),
        (KeyCode::Up, Command::LineUp),
        (KeyCode::Left, Command::BackwardChar),
        (KeyCode::Right, Command::ForwardChar),
        (KeyCode::Home, Command::Start),
        (KeyCode::End, Command::End),
        (KeyCode::PageDown, Command::HalfPageDown),
        (KeyCode::PageUp, Command::HalfPageUp),
    ] {
        let (resolution, evidence) = map.resolve_single_with_evidence(shifted(code));
        assert_eq!(resolution, Resolution::Command(command));
        assert!(evidence.unwrap().shift_translated);
        assert_eq!(map.feed(shifted(code)), resolution);
        assert_eq!(map.last_resolution(), evidence);
        assert_eq!(map.last_key_sequence().unwrap().keys[0], shifted(code));
    }
    for (code, modifiers, command) in [
        (
            KeyCode::Char('f'),
            KeyModifiers::CONTROL,
            Command::ForwardChar,
        ),
        (
            KeyCode::Char('F'),
            KeyModifiers::CONTROL,
            Command::ForwardChar,
        ),
        (KeyCode::Right, KeyModifiers::CONTROL, Command::ForwardWord),
        (
            KeyCode::Down,
            KeyModifiers::CONTROL,
            Command::ForwardParagraph,
        ),
    ] {
        assert_eq!(
            map.feed(KeyEvent::new(code, modifiers | KeyModifiers::SHIFT)),
            Resolution::Command(command)
        );
        assert!(map.last_resolution().unwrap().shift_translated);
    }
    assert_eq!(map.scroll_burst_command(shifted(KeyCode::PageDown)), None);
    map.bind_kbd("S-<down>", Command::End).unwrap();
    assert_eq!(
        map.feed(shifted(KeyCode::Down)),
        Resolution::Command(Command::End)
    );
    assert!(!map.last_resolution().unwrap().shift_translated);
    map.bind_kbd("C-x <right>", Command::ForwardChar).unwrap();
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        Resolution::Prefix
    );
    assert_eq!(
        map.feed(shifted(KeyCode::Right)),
        Resolution::Command(Command::ForwardChar)
    );
    assert!(map.last_resolution().unwrap().shift_translated);
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::MarkSearch]);
    assert_eq!(map.feed(shifted(KeyCode::PageDown)), Resolution::Unbound);
    assert_eq!(
        map.feed(shifted(KeyCode::BackTab)),
        Resolution::Command(Command::MenuPrevious)
    );
    assert!(!map.last_resolution().unwrap().shift_translated);
    assert_eq!(map.feed(shifted(KeyCode::Right)), Resolution::Unbound);
    map.set_modes(&ORG_MODE, &[]);
    map.bind_kbd("S-<right> x", Command::End).unwrap();
    assert_eq!(map.feed(shifted(KeyCode::Right)), Resolution::Prefix);
}

#[test]
fn shift_selection_ordinary_and_translated_resolution_allocate_nothing() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    let plain = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    let shifted = KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT);
    map.feed(plain);
    let (_, allocations) = count_allocations(|| {
        for key in [plain, shifted].into_iter().cycle().take(100) {
            assert_eq!(map.feed(key), Resolution::Command(Command::LineDown));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
#[cfg(target_pointer_width = "64")]
fn shift_selection_evidence_keeps_original_record_size() {
    assert_eq!(
        size_of::<ResolutionEvidence>(),
        size_of::<(ResolvedMap, usize)>()
    );
}

#[test]
fn shift_selection_evidence_saturates_trace_length() {
    let evidence = ResolutionEvidence::new(ResolvedMap::Scope(Scope::Global), usize::MAX, true);
    assert_eq!(evidence.sequence_len, u32::MAX);
    assert!(evidence.shift_translated);
}

#[test]
fn region_copy_has_a_global_alt_w_binding() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.set_modes(&ORG_MODE, &[]);
    let Resolution::Command(command) =
        map.feed(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT))
    else {
        panic!("M-w must run region copy");
    };
    assert_eq!(
        command.identity().render(NameDisplay::Qualified),
        "core/kill-ring-save"
    );
    map.set_modes(&ORG_MODE, &[Mode::Region]);
    for ch in ['w', 'y'] {
        assert_eq!(
            map.feed(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
            Resolution::Command(command)
        );
    }
    map.set_modes(&ORG_MODE, &[Mode::Region, Mode::Minibuffer, Mode::Isearch]);
    assert_eq!(
        map.feed(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE)),
        Resolution::Command(Command::InputSelfInsert)
    );
}

#[test]
fn region_copy_commands_are_available_to_m_x_for_every_text_mode() {
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    for mode in [&ORG_MODE, &MARKDOWN_MODE, &RUST_MODE, &LOG_MODE] {
        let context = CommandContext::for_mode(mode);
        let stack = CommandStack::new(&context, map.registry());
        for command in [Command::KillRingSave, Command::CopyRegionVisible] {
            assert!(
                stack.registers(command),
                "{command:?} in {}",
                mode.name.local
            );
            assert!(command.available(&context));
        }
    }
}

#[test]
fn document_and_tree_inherit_pop_mark_binding() {
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let key = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE);
    for mode in [&ORG_MODE, &MARKDOWN_MODE] {
        for minors in [&[][..], &[Mode::Tree][..]] {
            map.set_modes(mode, minors);
            assert_eq!(map.feed(key), Resolution::Command(Command::PopMark));
            assert_eq!(
                map.last_resolution().unwrap().map,
                ResolvedMap::Scope(Scope::Major(FUNDAMENTAL_MODE.name))
            );
        }
    }
}
