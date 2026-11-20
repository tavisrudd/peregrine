fn test_layout(height: usize) -> crate::tui::window::FrameLayout {
    use crate::tui::window::{CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy};
    let screen = crate::tui::ScreenSize { width: 100, height };
    FrameLayout::single(
        screen,
        PanelRequest {
            active: true,
            rows: ResponsivePolicy::candidate_rows(screen.height, CandidateCapacity::Maximum(12)),
        },
        1,
    )
}

use super::{Action, CommandPalette, Entry, SearchSelection, ViewCommand};
use crate::command_name::{NameDisplay, Namespace};
use crate::mode::ModeCapabilities as _;
use crate::mode::{MARKDOWN_MODE, ORG_MODE};
use crate::tui::App;
use crate::tui::keymap::{CommandName, Keymap, Mode, Resolution};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use std::path::Path;

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn palette_for(mode: &'static pere_core::mode::MajorMode) -> CommandPalette {
    CommandPalette::new(
        &Keymap::document_defaults(crate::test_fixtures::catalog()),
        mode,
    )
}

#[test]
fn query_refresh_and_draw_compile_once() {
    let mut palette = palette_for(&ORG_MODE);
    let mut canvas = crate::tui::Canvas::new(100, 30);
    let screen = crate::tui::ScreenSize {
        width: 100,
        height: 30,
    };
    let count = crate::search_pattern::count_compilations(|| {
        palette.state.query.set("/mes.*/", Default::default());
        palette.refresh();
        for _ in 0..3 {
            palette.draw(&mut canvas, screen, test_layout(30)).unwrap();
        }
    });
    assert_eq!(count, 1);
}

#[test]
fn palette_draw_never_constructs_matchers() {
    let source = include_str!("../command_palette.rs");
    let (_, draw) = source.split_once("pub(super) fn draw(").unwrap();
    assert!(!draw.contains("Orderless::"));
    assert!(!draw.contains("QueryMatcher::new"));
}

#[test]
fn query_owner_rebuilds_only_for_changed_inputs() {
    use crate::search_pattern::{QueryOptions, count_compilations};
    let mut palette = palette_for(&ORG_MODE);
    for query in ["", "a", "ab", "a", "/[/", "replacement", ""] {
        let expected = usize::from(palette.state.query.query() != query);
        assert_eq!(
            count_compilations(|| palette.state.query.set(query, QueryOptions::default())),
            expected,
            "{query:?}"
        );
        assert_eq!(count_compilations(|| palette.refresh()), 0);
    }
    assert_eq!(
        count_compilations(|| palette.state.query.set("", QueryOptions::PATH)),
        1
    );
    assert_eq!(count_compilations(|| palette.refresh()), 0);
    assert_eq!(
        count_compilations(|| palette.state.query.set("", QueryOptions::PATH)),
        0
    );
}

#[test]
fn cached_palette_matcher_matches_compiler_and_clears_ranges() {
    use crate::search_pattern::{Candidate, Orderless, QueryOptions};
    let mut palette = palette_for(&ORG_MODE);
    let mut ranges = Vec::new();
    for query in ["mes", "/m.s/", "^mes", "MES", "界", "&heading", "/[/", ""] {
        palette.state.query.set(query, QueryOptions::default());
        let oracle = Orderless::new(query);
        assert_eq!(palette.state.query.matcher().errors(), oracle.errors());
        for (name, qualified, annotation) in [
            ("messages", "core/messages", "message log"),
            ("界-heading", "ext/界-heading", "heading action"),
            ("other", "core/other", "unrelated"),
        ] {
            let text = format!("{name} {qualified}");
            let candidate = Candidate {
                text: &text,
                annotation: Some(annotation),
            };
            assert_eq!(
                palette.state.query.matcher().matches(candidate),
                oracle.matches(candidate)
            );
            palette
                .state
                .query
                .matcher()
                .ranges_into(name, 7, &mut ranges);
            assert_eq!(ranges, oracle.ranges_from(name, 7), "{query:?} / {name}");
        }
    }
}

#[test]
fn resolved_commands_override_physical_controls() {
    use crate::tui::keymap::Scope;
    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    map.bind_kbd_in(
        Scope::Minor(Mode::CommandPalette),
        "ESC",
        ViewCommand::MenuNext,
    )
    .unwrap();
    map.bind_kbd_in(
        Scope::Minor(Mode::CommandPalette),
        "j",
        ViewCommand::MenuPrevious,
    )
    .unwrap();
    map.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::CommandPalette]);
    let mut palette = CommandPalette::new(&map, &ORG_MODE);
    let mut app = App::new("* Root\n", Path::new("x.org"), 100, 30);
    let mut source = None;
    for (code, selected) in [(KeyCode::Esc, 1), (KeyCode::Char('j'), 0)] {
        let event = key(code);
        let Event::Key(key) = event else {
            unreachable!()
        };
        let Resolution::Command(command) = map.feed(key) else {
            panic!("missing binding")
        };
        assert!(crate::tui::early_overlay_consumes(
            Some(Resolution::Command(command)),
            Some(&event)
        ));
        assert_eq!(
            palette.handle_command(
                event,
                Some(command),
                &mut app,
                &mut source,
                30,
                test_layout(30)
            ),
            Action::Keep
        );
        assert_eq!(palette.selected, selected);
        assert!(palette.state.query.query().is_empty());
    }
    palette.state.query.set("e", Default::default());
    palette.input_cursor = 0;
    palette.refresh();
    assert_eq!(
        palette.handle_command(
            key(KeyCode::Enter),
            Some(ViewCommand::InputEnd),
            &mut app,
            &mut source,
            30,
            test_layout(30)
        ),
        Action::Keep
    );
    assert_eq!(palette.input_cursor, 1);
    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Backspace] {
        assert_eq!(
            palette.handle_command(key(code), None, &mut app, &mut source, 30, test_layout(30)),
            Action::Keep
        );
        assert_eq!(palette.state.query.query(), "e");
    }
    let selected = palette.selected_command().unwrap();
    assert_eq!(
        palette.handle_command(
            key(KeyCode::Char('!')),
            Some(ViewCommand::MenuAccept),
            &mut app,
            &mut source,
            30,
            test_layout(30)
        ),
        Action::Run(selected)
    );
}

#[test]
fn palette_lists_capabilities_instead_of_command_names_or_bindings() {
    use crate::mode::{DIRECTORY_MODE, LOG_MODE};
    use pere_lang::modes::RUST_MODE;
    use pere_syntax::prog::TEXT_MODE;
    for (mode, cycle, folds, fill, directory) in [
        (&ORG_MODE, true, true, true, false),
        (&MARKDOWN_MODE, true, true, true, false),
        (&RUST_MODE, false, true, false, false),
        (&TEXT_MODE, false, false, false, false),
        (&LOG_MODE, true, true, true, false),
        (&DIRECTORY_MODE, false, false, false, true),
    ] {
        let mut context = super::CommandContext::for_mode(mode);
        context.minor.window = directory.then_some(Mode::EntrySearch);
        let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
        // Binding an unsupported command must not grant its capability.
        map.bind_kbd("C-x C-z", ViewCommand::EntryNextMatch)
            .unwrap();
        let palette = CommandPalette::for_context(&map, &context, &[]);
        let has = |command| palette.entries.iter().any(|entry| entry.command == command);
        assert_eq!(has(ViewCommand::OrgCycle), cycle, "{}", mode.label);
        assert_eq!(has(ViewCommand::FoldEntry), folds, "{}", mode.label);
        assert_eq!(has(ViewCommand::SetFillColumn), fill, "{}", mode.label);
        assert_eq!(
            has(ViewCommand::EntryNextMatch),
            directory,
            "{}",
            mode.label
        );
        assert_eq!(has(ViewCommand::Recenter), !directory);
        assert_eq!(has(ViewCommand::SelectionStart), directory);
        assert!(!has(ViewCommand::EntrySelectRow));
        assert!(!has(ViewCommand::PreviewOpenPoint));
        assert!(!has(ViewCommand::FindFileToggleRoot));
        assert!(!has(ViewCommand::InputDeleteForward));
        // All loader mode-entry commands remain discoverable, unbound too.
        for entry_mode in crate::test_fixtures::CATALOG.mode_commands() {
            assert_eq!(
                has(ViewCommand::SetMajorMode(entry_mode)),
                entry_mode.entries().is_some() || !mode.is_special()
            );
        }
    }
}

#[test]
fn boundary_commands_follow_owner_eligibility_with_rebound_keys() {
    use crate::mode::{DIRECTORY_MODE, LOG_MODE};
    use crate::tui::keymap::{CommandOwner, Mode};
    use crate::tui::window::{FrameId, WindowId, WindowRef};
    use pere_modes::modes::YAML_MODE;
    use pere_syntax::prog::TEXT_MODE;

    let mut map = Keymap::document_defaults(crate::test_fixtures::catalog());
    // Neither the old binding nor its continued presence grants execution.
    map.bind_kbd("g s", ViewCommand::Help).unwrap();
    map.bind_kbd("g e", ViewCommand::Help).unwrap();
    map.bind_kbd("C-x s", ViewCommand::Start).unwrap();
    map.bind_kbd("C-x e", ViewCommand::End).unwrap();
    for mode in [
        &ORG_MODE,
        &MARKDOWN_MODE,
        &YAML_MODE,
        &TEXT_MODE,
        &LOG_MODE,
        &DIRECTORY_MODE,
    ] {
        for pick in [false, true] {
            let mut context = super::CommandContext::for_mode(mode);
            context.minor.window = mode.entries().is_some().then_some(Mode::EntrySearch);
            context.pick_invocation = pick;
            context.owner = Some(CommandOwner {
                window: WindowRef {
                    frame: FrameId(0),
                    window: WindowId::at(0),
                },
                runtime: None,
            });
            for command in [ViewCommand::Start, ViewCommand::End] {
                let mut palette = CommandPalette::for_context(&map, &context, &[]);
                palette.state.query.set(
                    &(command.identity().render(NameDisplay::Qualified)),
                    Default::default(),
                );
                palette.refresh();
                assert_eq!(palette.selected_command(), Some(command), "{}", mode.label);
                assert!(palette.accepts(command, &context));
                context.owner.as_mut().unwrap().window.window = WindowId::at(1);
                assert!(!palette.accepts(command, &context));
                context.owner.as_mut().unwrap().window.window = WindowId::at(0);
                for search in [None, Some(Mode::Isearch), Some(Mode::HeadingSearch)] {
                    context.window_input = false;
                    context.minor.window = search;
                    let hidden = CommandPalette::for_context(&map, &context, &[]);
                    assert!(!hidden.entries.iter().any(|entry| entry.command == command));
                    assert!(!palette.accepts(command, &context));
                }
                context.window_input = true;
                context.minor.window = None;
            }
        }
    }
}

#[test]
fn boundary_palette_acceptance_and_cancellation_preserve_document_marks() {
    let map = super::test_support::boundary_keymap();
    for width in [100, 54] {
        let mut app = App::new(
            "* First\nbody\n* Last\nend\n",
            Path::new("x.org"),
            width,
            30,
        );
        let mut view = None;
        let context = super::CommandContext::for_mode(&ORG_MODE);
        for command in [ViewCommand::End, ViewCommand::Start] {
            let origin = app.cursor;
            let mut palette = CommandPalette::for_context(&map, &context, &[]);
            palette.state.query.set(
                &(command.identity().render(NameDisplay::DropCore)),
                Default::default(),
            );
            palette.refresh();
            palette.adjust_viewport(&mut app, &mut view, 30);
            assert_eq!(
                super::test_support::palette_key(
                    &mut palette,
                    KeyCode::Esc,
                    &mut app,
                    &mut view,
                    test_layout(30)
                ),
                Action::Cancel
            );
            assert_eq!(app.cursor, origin);
            let mut palette = CommandPalette::for_context(&map, &context, &[]);
            palette.state.query.set(
                &(command.identity().render(NameDisplay::DropCore)),
                Default::default(),
            );
            palette.refresh();
            palette.adjust_viewport(&mut app, &mut view, 30);
            assert_eq!(
                super::test_support::palette_key(
                    &mut palette,
                    KeyCode::Enter,
                    &mut app,
                    &mut view,
                    test_layout(30)
                ),
                Action::Run(command)
            );
            assert!(palette.accepts(command, &context));
            assert!(app.named_input_command(command));
            assert_ne!(app.cursor, origin);
            assert!(app.named_input_command(ViewCommand::PopMark));
            assert_eq!(app.cursor, origin);
            assert!(app.named_input_command(command));
        }
    }
}

#[test]
fn state_commands_require_the_invoking_state_and_revalidate_before_effects() {
    use crate::tui::window::{FrameId, WindowId};
    let mut context = super::CommandContext::for_mode(&ORG_MODE);
    context.owner = Some(crate::tui::keymap::CommandOwner {
        window: crate::tui::window::WindowRef {
            frame: FrameId(0),
            window: WindowId::at(0),
        },
        runtime: None,
    });
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let mut palette = CommandPalette::for_context(&keymap, &context, &[]);
    for command in [
        ViewCommand::AcceptTree,
        ViewCommand::HideTree,
        ViewCommand::Widen,
        crate::tui::survey::tests::survey_command(keymap.registry(), "yes"),
        ViewCommand::OtherWindow,
        ViewCommand::UpdateModeContent,
    ] {
        assert!(!palette.entries.iter().any(|entry| entry.command == command));
    }
    context.minor.tree_focused = true;
    context.tree_visible = true;
    context.narrowed = true;
    context.minor.buffer = crate::tui::survey::tests::survey_on();
    context.multiple_windows = true;
    context.update_supported = true;
    palette = CommandPalette::for_context(&keymap, &context, &[]);
    for command in [
        ViewCommand::AcceptTree,
        ViewCommand::HideTree,
        ViewCommand::Widen,
        crate::tui::survey::tests::survey_command(keymap.registry(), "yes"),
        ViewCommand::OtherWindow,
        ViewCommand::UpdateModeContent,
    ] {
        assert!(palette.entries.iter().any(|entry| entry.command == command));
        assert!(palette.accepts(command, &context));
    }
    context.minor.tree_focused = false;
    palette = CommandPalette::for_context(&keymap, &context, &[]);
    assert!(
        palette
            .entries
            .iter()
            .any(|entry| entry.command == ViewCommand::HideTree)
    );
    assert!(
        !palette
            .entries
            .iter()
            .any(|entry| entry.command == ViewCommand::AcceptTree)
    );
    context.narrowed = false;
    assert!(!palette.accepts(ViewCommand::Widen, &context));
    context.mode = &pere_lang::modes::RUST_MODE;
    assert!(!palette.accepts(ViewCommand::OrgCycle, &context));
    assert!(ViewCommand::HideTree.available(&context));
    context.tree_visible = false;
    assert!(!ViewCommand::HideTree.available(&context));
    context.owner.as_mut().unwrap().window.window = WindowId::at(1);
    assert!(!palette.accepts(ViewCommand::Help, &context));
}

#[test]
fn read_only_survey_keeps_navigation_and_hides_answer_mutations() {
    let mut context = super::CommandContext::for_mode(&ORG_MODE);
    context.minor.buffer = crate::tui::survey::tests::survey_on();
    context.file_edit = false;
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let palette = CommandPalette::for_context(&keymap, &context, &[]);
    let has = |command| palette.entries.iter().any(|entry| entry.command == command);
    let survey = |local| crate::tui::survey::tests::survey_command(keymap.registry(), local);
    assert!(has(ViewCommand::ToggleMinorMode(
        &crate::mode::survey::SURVEY_MODE
    )));
    assert!(has(survey("next-unanswered")));
    assert!(has(survey("previous-unanswered")));
    assert!(!has(survey("yes")));
    assert!(!has(survey("other")));
    assert!(!has(survey("clear")));
}

#[test]
fn resource_incompatibilities_hide_actions_without_hiding_ordinary_file_commands() {
    let mut context = super::CommandContext::for_mode(&ORG_MODE);
    let actions = [
        ViewCommand::ReloadBuffer,
        ViewCommand::StoreLink,
        ViewCommand::FileInfo,
    ];
    assert!(actions.iter().all(|command| command.available(&context)));
    context.reload_supported = false;
    context.link_supported = false;
    context.editor_supported = false;
    context.info_supported = false;
    let palette = CommandPalette::for_context(
        &Keymap::document_defaults(crate::test_fixtures::catalog()),
        &context,
        &[],
    );
    for action in actions {
        assert!(!palette.entries.iter().any(|entry| entry.command == action));
    }
    assert!(!ViewCommand::EditInEditor.available(&context));
    assert!(ViewCommand::IsearchForward.available(&context));
    assert!(ViewCommand::RecenterOrReload.available(&context));
}

#[test]
fn availability_inventory_checks_allocate_nothing() {
    use crate::alloc_count::count_allocations;
    let context = super::CommandContext::for_mode(&ORG_MODE);
    let check = || {
        crate::tui::keymap::registry::builtin_commands()
            .chain(
                crate::test_fixtures::CATALOG
                    .clone()
                    .mode_commands()
                    .map(ViewCommand::SetMajorMode),
            )
            .filter(|command| command.available(&context))
            .count()
    };
    let expected = check();
    let (accepted, allocations) = count_allocations(check);
    assert_eq!(accepted, expected);
    assert_eq!(allocations, 0);
}

#[test]
fn qualified_directory_commands_and_content_scope_keep_safe_named_dispatch() {
    let mut context = super::CommandContext::for_mode(&crate::mode::DIRECTORY_MODE);
    context.minor.window = Some(Mode::EntrySearch);
    let mut palette = CommandPalette::for_context(
        &Keymap::document_defaults(crate::test_fixtures::catalog()),
        &context,
        &[],
    );
    for (query, command) in [
        ("core/directory-next-match", ViewCommand::EntryNextMatch),
        (
            "directory-search-content-scope",
            ViewCommand::EntryContentScope,
        ),
    ] {
        palette.state.query.set(query, Default::default());
        palette.refresh();
        assert_eq!(palette.selected_command(), Some(command));
    }
    assert!(ViewCommand::IsearchForward.available(&context));
    assert!(ViewCommand::PageDown.available(&context));
    context.window_input = false; // A frame overlay, not the directory query, owns input.
    let palette = CommandPalette::for_context(
        &Keymap::document_defaults(crate::test_fixtures::catalog()),
        &context,
        &[],
    );
    assert!(
        !palette
            .entries
            .iter()
            .any(|entry| entry.command == ViewCommand::EntryNextMatch)
    );
    assert!(
        !palette
            .entries
            .iter()
            .any(|entry| entry.command == ViewCommand::FindFileToggleRoot)
    );
}

#[test]
fn annotation_uses_frame_width_not_allocated_candidate_width() {
    let mut palette = palette_for(&ORG_MODE);
    palette.set_entries(vec![Entry::with_names(
        "Action".into(),
        "core/action".into(),
        "a".into(),
        "Boundary annotation",
        ViewCommand::OrgEnter,
    )]);
    let layout = test_layout(30);
    for width in [55, 56, 57] {
        let mut canvas = crate::tui::Canvas::new(100, 30);
        palette
            .draw(
                &mut canvas,
                crate::tui::ScreenSize { width, height: 30 },
                layout,
            )
            .unwrap();
        assert_eq!(
            canvas
                .row_text(layout.panel.candidates.y)
                .contains("Boundary annotation"),
            width >= 56
        );
    }
}

#[test]
fn refresh_and_warm_draw_allocate_nothing_per_entry_or_row() {
    let mut palette = palette_for(&ORG_MODE);
    assert!(palette.entries.len() > 50);
    for query in ["project-file", "core/mes", "&log", "x"] {
        palette.state.query.set(query, Default::default());
        palette.refresh();
        let (_, refresh) = crate::alloc_count::count_allocations(|| palette.refresh());
        // An exact retained result needs no more allocations than a compiled matcher.
        let (_, matcher) =
            crate::alloc_count::count_allocations(|| crate::search_pattern::Orderless::new(query));
        assert!(
            refresh <= matcher,
            "refresh for {query:?}: {refresh} > {matcher}"
        );
    }

    for query in ["", "e", "/e.*/"] {
        palette.state.query.set(query, Default::default());
        palette.refresh();
        for (width, height) in [(100, 30), (54, 30), (100, 8), (54, 8)] {
            use crate::tui::window::{
                CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy,
            };
            let screen = crate::tui::ScreenSize { width, height };
            let layout = FrameLayout::single(
                screen,
                PanelRequest {
                    active: true,
                    rows: ResponsivePolicy::candidate_rows(height, CandidateCapacity::Maximum(12)),
                },
                1,
            );
            let mut canvas = crate::tui::Canvas::new(width, height);
            palette.draw(&mut canvas, screen, layout).unwrap();
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                palette.draw(&mut canvas, screen, layout).unwrap();
            });
            assert_eq!(allocations, 0, "query {query:?}, {width}x{height}");
        }
    }
}

#[test]
fn panel_draw_and_mouse_use_their_explicit_layouts() {
    use crate::tui::{search_ui, window::CandidateCapacity};
    let mut picker = palette_for(&ORG_MODE);
    let mut app = App::new("* Heading\n", Path::new("panel.org"), 54, 30);
    let mut view = None;
    let matches = picker.matches.clone();
    search_ui::check_presented_panel_mouse(
        CandidateCapacity::Maximum(12),
        |event, screen, layout, empty| {
            picker.selected = 0;
            picker.matches = if empty { Vec::new() } else { matches.clone() };
            picker.handle(event, &mut app, &mut view, screen.height, layout);
            picker.selected
        },
    );
    search_ui::check_resolved_panel_draw(
        CandidateCapacity::Maximum(12),
        |canvas, screen, layout, empty| {
            picker.matches = if empty { Vec::new() } else { matches.clone() };
            picker.draw(canvas, screen, layout).unwrap();
        },
    );
}

#[test]
fn kill_and_bury_buffers_are_executable_palette_commands() {
    let mut palette = palette_for(&crate::mode::ORG_MODE);
    for command in [ViewCommand::KillBuffer, ViewCommand::BuryBuffer] {
        palette.state.query.set(
            &(command.identity().render(NameDisplay::DropCore)),
            Default::default(),
        );
        palette.refresh();
        assert_eq!(palette.selected_command(), Some(command));
    }
}

#[test]
fn palette_retains_current_buffer_companion() {
    use crate::tui::window::{self, CompanionView};
    for width in [100, 54] {
        for focused in [false, true] {
            let mut app = App::new("* Root\nbody\n* Next\n", Path::new("x.org"), width, 30);
            window::focus_companion(&mut app, true, false);
            window::focus_companion(&mut app, focused, false);
            let mut view = None;
            let mut palette = palette_for(&ORG_MODE);
            palette.adjust_viewport(&mut app, &mut view, 30);
            assert!(app.companion().unwrap().shown);
            assert_eq!(app.tree_focused(), focused);
            assert_eq!(app.frame_layout().companion.is_some(), width == 100);
            assert_eq!(app.frame_layout().tree, focused && width == 54);
            palette.handle(
                key(KeyCode::Char('q')),
                &mut app,
                &mut view,
                30,
                test_layout(30),
            );
            assert_eq!(app.tree_focused(), focused);
            palette.handle(key(KeyCode::Esc), &mut app, &mut view, 30, test_layout(30));
            assert!(app.companion().unwrap().shown);
            assert_eq!(app.tree_focused(), focused);
        }
    }
}

#[test]
fn handle_edits_the_query_and_returns_the_chosen_command() {
    let mut app = App::new("* Root\n", Path::new("x.org"), 80, 24);
    let mut view = None;
    let mut palette = palette_for(&ORG_MODE);
    palette.adjust_viewport(&mut app, &mut view, 24);
    for ch in "messages".chars() {
        assert_eq!(
            palette.handle(
                key(KeyCode::Char(ch)),
                &mut app,
                &mut view,
                24,
                test_layout(24)
            ),
            Action::Keep
        );
    }
    assert_eq!(palette.state.query.query(), "messages");
    assert_eq!(
        palette.handle(
            key(KeyCode::Enter),
            &mut app,
            &mut view,
            24,
            test_layout(24)
        ),
        Action::Run(ViewCommand::ShowLog)
    );
    assert_eq!(app.picker_rows, None);
    let mut palette = palette_for(&ORG_MODE);
    palette.adjust_viewport(&mut app, &mut view, 24);
    assert!(app.picker_rows.is_some());
    assert_eq!(
        palette.handle(key(KeyCode::Esc), &mut app, &mut view, 24, test_layout(24)),
        Action::Cancel
    );
    assert_eq!(app.picker_rows, None);
}

#[test]
fn page_keys_move_the_selection_half_a_page_of_the_list() {
    let mut app = App::new("* Root\n", Path::new("x.org"), 80, 24);
    let mut view = None;
    let mut palette = palette_for(&ORG_MODE);
    palette.adjust_viewport(&mut app, &mut view, 24);
    let half = crate::tui::half_page(palette.rows(24));
    assert!(half > 1 && palette.match_count() > 3 * half);
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    keymap.set_modes(&ORG_MODE, &[Mode::Minibuffer, Mode::CommandPalette]);
    let mut resolved_event = |code, modifiers, command| {
        assert_eq!(
            keymap.feed(KeyEvent::new(code, modifiers)),
            Resolution::Command(command)
        );
        Event::Key(KeyEvent::new(code, modifiers))
    };
    palette.handle(
        resolved_event(
            KeyCode::PageDown,
            KeyModifiers::NONE,
            ViewCommand::HalfPageDown,
        ),
        &mut app,
        &mut view,
        24,
        test_layout(24),
    );
    assert_eq!(palette.selected, half);
    let query = palette.state.query.query().to_owned();
    let last = palette.match_count() - 1;
    palette.handle(
        resolved_event(
            KeyCode::Home,
            KeyModifiers::NONE,
            ViewCommand::SelectionStart,
        ),
        &mut app,
        &mut view,
        24,
        test_layout(24),
    );
    assert_eq!(palette.selected, 0);
    assert_eq!(palette.state.query.query(), query);
    palette.handle(
        resolved_event(KeyCode::End, KeyModifiers::NONE, ViewCommand::SelectionEnd),
        &mut app,
        &mut view,
        24,
        test_layout(24),
    );
    assert_eq!(palette.selected, last);
    assert_eq!(palette.state.query.query(), query);
    palette.selected = half;
    palette.handle(
        key(KeyCode::PageDown),
        &mut app,
        &mut view,
        24,
        test_layout(24),
    );
    assert_eq!(palette.selected, 2 * half);
    palette.handle(
        resolved_event(KeyCode::PageUp, KeyModifiers::NONE, ViewCommand::HalfPageUp),
        &mut app,
        &mut view,
        24,
        test_layout(24),
    );
    assert_eq!(palette.selected, half);
}

#[test]
fn descriptions_match_only_with_an_ampersand() {
    let mut palette = palette_for(&ORG_MODE);
    palette.state.query.set("log", Default::default());
    palette.refresh();
    assert!(palette.matches.iter().all(|index| {
        let entry = &palette.entries[*index];
        format!("{} {}", entry.name, entry.qualified()).contains("log")
    }));
    assert!(
        !palette
            .matches
            .iter()
            .any(|index| palette.entries[*index].command == ViewCommand::ShowLog)
    );
    palette.state.query.set("&log", Default::default());
    palette.refresh();
    assert!(
        palette
            .matches
            .iter()
            .any(|index| palette.entries[*index].command == ViewCommand::ShowLog)
    );
    // The qualified name still matches as a name.
    palette.state.query.set("core/messages", Default::default());
    palette.refresh();
    assert_eq!(palette.selected_command(), Some(ViewCommand::ShowLog));
    palette
        .state
        .query
        .set("!messages ^mes", Default::default());
    palette.refresh();
    assert_eq!(palette.match_count(), 0);
}

#[test]
fn orderless_command_completion() {
    let mut palette = palette_for(&ORG_MODE);
    palette.state.query.set("project-file", Default::default());
    palette.refresh();
    assert_eq!(palette.match_count(), 1);
    assert_eq!(
        palette.selected_command(),
        Some(ViewCommand::OpenProjectFile)
    );
}

#[test]
fn m_x_shows_names_without_core_and_matches_with_or_without_it() {
    let mut palette = palette_for(&ORG_MODE);
    assert!(
        palette
            .entries
            .iter()
            .all(|entry| !entry.name.starts_with("core/"))
    );
    assert!(
        palette
            .entries
            .iter()
            .all(|entry| entry.qualified().starts_with("core/"))
    );
    for query in ["find-project-file", "core/find-project-file"] {
        palette.state.query.set(query, Default::default());
        palette.refresh();
        assert_eq!(palette.match_count(), 1, "{query}");
        assert_eq!(
            palette.selected_command(),
            Some(ViewCommand::OpenProjectFile)
        );
    }
    // `core/` alone finds every built-in.
    palette.state.query.set("core/", Default::default());
    palette.refresh();
    assert_eq!(palette.match_count(), palette.entries.len());
    // A mode is listed and matched the same way.
    palette.state.query.set("core/org-mode", Default::default());
    palette.refresh();
    assert_eq!(palette.match_count(), 1);
    assert_eq!(palette.entries[palette.matches[0]].name, "org-mode");
}

/// A namespace other than core shows in full in `M-x`, nested or not,
/// and core's sub-namespaces lose only the leading `core`.
#[test]
fn m_x_keeps_every_other_namespace_prefix() {
    let ext = Namespace::new(&["ext", "sub"]);
    let core_test = Namespace::new(&["core", "test"]);
    let identity = |namespace| CommandName {
        namespace,
        ..ViewCommand::Widen.identity()
    };
    let mut palette = palette_for(&ORG_MODE);
    palette.set_entries(vec![
        Entry::new(ViewCommand::Widen, identity(ext), String::new()),
        Entry::new(ViewCommand::Widen, identity(core_test), String::new()),
    ]);
    assert_eq!(palette.entries[0].name, "ext/sub/widen");
    assert_eq!(palette.entries[0].qualified(), "ext/sub/widen");
    assert_eq!(palette.entries[1].name, "test/widen");
    assert_eq!(palette.entries[1].qualified(), "core/test/widen");
    for (query, matched) in [
        ("ext/sub/widen", 1),
        ("sub/widen", 1),
        ("core/test/widen", 1),
        ("test/widen", 1),
        ("other/widen", 0),
    ] {
        palette.state.query.set(query, Default::default());
        palette.refresh();
        let found: Vec<_> = palette
            .matches
            .iter()
            .map(|&index| palette.entries[index].name.as_str())
            .collect();
        assert_eq!(found.len(), matched, "{query}: {found:?}");
    }
}

#[test]
fn every_command_reachable_from_m_x_appears_with_its_doc_and_key() {
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let palette = palette_for(&ORG_MODE);
    let context = super::CommandContext::for_mode(&ORG_MODE);
    let listed: Vec<_> =
        crate::tui::keymap::registry::CommandStack::new(&context, keymap.registry())
            .commands()
            .filter(|command| command.available(&context))
            .collect();
    assert!(listed.contains(&ViewCommand::OrgCycle));
    for command in &listed {
        let name = command.identity().render(NameDisplay::DropCore);
        let entry = palette
            .entries
            .iter()
            .find(|entry| entry.command == *command)
            .unwrap_or_else(|| panic!("{name} missing from M-x"));
        assert_eq!(entry.name, name);
        assert_eq!(entry.detail, command.doc());
        assert!(!entry.detail.is_empty(), "{name}");
        assert_eq!(
            entry.binding,
            crate::tui::help::keys_of(&keymap, &ORG_MODE, *command)
        );
    }
    // The keys shown are the ones the buffer's mode binds.
    let key = |mode, command| {
        palette_for(mode)
            .entries
            .iter()
            .find_map(|entry| (entry.command == command).then(|| entry.binding.clone()))
    };
    assert_eq!(key(&ORG_MODE, ViewCommand::Help).as_deref(), Some("?"));
    assert_eq!(
        key(&MARKDOWN_MODE, ViewCommand::ShowLog).as_deref(),
        Some("g l")
    );
    // Every major mode that is a command is listed too.
    for mode in crate::test_fixtures::CATALOG.mode_commands() {
        let name = mode.name.render(NameDisplay::DropCore);
        assert!(palette.entries.iter().any(|entry| entry.name == name));
    }
}

#[test]
fn the_help_command_runs_by_name_and_opens_help() {
    let mut app = App::new("* Root\n", Path::new("x.org"), 80, 24);
    let mut view = None;
    let mut palette = palette_for(&ORG_MODE);
    for ch in "describe-bind".chars() {
        palette.handle(
            key(KeyCode::Char(ch)),
            &mut app,
            &mut view,
            24,
            test_layout(24),
        );
    }
    assert_eq!(palette.match_count(), 1);
    assert_eq!(
        palette.handle(
            key(KeyCode::Enter),
            &mut app,
            &mut view,
            24,
            test_layout(24)
        ),
        Action::Run(ViewCommand::Help)
    );
    assert_eq!(
        crate::tui::generated_path(ViewCommand::Help),
        crate::mode::HELP_PATH
    );
}

/// `M-x` runs the narrowing toggle and keeps narrowing and widening by
/// name, in documents and source views.
#[test]
fn m_x_runs_the_narrowing_commands_by_name() {
    let mut app = App::new("* Root\n", Path::new("x.org"), 80, 24);
    let mut view = None;
    for (mode, name) in [(&ORG_MODE, "a.org"), (&pere_lang::modes::RUST_MODE, "a.rs")] {
        for (query, command) in [
            (
                "outline-narrow-to-subtree-toggle",
                ViewCommand::NarrowToSubtreeToggle,
            ),
            ("outline-narrow-to-subtree$", ViewCommand::NarrowToSubtree),
            ("widen$", ViewCommand::Widen),
        ] {
            let mut context = super::CommandContext::for_mode(mode);
            context.narrowed = command == ViewCommand::Widen;
            let mut palette = CommandPalette::for_context(
                &Keymap::document_defaults(crate::test_fixtures::catalog()),
                &context,
                &[],
            );
            for ch in query.chars() {
                palette.handle(
                    key(KeyCode::Char(ch)),
                    &mut app,
                    &mut view,
                    24,
                    test_layout(24),
                );
            }
            assert_eq!(palette.match_count(), 1, "{name}: {query}");
            assert_eq!(
                palette.handle(
                    key(KeyCode::Enter),
                    &mut app,
                    &mut view,
                    24,
                    test_layout(24)
                ),
                Action::Run(command),
                "{name}: {query}"
            );
        }
    }
}

#[test]
fn shared_history_preserves_palette_annotations_and_widening() {
    let mut palette = palette_for(&ORG_MODE);
    for query in [
        "o",
        "ou",
        "out",
        "ou",
        "ou | mark",
        "!mark",
        "!marks",
        "&heading",
    ] {
        let old_count = palette.matches.len();
        palette.state.query.set(query, Default::default());
        palette.refresh();
        if query == "out" {
            assert_eq!(palette.filter_history.visits(), old_count);
        }
        let matcher = crate::search_pattern::Orderless::new(query);
        let expected = palette
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                matcher
                    .matches(crate::search_pattern::Candidate {
                        text: &entry.search_text,
                        annotation: Some(entry.detail),
                    })
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        assert_eq!(palette.matches, expected, "{query}");
    }
}

/// The candidate rows of `palette` drawn on a frame `width` columns wide.
fn drawn_rows(palette: &mut CommandPalette, width: usize) -> Vec<String> {
    use crate::tui::window::{CandidateCapacity, FrameLayout, PanelRequest, ResponsivePolicy};
    let screen = crate::tui::ScreenSize { width, height: 30 };
    let mut canvas = crate::tui::Canvas::new(width, 30);
    let layout = FrameLayout::single(
        screen,
        PanelRequest {
            active: true,
            rows: ResponsivePolicy::candidate_rows(30, CandidateCapacity::Maximum(12)),
        },
        1,
    );
    palette.draw(&mut canvas, screen, layout).unwrap();
    let candidates = layout.panel.candidates;
    (candidates.y..candidates.y + candidates.height)
        .map(|y| canvas.row_text(y).trim_end().to_owned())
        .filter(|row| !row.is_empty())
        .collect()
}

#[test]
fn narrow_frames_give_names_priority_over_the_key_column() {
    // History puts the short-key and long-pointer rows on the first page.
    let history = [
        "core/kill-buffer".to_owned(),
        "core/modeline-open-path".to_owned(),
    ];
    let context = super::CommandContext::for_mode(&ORG_MODE);
    // The default keys are short; a long one shows how the column elides.
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let long = "C-c C-x C-<right>";
    keymap
        .bind_kbd(long, ViewCommand::ModelineOpenPath)
        .unwrap();
    let mut palette = CommandPalette::for_context(&keymap, &context, &history);
    assert!(
        palette.entries.iter().any(|entry| entry.binding == long),
        "the fixture needs a long binding"
    );
    let long_names = [
        "interaction-stats-memory-sampling-start",
        "outline-narrow-to-subtree-toggle",
        "toggle-fundamental-mode",
        "modeline-open-path",
    ];

    // Desktop: the full key column, names and descriptions.
    let rows = drawn_rows(&mut palette, 100);
    assert!(rows.iter().any(|row| row.contains(long)), "{rows:#?}");
    assert!(rows.iter().any(|row| row.contains("Kill the")));

    // Phone: every name shows in full; long keys elide in a narrow column.
    let rows = drawn_rows(&mut palette, 54);
    assert!(rows.iter().all(|row| !row.contains(long)), "{rows:#?}");
    assert!(
        rows.iter()
            .any(|row| row.contains("C-c C-x") && row.contains('…')),
        "{rows:#?}"
    );
    assert!(rows.iter().any(|row| row.starts_with("» q ")), "{rows:#?}");
    for name in long_names {
        palette.state.query.set(name, Default::default());
        palette.refresh();
        let rows = drawn_rows(&mut palette, 54);
        assert!(
            rows.first().is_some_and(|row| row.ends_with(name)),
            "{name} at 54: {rows:#?}"
        );
        // Descriptions come back as soon as the frame has room.
        let rows = drawn_rows(&mut palette, 56);
        assert!(
            rows.first()
                .is_some_and(|row| row.contains(&format!("{name}  "))),
            "{name} at 56: {rows:#?}"
        );
    }

    // Tiny: no key column at all; the name starts the row.
    palette.state.query.set("", Default::default());
    palette.refresh();
    let rows = drawn_rows(&mut palette, 30);
    assert_eq!(rows.first().map(String::as_str), Some("» kill-buffer"));
    assert!(rows.iter().all(|row| !row.contains("C-c")), "{rows:#?}");
}

#[test]
fn key_cells_pad_or_elide_to_their_width() {
    let mut label = String::new();
    assert_eq!(super::push_cell(&mut label, "x b", 5), 5);
    assert_eq!(label, "x b  ");
    label.clear();
    assert_eq!(super::push_cell(&mut label, "<mouse-1>", 5), 5);
    assert_eq!(label, "<mou…");
    label.clear();
    // A wide character that would straddle the edge is left out.
    assert_eq!(super::push_cell(&mut label, "C-界x", 4), 4);
    assert_eq!(label, "C-… ");
}

/// With an empty query, `M-x` lists its history first, most recent first,
/// then the rest alphabetically by the shown name; typing filters that
/// order without regrouping it.
#[test]
fn empty_query_orders_history_first_then_alphabetically() {
    let names = |palette: &CommandPalette| -> Vec<String> {
        palette
            .matches
            .iter()
            .map(|&index| palette.entries[index].name.clone())
            .collect()
    };
    let map = Keymap::document_defaults(crate::test_fixtures::catalog());
    let context = super::CommandContext::for_mode(&ORG_MODE);
    let plain = CommandPalette::for_context(&map, &context, &[]);
    let listed = names(&plain);
    let mut sorted = listed.clone();
    sorted.sort();
    assert_eq!(listed, sorted);
    assert!(listed.len() > 50);

    let history = [
        "core/widen".to_owned(),
        "core/org-cycle".to_owned(),
        "core/no-such-command".to_owned(),
        "core/describe-bindings".to_owned(),
    ];
    let mut palette = CommandPalette::for_context(&map, &context, &history);
    let listed = names(&palette);
    // `widen` is unavailable without narrowing, so it is not listed at all.
    assert_eq!(listed[..2], ["org-cycle", "describe-bindings"]);
    let mut rest = listed[2..].to_vec();
    rest.sort();
    assert_eq!(listed[2..], rest[..]);

    palette.state.query.set("o", Default::default());
    palette.refresh();
    let typed = names(&palette);
    let positions: Vec<_> = typed
        .iter()
        .map(|name| listed.iter().position(|shown| shown == name).unwrap())
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(typed[0], "org-cycle");
}

/// A query that is a command's whole name selects it, though a longer name
/// that contains it sorts first; editing the query away restores the order.
#[test]
fn an_exact_name_moves_to_the_front() {
    let names = |palette: &CommandPalette| -> Vec<String> {
        palette
            .matches
            .iter()
            .map(|&index| palette.entries[index].name.clone())
            .collect()
    };
    let mut context = super::CommandContext::for_mode(&ORG_MODE);
    context.multiple_windows = true;
    let mut palette = CommandPalette::for_context(
        &Keymap::document_defaults(crate::test_fixtures::catalog()),
        &context,
        &[],
    );
    palette.state.query.set("other-windo", Default::default());
    palette.refresh();
    let partial = names(&palette);
    // Longer names that contain the query sort before it.
    assert_eq!(
        partial,
        [
            "delete-other-windows",
            "open-link-other-window",
            "other-window"
        ]
    );

    for query in ["other-window", "core/other-window"] {
        palette.state.query.set(query, Default::default());
        palette.refresh();
        assert_eq!(
            palette.selected_command(),
            Some(ViewCommand::OtherWindow),
            "{query}"
        );
        let rest = names(&palette)[1..].to_vec();
        let mut sorted = rest.clone();
        sorted.sort();
        assert_eq!(rest, sorted);
    }

    // Narrowing from an exact match while several entries still match
    // restores the filter's order before it narrows.
    palette.state.query.set("other-window", Default::default());
    palette.refresh();
    assert_eq!(names(&palette)[0], "other-window");
    palette
        .state
        .query
        .set("other-window w", Default::default());
    palette.refresh();
    assert_eq!(names(&palette), partial);

    // Narrowing past the exact name, then widening back, keeps the order.
    palette
        .state
        .query
        .set("other-window x", Default::default());
    palette.refresh();
    palette.state.query.set("other-windo", Default::default());
    palette.refresh();
    assert_eq!(names(&palette), partial);
}

/// `M-x` lists a command's keyboard keys only; `*help*` keeps its mouse
/// bindings too.
#[test]
fn key_column_omits_mouse_bindings_that_help_keeps() {
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    // Three chords sort after the two-chord pointer binding, so the list
    // shows the key only because the pointer binding is left out.
    keymap
        .bind_kbd("C-c C-x m", ViewCommand::ModelineOpenPath)
        .unwrap();
    let pointer = "<modeline-filename> <down-mouse-1>";
    let palette = CommandPalette::new(&keymap, &ORG_MODE);
    let key = |command| {
        palette
            .entries
            .iter()
            .find_map(|entry| (entry.command == command).then(|| entry.binding.clone()))
    };
    assert_eq!(
        key(ViewCommand::ModelineOpenPath).as_deref(),
        Some("C-c C-x m")
    );
    // Bound only to the pointer: no key, wherever M-x offers it.
    std::assert_matches!(
        key(ViewCommand::ModelineHoverPath).as_deref(),
        None | Some("")
    );
    assert!(
        palette
            .entries
            .iter()
            .all(|entry| !entry.binding.contains('<')
                || !entry.binding.contains("mouse") && !entry.binding.contains("wheel")),
        "a pointer binding reached M-x"
    );

    let help = crate::tui::help::help_source(&keymap, &ORG_MODE)
        .text
        .into_owned();
    assert!(help.contains(pointer), "{help}");
    assert!(help.contains("<modeline-filename> <mouse-motion>"));
    assert!(help.contains("C-c C-x m"));
}

/// C1097: every built-in's `*help*` text and `M-x` candidates, written to
/// the file `PERE_NAME_DUMP` names, so two revisions' output can be diffed
/// byte for byte. Ignored: it is a comparison aid, not a check.
#[test]
#[ignore]
fn dump_builtin_help_and_palette() {
    use std::fmt::Write as _;
    let Some(path) = std::env::var_os("PERE_NAME_DUMP") else {
        return;
    };
    let keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let mut out = String::new();
    for mode in crate::mode::builtin_modes() {
        let qualified = mode.name.render(NameDisplay::Qualified);
        let help = crate::tui::help::help_source(&keymap, mode).text;
        writeln!(out, "=== help {qualified}\n{help}").unwrap();
        type Adjust = fn(&mut crate::tui::keymap::CommandContext);
        let variants: [(&str, Adjust); 5] = [
            ("plain", |_| {}),
            ("tree", |context| context.minor.tree_focused = true),
            // Survey mode on where the buffer offers it, as its toggle or the
            // file would switch it on.
            ("survey", |context| {
                context.minor.buffer =
                    crate::tui::keymap::BufferModeDefaults::of(context.mode, None).offered;
            }),
            ("picker", |context| context.minor.picker = true),
            ("windows", |context| {
                context.multiple_windows = true;
                context.can_split = true;
                context.narrowed = true;
                context.link_preview_supported = true;
                context.anchor_supported = true;
            }),
        ];
        for (label, adjust) in variants {
            let mut context = crate::tui::keymap::CommandContext::for_mode(mode);
            adjust(&mut context);
            writeln!(out, "=== M-x {qualified} {label}").unwrap();
            for entry in super::entries(&keymap, &context, &[]) {
                writeln!(
                    out,
                    "{}\t{}\t{}\t{}",
                    entry.name,
                    entry.qualified(),
                    entry.binding,
                    entry.detail
                )
                .unwrap();
            }
        }
    }
    std::fs::write(path, out).unwrap();
}

#[test]
fn registry_snapshot_supplies_help_palette_and_eligibility() {
    use crate::tui::keymap::registry::{Requirement, registered_keymap, spec};
    let mut hello = spec("hello");
    hello.binding = Some("C-c h");
    let (keymap, hello) = registered_keymap(hello);
    let context = super::CommandContext::for_mode(&ORG_MODE);
    let palette = CommandPalette::for_context(&keymap, &context, &[]);
    let entry = palette
        .entries
        .iter()
        .find(|entry| entry.command == hello)
        .unwrap();
    assert_eq!(entry.name, "ext/hello");
    assert_eq!(entry.binding, "C-c h");
    let help = crate::tui::help::help_source(&keymap, &ORG_MODE).text;
    assert!(help.contains("ext/hello") && help.contains(hello.doc()));
    assert_eq!(
        keymap.registry().lookup("core/org-mode"),
        Some(ViewCommand::SetMajorMode(&ORG_MODE))
    );
    let mut keymap = Keymap::document_defaults(crate::test_fixtures::catalog());
    let owner = keymap.claim_namespace("ext").unwrap();
    let mut needs_link = spec("needs-link");
    needs_link.interactive.requires.push(Requirement::Links);
    let command = keymap.register_commands(&owner, &[needs_link]).unwrap()[0];
    let mut context = context;
    context.link_supported = false;
    let palette = CommandPalette::for_context(&keymap, &context, &[]);
    assert!(!palette.entries.iter().any(|entry| entry.command == command));
    assert!(!palette.accepts(command, &context));
    context.link_supported = true;
    let palette = CommandPalette::for_context(&keymap, &context, &[]);
    assert!(palette.accepts(command, &context));
}
